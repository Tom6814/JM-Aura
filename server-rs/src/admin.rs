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
fn admin_token_min_len() -> usize {
    std::env::var("JM_AURA_ADMIN_TOKEN_MIN_LEN")
        .ok()
        .and_then(|x| x.trim().parse::<usize>().ok())
        .unwrap_or(24)
        .clamp(12, 128)
}
fn admin_enabled() -> bool {
    admin_token().len() >= admin_token_min_len()
}
fn dashboard_enabled() -> bool {
    matches!(
        std::env::var("JM_AURA_DASHBOARD")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str(),
        "1" | "true" | "yes" | "on"
    )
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
pub(crate) fn no_store(mut r: Response) -> Response {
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
pub(crate) fn hidden() -> Response {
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
pub(crate) fn ip_key(addr: SocketAddr) -> String {
    addr.ip().to_string()
}
pub(crate) fn ip_hash(ip: &str) -> String {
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
pub(crate) enum AdminAuth {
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
pub(crate) fn admin_auth(h: &HeaderMap, write: bool, ip: &str) -> Option<AdminAuth> {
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
pub(crate) fn csrf_for(auth: &AdminAuth) -> String {
    match auth {
        AdminAuth::Bearer => String::new(),
        AdminAuth::Session { csrf } => csrf.clone(),
    }
}
pub(crate) fn admin_audit(st: &AppState, line: &str) {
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
pub(crate) fn valid_key(key: &str) -> bool {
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
fn allowed_block_key(key: &str) -> bool {
    matches!(key, "announcement" | "about" | "changelog")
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
    let about_seed = normalize_text(
        &std::env::var("JM_AURA_ABOUT")
            .unwrap_or_default()
            .replace("\\n", "\n"),
    );
    let about = if !about_seed.is_empty() {
        about_seed
    } else if !official.is_empty() {
        official.clone()
    } else {
        "JM-Aura 是一个禁漫天堂 JMComic 的在线阅读、下载平台，希望让你在哪里都能舒服顺畅地读完喜欢的本子。\n\n由一位喜欢看本子的同学在闲余时间独立开发维护，只想给同好们留一个纯净的小角落。\n\n也许有一天它会关闭，但**永远不会变质**：我们会努力保持无广告喵！\n\n但说实话，作者只是一名穷学生，服务器费用并不便宜喵（约 120/月）+ 流量费用（约 0.8/GB，好贵！）。如果你愿意，一点点心意就能让它多陪大家一阵子喵！".to_string()
    };
    let changelog = std::env::var("JM_AURA_CHANGELOG")
        .ok()
        .map(|x| normalize_text(&x.replace("\\n", "\n")))
        .filter(|x| !x.is_empty())
        .unwrap_or_else(|| {
            "## 更新日志\n\n- Rust 高性能后端上线\n- 内容运营后台上线\n- 图片 CDN 缓存优化\n".into()
        });
    json!({
        "announcement": {"key":"announcement","title":"公告","content":ann,"format":"markdown","enabled":!ann.is_empty(),"sort":0},
        "about": {"key":"about","title":"关于","content":about,"format":"markdown","enabled":true,"sort":10},
        "changelog": {"key":"changelog","title":"更新日志","content":changelog,"format":"markdown","enabled":true,"sort":20}
    })
}
fn ensure_content(store: &Store) {
    ENSURE_CONTENT.call_once(|| {
        let defaults = block_defaults();
        store.update(CONTENT_FILE, json!({"v":2,"blocks":{}}), true, |d| {
            if !d.is_object() {
                *d = json!({"v":2,"blocks":{}});
            }
            let root = d.as_object_mut().unwrap();
            root.insert("v".into(), json!(3));
            if !root.get("blocks").map(|x| x.is_object()).unwrap_or(false) {
                root.insert("blocks".into(), json!({}));
            }
            // 固定内置板块始终补齐；自定义/旧官语板块不再公开或显示。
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
    crate::api::packed_invalidate("content:all");
    for key in ["announcement", "about", "changelog"] {
        crate::api::packed_invalidate(&format!("content:{key}"));
    }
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
        .filter(|x| allowed_block_key(&s(x.get("key"))))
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
    if !allowed_block_key(key) {
        return String::new();
    }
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
pub async fn content_blocks(State(st): State<AppState>, h: HeaderMap) -> Response {
    if let Some(r) = crate::api::packed_lookup("content:all", &h) {
        return r;
    }
    let doc = content_doc(&st.store);
    crate::api::packed_json(
        "content:all".into(),
        3600,
        &h,
        json!({"blocks":sorted_blocks(&doc,true)}),
    )
}
pub async fn content_block(
    State(st): State<AppState>,
    Path(key): Path<String>,
    h: HeaderMap,
) -> Response {
    if !valid_key(&key) || !allowed_block_key(&key) {
        return hidden();
    }
    let cache_key = format!("content:{key}");
    if let Some(r) = crate::api::packed_lookup(&cache_key, &h) {
        return r;
    }
    let doc = content_doc(&st.store);
    let v = doc
        .pointer(&format!("/blocks/{key}"))
        .cloned()
        .unwrap_or(Value::Null);
    if !v.get("enabled").and_then(|x| x.as_bool()).unwrap_or(false) {
        return hidden();
    }
    crate::api::packed_json(
        cache_key,
        3600,
        &h,
        json!({"key":key,"title":s(v.get("title")),"content":s(v.get("content")),"format":s(v.get("format")),"updated_at":i(v.get("updated_at"))}),
    )
}
fn clean_block(input: &Value, existing: Option<&Value>) -> Result<(String, Value), String> {
    let key = s(input.get("key"));
    if !valid_key(&key) {
        return Err("key 只能包含 2-32 位字母、数字、_ 或 -".into());
    }
    if !allowed_block_key(&key) {
        return Err("只允许内置内容板块".into());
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
fn mask_guest(key: &str) -> String {
    let raw = key.strip_prefix("g:").unwrap_or(key);
    if raw.len() <= 10 {
        format!("访客 {raw}")
    } else {
        format!("访客 {}…{}", &raw[..4], &raw[raw.len() - 4..])
    }
}

fn mask_order(order: &str) -> String {
    if order.len() <= 8 {
        return "*".repeat(order.len());
    }
    format!("{}…{}", &order[..4], &order[order.len() - 4..])
}

fn users_summary(st: &AppState) -> Value {
    crate::api::afdian_migrate_legacy(st);
    let t = now();
    let users_doc = st.store.doc("site_users.json");
    let users = users_doc
        .get("users")
        .and_then(|x| x.as_object())
        .cloned()
        .unwrap_or_default();
    let mut bindings = std::collections::HashMap::<String, (String, i64, String)>::new();
    if let Some(orders) = st
        .store
        .doc("afdian_bindings.json")
        .get("orders")
        .and_then(|x| x.as_object())
    {
        for (order, rec) in orders {
            let user = s(rec.get("u"));
            if user.is_empty() {
                continue;
            }
            let at = rec.get("at").and_then(|x| x.as_i64()).unwrap_or(0);
            let amount = s(rec.get("amt"));
            let replace = bindings.get(&user).map(|x| at >= x.1).unwrap_or(true);
            if replace {
                bindings.insert(user, (order.clone(), at, amount));
            }
        }
    }
    let mut admin_total = 0usize;
    for (_, u) in users.iter() {
        if u.get("is_admin").and_then(|x| x.as_bool()).unwrap_or(false) {
            admin_total += 1;
        }
    }
    let mut online_rows = vec![];
    for e in st.online.iter() {
        let last_seen = *e.value();
        if last_seen < t - 1800 {
            continue;
        }
        let key = e.key().clone();
        if key.starts_with("g:") {
            online_rows.push(json!({
                "id": key,
                "name": mask_guest(&key),
                "type": "guest",
                "last_seen": last_seen,
                "active_seconds": (t-last_seen).max(0),
                "afdian": {"bound": false},
            }));
        } else {
            let udoc = users.get(&key).cloned().unwrap_or(Value::Null);
            let binding = bindings.get(&key);
            online_rows.push(json!({
                "id": key,
                "name": key,
                "type": "account",
                "last_seen": last_seen,
                "active_seconds": (t-last_seen).max(0),
                "created_at": udoc.get("created_at").and_then(|x| x.as_i64()).unwrap_or(0),
                "is_admin": udoc.get("is_admin").and_then(|x| x.as_bool()).unwrap_or(false),
                "afdian": binding.map(|(order,at,amount)| json!({
                    "bound": true,
                    "bound_at": at,
                    "amount": amount,
                    "order_masked": mask_order(order),
                })).unwrap_or_else(|| json!({"bound": false})),
            }));
        }
    }
    online_rows.sort_by_key(|x| -(x.get("last_seen").and_then(|v| v.as_i64()).unwrap_or(0)));
    online_rows.truncate(240);
    json!({
        "registered_total": users.len(),
        "admin_total": admin_total,
        "afdian_bound_total": bindings.len(),
        "online": online_rows,
    })
}

fn downloads_summary(st: &AppState) -> Value {
    let mut rows = vec![];
    let mut queued = 0usize;
    let mut running = 0usize;
    let mut comic = 0usize;
    let mut novel = 0usize;
    for e in st.dl.tasks.iter() {
        let task = e.value();
        let status = s(task.get("status"));
        let stage = s(task.get("stage"));
        let active = matches!(
            status.as_str(),
            "queued" | "running" | "downloading" | "packing" | "zipping"
        );
        if !active {
            continue;
        }
        let is_novel = !s(task.get("novel_id")).is_empty();
        if status == "queued" {
            queued += 1;
        } else {
            running += 1;
        }
        if is_novel {
            novel += 1;
        } else {
            comic += 1;
        }
        let title = if is_novel {
            s(task.get("novel_title"))
        } else {
            s(task.get("album_title"))
        };
        rows.push(json!({
            "task_id": s(task.get("task_id")),
            "kind": if is_novel {"novel"} else {"comic"},
            "source": s(task.get("source")),
            "work_id": if is_novel {s(task.get("novel_id"))} else {s(task.get("album_id"))},
            "title": title,
            "status": status,
            "stage": stage,
            "message": s(task.get("message")),
            "percent": task.get("percent").and_then(|x| x.as_f64()).unwrap_or(0.0),
            "total": if is_novel {i(task.get("total_chapters"))} else {i(task.get("total_images"))},
            "done": if is_novel {i(task.get("downloaded_chapters"))} else {i(task.get("downloaded_images"))},
            "failed": if is_novel {i(task.get("failed_chapters"))} else {0},
            "owner": s(task.get("owner")),
            "created_at": i(task.get("created_at")),
        }));
    }
    rows.sort_by_key(|x| x.get("created_at").and_then(|v| v.as_i64()).unwrap_or(0));
    rows.truncate(80);
    json!({
        "active": queued+running,
        "queued": queued,
        "running": running,
        "comic_active": comic,
        "novel_active": novel,
        "items": rows,
    })
}

pub async fn sw_stats(
    State(st): State<AppState>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    h: HeaderMap,
) -> Response {
    let ip = ip_key(addr);
    if !dashboard_enabled() {
        return hidden();
    }
    let Some(auth) = admin_auth(&h, false, &ip) else {
        return hidden();
    };
    let cache = json!({
        "upstream_api": st.jm.cache_stats(),
        "packed_responses": crate::api::json_resp_cache_stats(),
        "images": st.img.stats(),
    });
    let mut snap = st.stats.snapshot(&st.online, cache, st.dl.tasks.len());
    if let Some(root) = snap.as_object_mut() {
        root.insert("downloads".into(), downloads_summary(&st));
        root.insert("users".into(), users_summary(&st));
    }
    no_store(Json(ok(json!({"stats":snap,"csrf":csrf_for(&auth)}))).into_response())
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
            json!({"blocks":sorted_blocks(&doc,false),"csrf":csrf_for(&auth),"stats_enabled":dashboard_enabled()}),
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
    if allowed_block_key(&key) {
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
