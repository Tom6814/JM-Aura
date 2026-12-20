use crate::{
    api::AppState,
    state::{random_b64, Store},
    util::{i, now, ok, s},
};
use axum::{
    extract::{ConnectInfo, Path, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use once_cell::sync::Lazy;
use serde_json::{json, Value};
use std::{net::SocketAddr, sync::Arc, time::Duration};

const CONTENT_FILE: &str = "content_blocks.json";
const SESSION_COOKIE: &str = "jm_aura_sw";
const SESSION_TTL: i64 = 12 * 3600;
const MAX_CONTENT_CHARS: usize = 20_000;
const MAX_TITLE_CHARS: usize = 80;

#[derive(Clone)]
struct AdminSession {
    csrf: String,
    exp: i64,
}
static ADMIN_SESSIONS: Lazy<dashmap::DashMap<String, AdminSession>> =
    Lazy::new(dashmap::DashMap::new);
static ADMIN_FAILURES: Lazy<moka::sync::Cache<String, Vec<i64>>> = Lazy::new(|| {
    moka::sync::Cache::builder()
        .max_capacity(10_000)
        .time_to_live(Duration::from_secs(600))
        .build()
});
static ENSURE_CONTENT: std::sync::Once = std::sync::Once::new();
static CONTENT_SNAPSHOT: Lazy<parking_lot::RwLock<Option<Arc<Value>>>> =
    Lazy::new(|| parking_lot::RwLock::new(None));

fn admin_token() -> String {
    let direct = std::env::var("JM_AURA_ADMIN_TOKEN")
        .unwrap_or_default()
        .trim()
        .to_string();
    if !direct.is_empty() {
        return direct;
    }
    std::env::var("JM_AURA_ADMIN_TOKEN_FILE")
        .ok()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .map(|x| x.trim().to_string())
        .unwrap_or_default()
}
fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}
fn admin_enabled() -> bool {
    admin_token().len() >= 24
}
fn ct_eq(a: &str, b: &str) -> bool {
    use sha2::Digest;
    let ah = sha2::Sha256::digest(a.as_bytes());
    let bh = sha2::Sha256::digest(b.as_bytes());
    let mut diff = 0u8;
    for (x, y) in ah.iter().zip(bh.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}
fn no_store(mut r: Response) -> Response {
    let h = r.headers_mut();
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    r
}
fn hidden() -> Response {
    no_store(StatusCode::NOT_FOUND.into_response())
}
fn parse_cookie(h: &HeaderMap, name: &str) -> String {
    for v in h.get_all(header::COOKIE) {
        if let Ok(raw) = v.to_str() {
            for part in raw.split(';') {
                if let Some((k, val)) = part.trim().split_once('=') {
                    if k == name {
                        return val.to_string();
                    }
                }
            }
        }
    }
    String::new()
}
fn ip_key(addr: SocketAddr) -> String {
    addr.ip().to_string()
}
fn ip_hash(ip: &str) -> String {
    use sha2::Digest;
    hex::encode(sha2::Sha256::digest(
        format!("jm-aura-admin-ip\0{ip}").as_bytes(),
    ))[..16]
        .to_string()
}
fn rate_allow(ip: &str) -> bool {
    let cutoff = now() - 600;
    ADMIN_FAILURES
        .get(ip)
        .map(|v| v.iter().filter(|x| **x >= cutoff).count() < 5)
        .unwrap_or(true)
}
fn note_failure(ip: &str) {
    let cutoff = now() - 600;
    let mut v = ADMIN_FAILURES.get(ip).unwrap_or_default();
    v.retain(|x| *x >= cutoff);
    v.push(now());
    ADMIN_FAILURES.insert(ip.to_string(), v);
}
fn clear_failures(ip: &str) {
    ADMIN_FAILURES.invalidate(ip);
}
fn cleanup_sessions() {
    if ADMIN_SESSIONS.len() > 256 {
        let t = now();
        ADMIN_SESSIONS.retain(|_, v| v.exp > t);
    }
}
#[derive(Clone)]
enum AdminAuth {
    Bearer,
    Session { csrf: String },
}
fn bearer_token(h: &HeaderMap) -> String {
    h.get(header::AUTHORIZATION)
        .and_then(|x| x.to_str().ok())
        .and_then(|x| x.strip_prefix("Bearer "))
        .unwrap_or("")
        .trim()
        .to_string()
}
fn admin_auth(h: &HeaderMap, write: bool, ip: &str) -> Option<AdminAuth> {
    if !admin_enabled() {
        return None;
    }
    let bearer = bearer_token(h);
    if !bearer.is_empty() {
        if bearer.len() <= 512 && ct_eq(&bearer, &admin_token()) {
            return Some(AdminAuth::Bearer);
        }
        note_failure(ip);
        return None;
    }
    let sid = parse_cookie(h, SESSION_COOKIE);
    if sid.len() < 20 || sid.len() > 128 {
        return None;
    }
    let sess = ADMIN_SESSIONS.get(&sid).map(|x| x.clone())?;
    if sess.exp <= now() {
        ADMIN_SESSIONS.remove(&sid);
        return None;
    }
    if write {
        let supplied = h
            .get("x-admin-csrf")
            .and_then(|x| x.to_str().ok())
            .unwrap_or("");
        if supplied.len() != sess.csrf.len() || !ct_eq(supplied, &sess.csrf) {
            return None;
        }
    }
    Some(AdminAuth::Session { csrf: sess.csrf })
}
fn csrf_for(auth: &AdminAuth) -> String {
    match auth {
        AdminAuth::Bearer => String::new(),
        AdminAuth::Session { csrf } => csrf.clone(),
    }
}
fn admin_audit(st: &AppState, line: &str) {
    static MU: Lazy<std::sync::Mutex<()>> = Lazy::new(|| std::sync::Mutex::new(()));
    let _g = MU.lock().unwrap_or_else(|e| e.into_inner());
    let path = st.store.path("admin_audit.log");
    if std::fs::metadata(&path)
        .map(|x| x.len() > 4 * 1024 * 1024)
        .unwrap_or(false)
    {
        let old1 = format!("{}.1", path.display());
        let old2 = format!("{}.2", path.display());
        if std::path::Path::new(&old1).exists() {
            let _ = std::fs::rename(&old1, &old2);
        }
        let _ = std::fs::rename(&path, &old1);
    }
    let mut opt = std::fs::OpenOptions::new();
    opt.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opt.mode(0o600);
    }
    if let Ok(mut f) = opt.open(&path) {
        use std::io::Write;
        let ts = chrono::Local::now().to_rfc3339();
        let _ = writeln!(f, "{ts} {line}");
    }
}
fn normalize_text(x: &str) -> String {
    x.replace("\r\n", "\n")
        .replace('\r', "\n")
        .trim()
        .to_string()
}
fn valid_key(key: &str) -> bool {
    key.len() >= 2
        && key.len() <= 32
        && key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        && key
            .chars()
            .next()
            .map(|c| c.is_ascii_alphanumeric())
            .unwrap_or(false)
}
fn block_defaults() -> Value {
    let ann = normalize_text(
        &std::env::var("JM_AURA_ANNOUNCEMENT")
            .unwrap_or_default()
            .replace("\\n", "\n"),
    );
    let official = normalize_text(
        &std::env::var("JM_AURA_OFFICIAL_COPY")
            .unwrap_or_default()
            .replace("\\n", "\n"),
    );
    let about_seed = normalize_text(&std::env::var("JM_AURA_ABOUT").unwrap_or_default().replace(
        "\n", "
",
    ));
    let about = if !about_seed.is_empty() {
        about_seed
    } else if !official.is_empty() {
        official.clone()
    } else {
        "JM-Aura 是一个禁漫天堂 JMComic 的在线阅读、下载平台，希望让你在哪里都能舒服顺畅地读完喜欢的本子。\n\n由一位喜欢看本子的同学在闲余时间独立开发维护，只想给同好们留一个纯净的小角落。\n\n也许有一天它会关闭，但**永远不会变质**：我们会努力保持无广告喵！\n\n但说实话，作者只是一名穷学生，服务器费用并不便宜喵（约 120/月）+ 流量费用（约 0.8/GB，好贵！）。如果你愿意，一点点心意就能让它多陪大家一阵子喵！".to_string()
    };
    json!({
        "announcement": {"key":"announcement","title":"公告","content":ann,"format":"markdown","enabled":!ann.is_empty(),"sort":0},
        "about": {"key":"about","title":"关于","content":about,"format":"markdown","enabled":true,"sort":10},
        "official_copy": {"key":"official_copy","title":"官语","content":official,"format":"markdown","enabled":!official.is_empty(),"sort":20}
    })
}
fn ensure_content(store: &Store) {
    ENSURE_CONTENT.call_once(|| {
        let defaults = block_defaults();
        let existed = store.path(CONTENT_FILE).exists();
        store.update(CONTENT_FILE, json!({"v":2,"blocks":{}}), true, |d| {
            if !d.is_object() {
                *d = json!({"v":2,"blocks":{}});
            }
            let root = d.as_object_mut().unwrap();
            let version = i(root.get("v"));
            root.insert("v".into(), json!(2));
            if !root.get("blocks").map(|x| x.is_object()).unwrap_or(false) {
                root.insert("blocks".into(), json!({}));
            }
            // v1→v2 只补齐一次新增板块。之后即使管理员删除非内置板块，重启也不 resurrect。
            if existed && version >= 2 {
                return;
            }
            let blocks = root.get_mut("blocks").unwrap().as_object_mut().unwrap();
            let t = now_ms();
            for (key, val) in defaults.as_object().unwrap() {
                if !blocks.contains_key(key) {
                    let mut x = val.clone();
                    x.as_object_mut()
                        .unwrap()
                        .insert("created_at".into(), json!(t));
                    x.as_object_mut()
                        .unwrap()
                        .insert("updated_at".into(), json!(t));
                    blocks.insert(key.clone(), x);
                }
            }
        });
    });
}
fn content_doc(store: &Store) -> Arc<Value> {
    ensure_content(store);
    if let Some(x) = CONTENT_SNAPSHOT.read().as_ref() {
        return x.clone();
    }
    let x = Arc::new(store.doc(CONTENT_FILE));
    *CONTENT_SNAPSHOT.write() = Some(x.clone());
    x
}
fn invalidate_content_snapshot() {
    *CONTENT_SNAPSHOT.write() = None;
}
fn blocks_map(doc: &Value) -> serde_json::Map<String, Value> {
    doc.get("blocks")
        .and_then(|x| x.as_object())
        .cloned()
        .unwrap_or_default()
}
fn sorted_blocks(doc: &Value, public_only: bool) -> Vec<Value> {
    let mut out: Vec<Value> = blocks_map(doc)
        .into_values()
        .filter(|x| x.is_object())
        .filter(|x| !public_only || x.get("enabled").and_then(|v| v.as_bool()).unwrap_or(false))
        .collect();
    out.sort_by_key(|x| (i(x.get("sort")), s(x.get("key"))));
    if public_only {
        out.into_iter()
            .map(|x| {
                json!({"key":s(x.get("key")),"title":s(x.get("title")),"content":s(x.get("content")),"format":s(x.get("format")),"updated_at":i(x.get("updated_at"))})
            })
            .collect()
    } else {
        out
    }
}
pub fn content_text(store: &Store, key: &str) -> String {
    let doc = content_doc(store);
    let v = doc
        .pointer(&format!("/blocks/{key}"))
        .cloned()
        .unwrap_or(Value::Null);
    if !v.get("enabled").and_then(|x| x.as_bool()).unwrap_or(false) {
        return String::new();
    }
    normalize_text(&s(v.get("content")))
}
pub async fn content_blocks(State(st): State<AppState>) -> Json<Value> {
    let doc = content_doc(&st.store);
    Json(ok(json!({"blocks":sorted_blocks(&doc,true)})))
}
pub async fn content_block(State(st): State<AppState>, Path(key): Path<String>) -> Response {
    if !valid_key(&key) {
        return hidden();
    }
    let doc = content_doc(&st.store);
    let v = doc
        .pointer(&format!("/blocks/{key}"))
        .cloned()
        .unwrap_or(Value::Null);
    if !v.get("enabled").and_then(|x| x.as_bool()).unwrap_or(false) {
        return hidden();
    }
    no_store(Json(ok(json!({"key":key,"title":s(v.get("title")),"content":s(v.get("content")),"format":s(v.get("format")),"updated_at":i(v.get("updated_at"))}))).into_response())
}
fn clean_block(input: &Value, existing: Option<&Value>) -> Result<(String, Value), String> {
    let key = s(input.get("key"));
    if !valid_key(&key) {
        return Err("key 只能包含 2-32 位字母、数字、_ 或 -".into());
    }
    let title = normalize_text(&s(input.get("title")));
    if title.is_empty() {
        return Err("标题不能为空".into());
    }
    if title.chars().count() > MAX_TITLE_CHARS {
        return Err("标题过长".into());
    }
    let content = normalize_text(&s(input.get("content")));
    if content.chars().count() > MAX_CONTENT_CHARS {
        return Err("内容超过 20000 字上限".into());
    }
    let format = match s(input.get("format")).as_str() {
        "" => {
            let old = s(existing.and_then(|x| x.get("format")));
            if old.is_empty() {
                "markdown".to_string()
            } else {
                old
            }
        }
        x => x.to_string(),
    };
    if format != "markdown" && format != "text" {
        return Err("format 只能是 markdown 或 text".into());
    }
    let enabled = input
        .get("enabled")
        .and_then(|x| x.as_bool())
        .or_else(|| {
            existing
                .and_then(|x| x.get("enabled"))
                .and_then(|x| x.as_bool())
        })
        .unwrap_or(true);
    let sort = if input.get("sort").is_some() {
        i(input.get("sort"))
    } else {
        existing.map(|x| i(x.get("sort"))).unwrap_or(100)
    };
    let t = now_ms();
    let created = existing
        .map(|x| i(x.get("created_at")))
        .filter(|x| *x > 0)
        .unwrap_or(t);
    Ok((
        key.clone(),
        json!({"key":key,"title":title,"content":content,"format":format,"enabled":enabled,"sort":sort.clamp(-9999,9999),"created_at":created,"updated_at":t,"updated_by":"admin"}),
    ))
}
pub async fn sw_login(
    State(st): State<AppState>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let ip = ip_key(addr);
    if !admin_enabled() || !rate_allow(&ip) {
        return hidden();
    }
    let token = s(body.get("token"));
    if token.len() > 512 || !ct_eq(&token, &admin_token()) {
        note_failure(&ip);
        return hidden();
    }
    clear_failures(&ip);
    cleanup_sessions();
    let sid = random_b64(32);
    let csrf = random_b64(32);
    let exp = now() + SESSION_TTL;
    ADMIN_SESSIONS.insert(
        sid.clone(),
        AdminSession {
            csrf: csrf.clone(),
            exp,
        },
    );
    let proto = h
        .get("x-forwarded-proto")
        .and_then(|x| x.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    let secure = proto == "https"
        || std::env::var("JM_AURA_PUBLIC_BASE")
            .unwrap_or_default()
            .to_ascii_lowercase()
            .starts_with("https://");
    let mut cookie =
        format!("{SESSION_COOKIE}={sid}; Path=/; Max-Age={SESSION_TTL}; HttpOnly; SameSite=Strict");
    if secure {
        cookie.push_str("; Secure");
    }
    let mut r = Json(ok(json!({"csrf":csrf,"expires_at":exp}))).into_response();
    r.headers_mut().insert(
        header::SET_COOKIE,
        HeaderValue::from_str(&cookie).unwrap_or(HeaderValue::from_static("")),
    );
    admin_audit(&st, &format!("login ip={}", ip_hash(&ip)));
    no_store(r)
}
pub async fn sw_logout(h: HeaderMap) -> Response {
    let sid = parse_cookie(&h, SESSION_COOKIE);
    if !sid.is_empty() {
        ADMIN_SESSIONS.remove(&sid);
    }
    let mut r = Json(ok(Value::Null)).into_response();
    r.headers_mut().insert(
        header::SET_COOKIE,
        HeaderValue::from_static("jm_aura_sw=; Path=/; Max-Age=0; HttpOnly; SameSite=Strict"),
    );
    no_store(r)
}
pub async fn sw_content_list(
    State(_st): State<AppState>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    h: HeaderMap,
) -> Response {
    let ip = ip_key(addr);
    let Some(auth) = admin_auth(&h, false, &ip) else {
        return hidden();
    };
    let st = _st;
    let doc = content_doc(&st.store);
    no_store(
        Json(ok(
            json!({"blocks":sorted_blocks(&doc,false),"csrf":csrf_for(&auth)}),
        ))
        .into_response(),
    )
}
pub async fn sw_content_save(
    State(st): State<AppState>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let ip = ip_key(addr);
    if admin_auth(&h, true, &ip).is_none() {
        return hidden();
    }
    ensure_content(&st.store);
    let key0 = s(body.get("key"));
    if !valid_key(&key0) {
        return no_store(
            (
                StatusCode::BAD_REQUEST,
                Json(json!({"st":1002,"msg":"key 只能包含 2-32 位字母、数字、_ 或 -","data":null})),
            )
                .into_response(),
        );
    }
    let existing = content_doc(&st.store)
        .pointer(&format!("/blocks/{key0}"))
        .cloned();
    let (key, block) = match clean_block(&body, existing.as_ref()) {
        Ok(x) => x,
        Err(e) => {
            return no_store(
                (
                    StatusCode::BAD_REQUEST,
                    Json(json!({"st":1002,"msg":e,"data":null})),
                )
                    .into_response(),
            )
        }
    };
    st.store
        .update(CONTENT_FILE, json!({"v":1,"blocks":{}}), true, |d| {
            if !d.is_object() {
                *d = json!({"v":1,"blocks":{}});
            }
            let root = d.as_object_mut().unwrap();
            if !root.get("blocks").map(|x| x.is_object()).unwrap_or(false) {
                root.insert("blocks".into(), json!({}));
            }
            root.get_mut("blocks")
                .unwrap()
                .as_object_mut()
                .unwrap()
                .insert(key.clone(), block.clone());
        });
    invalidate_content_snapshot();
    use sha2::Digest;
    let content = s(block.get("content"));
    let hash = hex::encode(sha2::Sha256::digest(content.as_bytes()))[..16].to_string();
    admin_audit(
        &st,
        &format!(
            "save_content key={} chars={} hash={} ip={}",
            key,
            content.chars().count(),
            hash,
            ip_hash(&ip)
        ),
    );
    no_store(Json(ok(block)).into_response())
}
pub async fn sw_content_delete(
    State(st): State<AppState>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Path(key): Path<String>,
) -> Response {
    let ip = ip_key(addr);
    if admin_auth(&h, true, &ip).is_none() {
        return hidden();
    }
    if key == "announcement" || key == "about" {
        return no_store(
            (
                StatusCode::BAD_REQUEST,
                Json(json!({"st":1002,"msg":"内置板块只能停用，不能删除","data":null})),
            )
                .into_response(),
        );
    }
    if !valid_key(&key) {
        return hidden();
    }
    let mut existed = false;
    st.store
        .update(CONTENT_FILE, json!({"v":1,"blocks":{}}), true, |d| {
            existed = d
                .get_mut("blocks")
                .and_then(|x| x.as_object_mut())
                .map(|x| x.remove(&key).is_some())
                .unwrap_or(false);
        });
    invalidate_content_snapshot();
    if existed {
        admin_audit(
            &st,
            &format!("delete_content key={} ip={}", key, ip_hash(&ip)),
        );
    }
    no_store(Json(ok(json!({"deleted":existed}))).into_response())
}

pub async fn sw_page() -> Response {
    let nonce = random_b64(16);
    let html = SW_HTML.replace("__CSP_NONCE__", &nonce);
    let mut r = Response::new(axum::body::Body::from(html));
    let h = r.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_str(&format!(
            "default-src 'none'; script-src 'nonce-{nonce}'; style-src 'unsafe-inline'; connect-src 'self'; form-action 'self'; base-uri 'none'; frame-ancestors 'none'"
        ))
        .unwrap_or(HeaderValue::from_static("default-src 'none'")),
    );
    no_store(r)
}

pub async fn admin_honeypot() -> Response {
    static_page(HONEYPOT_HTML, StatusCode::OK)
}
pub async fn admin_honeypot_login() -> Response {
    static_page(HONEYPOT_FAIL_HTML, StatusCode::UNAUTHORIZED)
}
fn static_page(html: &'static str, status: StatusCode) -> Response {
    let mut r = Response::new(axum::body::Body::from(html));
    *r.status_mut() = status;
    r.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    r.headers_mut().insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("default-src 'none'; style-src 'unsafe-inline'; form-action 'self'; base-uri 'none'; frame-ancestors 'none'"),
    );
    no_store(r)
}

const HONEYPOT_HTML: &str = r#"<!doctype html><html lang="zh-CN"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>管理后台</title><style>body{margin:0;min-height:100vh;display:grid;place-items:center;background:#f3f4f6;font-family:system-ui,-apple-system,sans-serif}form{width:min(360px,90vw);padding:32px;border-radius:12px;background:white;box-shadow:0 10px 35px #0001}h1{font-size:22px;margin:0 0 24px}input{width:100%;box-sizing:border-box;margin:8px 0 14px;padding:11px;border:1px solid #d1d5db;border-radius:7px}button{width:100%;padding:11px;border:0;border-radius:7px;background:#2563eb;color:white;font-weight:650}</style></head><body><form method="post" action="/admin/login"><h1>管理后台</h1><label>用户名<input name="username" autocomplete="username" required></label><label>密码<input name="password" type="password" autocomplete="current-password" required></label><button>登录</button></form></body></html>"#;
const HONEYPOT_FAIL_HTML: &str = r#"<!doctype html><html lang="zh-CN"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>管理后台</title><style>body{margin:0;min-height:100vh;display:grid;place-items:center;background:#f3f4f6;font-family:system-ui,-apple-system,sans-serif}.box{width:min(360px,90vw);padding:32px;border-radius:12px;background:white;box-shadow:0 10px 35px #0001;text-align:center}a{color:#2563eb}</style></head><body><div class="box"><h1>登录失败</h1><p>用户名或密码错误。</p><p><a href="/admin">返回登录</a></p></div></body></html>"#;

const SW_HTML: &str = r##"<!doctype html><html lang="zh-CN"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>内容运营</title><style>
:root{color-scheme:light dark}body{margin:0;font-family:system-ui,-apple-system,BlinkMacSystemFont,"Segoe UI",sans-serif;background:#f6f7f9;color:#172033}main{max-width:920px;margin:0 auto;padding:28px 16px}section{background:white;border:1px solid #e5e7eb;border-radius:12px;padding:18px;margin:14px 0;box-shadow:0 1px 3px #00000008}h1{font-size:24px;margin:0 0 14px}h2{font-size:18px;margin:0 0 12px}label{display:block;font-size:13px;color:#556;margin:10px 0 5px}input,textarea,select{box-sizing:border-box;width:100%;padding:10px;border:1px solid #ccd2dd;border-radius:8px;font:inherit;background:white;color:#172033}textarea{min-height:150px;resize:vertical;line-height:1.55}button{border:0;border-radius:8px;background:#1d4ed8;color:white;padding:9px 14px;font-weight:650;cursor:pointer}button.secondary{background:#6b7280}button.danger{background:#b91c1c}.row{display:flex;gap:10px;align-items:end;flex-wrap:wrap}.row>*{flex:1}.row button{flex:0 0 auto}.muted{color:#687385;font-size:12px}.error{color:#b91c1c}.ok{color:#047857}.hidden{display:none}.top{display:flex;justify-content:space-between;align-items:center}.check{display:flex;gap:6px;align-items:center}.check input{width:auto}@media(prefers-color-scheme:dark){body{background:#111827;color:#e5e7eb}section,input,textarea,select{background:#1f2937;color:#e5e7eb;border-color:#374151}label,.muted{color:#9ca3af}}
</style></head><body><main><div class="top"><h1>内容运营</h1><button id="logout" class="secondary hidden">退出</button></div><section id="loginBox"><h2>管理员登录</h2><form id="loginForm"><label>管理令牌</label><input id="token" type="password" autocomplete="current-password" required><p><button>进入</button></p></form><p class="muted">令牌不会写入页面；会话 12 小时过期。</p></section><div id="app" class="hidden"><section><h2>新增板块</h2><div class="row"><div><label>Key（英文/数字/_/-）</label><input id="newKey" maxlength="32" placeholder="notice_bar"></div><div><label>标题</label><input id="newTitle" maxlength="80" placeholder="新板块"></div><button id="create">创建</button></div></section><div id="blocks"></div></div><p id="msg" class="muted"></p></main><template id="blockTpl"><section class="block"><h2 class="title"></h2><p class="muted meta"></p><label>标题</label><input class="bTitle" maxlength="80"><label>内容</label><textarea class="bContent" maxlength="20000"></textarea><div class="row"><div><label>格式</label><select class="bFormat"><option value="markdown">Markdown/白名单 HTML</option><option value="text">纯文本</option></select></div><div><label>排序</label><input class="bSort" type="number" min="-9999" max="9999"></div><label class="check"><input class="bEnabled" type="checkbox">启用</label><button class="save">保存</button><button class="del danger">删除</button></div></section></template><script nonce="__CSP_NONCE__">
'use strict';
const $=x=>document.querySelector(x),msg=$('#msg'),api='/api/sliverwhale';let csrf='';
function say(t,ok){msg.textContent=t;msg.className=ok?'ok':'error'}
async function req(path,opt){const o=opt||{};o.headers=Object.assign({'content-type':'application/json'},o.headers||{});if(csrf)o.headers['x-admin-csrf']=csrf;const r=await fetch(api+path,o);if(r.status===404)throw new Error('unauthorized');const j=await r.json().catch(()=>({msg:'请求失败'}));if(!r.ok||j.st!==1001)throw new Error(j.msg||'请求失败');return j.data}
async function load(){const d=await req('/content');csrf=d.csrf||csrf;$('#loginBox').classList.add('hidden');$('#app').classList.remove('hidden');$('#logout').classList.remove('hidden');render(d.blocks||[])}
function render(blocks){const box=$('#blocks');box.textContent='';for(const b of blocks){const node=$('#blockTpl').content.cloneNode(true),sec=node.querySelector('.block');sec.dataset.key=b.key;node.querySelector('.title').textContent=(b.title||b.key)+'（'+b.key+'）';node.querySelector('.meta').textContent='更新于 '+new Date(b.updated_at||0).toLocaleString()+' · '+(b.content||'').length+' 字';node.querySelector('.bTitle').value=b.title||'';node.querySelector('.bContent').value=b.content||'';node.querySelector('.bFormat').value=b.format||'markdown';node.querySelector('.bSort').value=b.sort||0;node.querySelector('.bEnabled').checked=!!b.enabled;const fixed=b.key==='announcement'||b.key==='official_copy';node.querySelector('.del').classList.toggle('hidden',fixed);node.querySelector('.save').onclick=()=>save(sec);node.querySelector('.del').onclick=()=>del(sec);box.appendChild(node)}}
function blockFrom(sec){return{key:sec.dataset.key,title:sec.querySelector('.bTitle').value,content:sec.querySelector('.bContent').value,format:sec.querySelector('.bFormat').value,sort:Number(sec.querySelector('.bSort').value||0),enabled:sec.querySelector('.bEnabled').checked}}
async function save(sec){try{await req('/content',{method:'POST',body:JSON.stringify(blockFrom(sec))});say('已保存',true);await load()}catch(e){say(e.message||'保存失败')}}
async function del(sec){if(!confirm('确定删除这个板块？'))return;try{await req('/content/'+encodeURIComponent(sec.dataset.key),{method:'DELETE'});say('已删除',true);await load()}catch(e){say(e.message||'删除失败')}}
$('#loginForm').onsubmit=async ev=>{ev.preventDefault();try{const d=await req('/session',{method:'POST',body:JSON.stringify({token:$('#token').value})});csrf=d.csrf||'';$('#token').value='';say('');await load()}catch(e){say('登录失败或后台未启用')}};
$('#create').onclick=async()=>{const key=$('#newKey').value.trim(),title=$('#newTitle').value.trim();if(!key||!title){say('请填写 key 和标题');return}try{await req('/content',{method:'POST',body:JSON.stringify({key,title,content:'',format:'markdown',enabled:false,sort:100})});$('#newKey').value='';$('#newTitle').value='';say('已创建',true);await load()}catch(e){say(e.message||'创建失败')}};
$('#logout').onclick=async()=>{try{await req('/session',{method:'DELETE'})}catch(e){}csrf='';$('#app').classList.add('hidden');$('#logout').classList.add('hidden');$('#loginBox').classList.remove('hidden')};
req('/content').then(d=>{csrf=d.csrf||'';$('#loginBox').classList.add('hidden');$('#app').classList.remove('hidden');$('#logout').classList.remove('hidden');render(d.blocks||[])}).catch(()=>{});
</script></body></html>"##;
