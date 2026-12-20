use crate::{
    bika::Bika,
    img::Img,
    jm::{Jm, IMAGE_DOMAINS},
    state::{
        create_session, delete_session, hash_pw_async, norm_user, random_b64, session_user,
        site_user, verify_pw_async, Store,
    },
    util::*,
};
use axum::{
    body::Body,
    extract::{Path, Query, State},
    http::{header, HeaderMap, HeaderName, HeaderValue, Method, Request, StatusCode},
    middleware,
    response::{IntoResponse, Response},
    routing::{delete, get, post, put},
    Extension, Json, Router,
};
use base64::{engine::general_purpose, Engine as _};
use bytes::Bytes;
use futures::StreamExt;
use include_dir::{include_dir, Dir};
use rand::RngCore;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::Duration,
};

static WEBDIST: Dir<'_> = include_dir!("$CARGO_MANIFEST_DIR/../server/internal/app/webdist");
#[derive(Clone)]
pub struct AppState {
    pub store: Store,
    pub jm: Jm,
    pub bika: Bika,
    pub img: Img,
    pub dl: crate::download::Dl,
    pub online: Arc<dashmap::DashMap<String, i64>>,
    pub stats: Arc<crate::stats::Stats>,
}
#[derive(Clone)]
pub struct Identity {
    pub user: String,
    pub site_user: String,
    pub guest: bool,
}
pub fn qv(q: &HashMap<String, String>, k: &str, def: &str) -> String {
    q.get(k).cloned().unwrap_or_else(|| def.into())
}
pub fn qi(q: &HashMap<String, String>, k: &str, def: i64) -> i64 {
    q.get(k).and_then(|x| x.parse().ok()).unwrap_or(def)
}
fn env(data: Value) -> Json<Value> {
    Json(ok(data))
}
fn fail(st: i64, msg: &str) -> Json<Value> {
    Json(errst(st, msg))
}

static PACKED_HIT: AtomicU64 = AtomicU64::new(0);
static PACKED_MISS: AtomicU64 = AtomicU64::new(0);
struct PackedJson {
    plain: Bytes,
    gzip: Bytes,
    exp: i64,
}
static JSON_RESP_CACHE: once_cell::sync::Lazy<moka::sync::Cache<String, Arc<PackedJson>>> =
    once_cell::sync::Lazy::new(|| {
        moka::sync::Cache::builder()
            .max_capacity(32 * 1024 * 1024)
            .weigher(|_: &String, v: &Arc<PackedJson>| -> u32 {
                (v.plain.len() + v.gzip.len() + 128).min(u32::MAX as usize) as u32
            })
            .build()
    });
pub(crate) fn packed_lookup(key: &str, h: &HeaderMap) -> Option<Response> {
    let accepts_gzip = h
        .get(header::ACCEPT_ENCODING)
        .and_then(|x| x.to_str().ok())
        .map(|x| x.split(',').any(|v| v.trim().starts_with("gzip")))
        .unwrap_or(false);
    let p = JSON_RESP_CACHE.get(key)?;
    if p.exp <= now() {
        return None;
    }
    PACKED_HIT.fetch_add(1, Ordering::Relaxed);
    let body = if accepts_gzip {
        p.gzip.clone()
    } else {
        p.plain.clone()
    };
    let mut r = Response::new(Body::from(body));
    let hs = r.headers_mut();
    hs.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    hs.insert(header::VARY, HeaderValue::from_static("accept-encoding"));
    hs.insert("x-response-cache", HeaderValue::from_static("hit"));
    if accepts_gzip {
        hs.insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
    }
    Some(r)
}
pub(crate) fn packed_invalidate(key: &str) {
    JSON_RESP_CACHE.invalidate(key);
}
pub(crate) fn packed_json(key: String, ttl: u64, h: &HeaderMap, data: Value) -> Response {
    packed_value(key, ttl, h, data, true)
}
fn packed_raw_json(key: String, ttl: u64, h: &HeaderMap, data: Value) -> Response {
    packed_value(key, ttl, h, data, false)
}
fn packed_value(key: String, ttl: u64, h: &HeaderMap, data: Value, wrap: bool) -> Response {
    let accepts_gzip = h
        .get(header::ACCEPT_ENCODING)
        .and_then(|x| x.to_str().ok())
        .map(|x| x.split(',').any(|v| v.trim().starts_with("gzip")))
        .unwrap_or(false);
    PACKED_MISS.fetch_add(1, Ordering::Relaxed);
    let body_value = if wrap { ok(data) } else { data };
    let plain = Bytes::from(serde_json::to_vec(&body_value).unwrap_or_else(|_| b"null".to_vec()));
    let gzip = {
        use std::io::Write;
        let mut e = flate2::write::GzEncoder::new(
            Vec::with_capacity(plain.len() / 3 + 64),
            flate2::Compression::new(6),
        );
        let _ = e.write_all(&plain);
        Bytes::from(e.finish().unwrap_or_else(|_| plain.to_vec()))
    };
    let p = Arc::new(PackedJson {
        plain: plain.clone(),
        gzip: gzip.clone(),
        exp: now() + ttl as i64,
    });
    JSON_RESP_CACHE.insert(key.to_string(), p.clone());
    let body = if accepts_gzip { gzip } else { plain };
    let mut r = Response::new(Body::from(body));
    let hs = r.headers_mut();
    hs.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    hs.insert(header::VARY, HeaderValue::from_static("accept-encoding"));
    hs.insert("x-response-cache", HeaderValue::from_static("miss"));
    if accepts_gzip {
        hs.insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
    }
    r
}
fn uncached_rule(st: &AppState, id: &Identity, src: &str) -> bool {
    !rule_active(&filter_rule(&st.store, &id.user, src))
}
pub(crate) fn json_resp_cache_stats() -> Value {
    json!({"entries":JSON_RESP_CACHE.entry_count(),"bytes":JSON_RESP_CACHE.weighted_size(),"hits":PACKED_HIT.load(Ordering::Relaxed),"misses":PACKED_MISS.load(Ordering::Relaxed)})
}
fn parse_cookies(h: &HeaderMap) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for v in h.get_all(header::COOKIE) {
        if let Ok(s) = v.to_str() {
            for p in s.split(';') {
                if let Some((a, b)) = p.trim().split_once('=') {
                    out.insert(a.into(), b.into());
                }
            }
        }
    }
    out
}
static BASIC_AUTH_CACHE: once_cell::sync::Lazy<dashmap::DashMap<String, (bool, String, i64)>> =
    once_cell::sync::Lazy::new(dashmap::DashMap::new);
static BASIC_AUTH_ATTEMPTS: once_cell::sync::Lazy<dashmap::DashMap<String, Vec<i64>>> =
    once_cell::sync::Lazy::new(dashmap::DashMap::new);
fn basic_cache_key(user: &str, pass: &str) -> String {
    use sha2::Digest;
    hex::encode(sha2::Sha256::digest(
        format!("jm-aura-basic\0{user}\0{pass}").as_bytes(),
    ))
}
fn basic_fail_exceeded(key: &str) -> bool {
    let cutoff = now() - 300;
    if let Some(mut hits) = BASIC_AUTH_ATTEMPTS.get_mut(&format!("fail:{key}")) {
        hits.retain(|x| *x > cutoff);
        return hits.len() >= 10;
    }
    false
}
fn basic_fail_record(key: &str) {
    if BASIC_AUTH_ATTEMPTS.len() >= 4096 {
        BASIC_AUTH_ATTEMPTS.clear();
    }
    let cutoff = now() - 300;
    let mut hits = BASIC_AUTH_ATTEMPTS
        .entry(format!("fail:{key}"))
        .or_default();
    hits.retain(|x| *x > cutoff);
    hits.push(now());
}
fn request_ip_key(headers: &HeaderMap, req: &Request<Body>) -> String {
    if let Some(x) = headers
        .get("x-forwarded-for")
        .and_then(|x| x.to_str().ok())
        .and_then(|x| x.split(',').next())
        .map(str::trim)
        .filter(|x| !x.is_empty())
    {
        return x.to_string();
    }
    req.extensions()
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        .map(|x| x.0.ip().to_string())
        .unwrap_or_else(|| "unknown".into())
}
pub async fn identity_mw(
    State(st): State<AppState>,
    mut req: Request<Body>,
    next: middleware::Next,
) -> Response {
    let c = parse_cookies(req.headers());
    let mut site = String::new();
    if let Some(sid) = c.get("jm_aura_sid") {
        site = session_user(&st.store, sid);
    }
    let auth_supplied = req.headers().contains_key(header::AUTHORIZATION);
    if site.is_empty() {
        if let Some(auth) = req
            .headers()
            .get(header::AUTHORIZATION)
            .and_then(|x| x.to_str().ok())
        {
            if let Some(tok) = auth.strip_prefix("Bearer ") {
                if let Some(rec) = OAUTH_TOKENS.get(tok) {
                    site = s(rec.get("user"));
                }
                if site.is_empty() {
                    site = session_user(&st.store, tok);
                }
            }
            if site.is_empty() {
                if let Some(b64) = auth.strip_prefix("Basic ") {
                    if let Ok(raw) = general_purpose::STANDARD.decode(b64) {
                        if let Ok(txt) = String::from_utf8(raw) {
                            if let Some((u, p)) = txt.split_once(':') {
                                let nu = norm_user(u);
                                if !nu.is_empty() {
                                    let key = basic_cache_key(&nu, p);
                                    let cached_ok = BASIC_AUTH_CACHE
                                        .get(&key)
                                        .filter(|ent| ent.2 > now())
                                        .map(|ent| ent.0)
                                        .unwrap_or(false);
                                    let mut ok = cached_ok;
                                    if !ok {
                                        let ipkey = request_ip_key(req.headers(), &req);
                                        if !basic_fail_exceeded(&ipkey) {
                                            ok = mcp_verify_aura_account(&st, &nu, p).await;
                                            if ok {
                                                if BASIC_AUTH_CACHE.len() >= 128 {
                                                    BASIC_AUTH_CACHE.clear();
                                                }
                                                BASIC_AUTH_CACHE
                                                    .insert(key, (true, nu.clone(), now() + 600));
                                            } else {
                                                basic_fail_record(&ipkey);
                                            }
                                        }
                                    }
                                    if ok {
                                        site = nu;
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    if site.is_empty() && auth_supplied && req.uri().path().starts_with("/api/mcp") {
        let mut resp = (
            StatusCode::UNAUTHORIZED,
            Json(json!({"jsonrpc":"2.0","id":null,"error":{"code":-32600,"message":"认证失败","data":{"http_status":401}}})),
        )
            .into_response();
        resp.headers_mut().insert(
            header::WWW_AUTHENTICATE,
            HeaderValue::from_static(r#"Bearer realm="jm-aura""#),
        );
        resp.headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        return resp;
    }
    let request_path = req.uri().path().to_string();
    let image_or_static = request_path.starts_with("/api/chapter_image")
        || request_path.starts_with("/api/image-proxy")
        || request_path.starts_with("/img/proxy")
        || request_path.starts_with("/assets/");
    let mut user = site.clone();
    let mut newgid = None;
    if user.is_empty() {
        if let Some(g) = c
            .get("jm_aura_gid")
            .filter(|x| x.len() >= 8 && x.len() < 100)
        {
            user = format!("g:{g}");
        } else if image_or_static {
            user = "anon".into();
        } else {
            let g = random_b64(18);
            user = format!("g:{g}");
            newgid = Some(g);
        }
    }
    if user != "anon" {
        let t = now();
        let should_update = st
            .online
            .get(&user)
            .map(|v| t - *v >= 15)
            .unwrap_or(true);
        if should_update {
            st.online.insert(user.clone(), t);
        }
    }
    let id = Identity {
        user: user.clone(),
        site_user: site,
        guest: user.starts_with("g:") || user == "anon",
    };
    req.extensions_mut().insert(id);
    let started = std::time::Instant::now();
    let mut resp = next.run(req).await;
    st.stats
        .record_request(&request_path, resp.status().as_u16(), started.elapsed());
    if let Some(g) = newgid {
        if !image_or_static {
            if let Ok(v) = HeaderValue::from_str(&format!(
                "jm_aura_gid={g}; Path=/; Max-Age=31536000; SameSite=Lax"
            )) {
                resp.headers_mut().append(header::SET_COOKIE, v);
            }
        }
    }
    resp
}
fn id_of(req: &axum::http::request::Parts) -> Identity {
    req.extensions
        .get::<Identity>()
        .cloned()
        .unwrap_or(Identity {
            user: "anon".into(),
            site_user: String::new(),
            guest: true,
        })
}
fn cookies_for(st: &Store, id: &Identity) -> HashMap<String, String> {
    st.read_cookies(&id.user)
}
fn bytes_resp(data: Bytes, ct: &str, cache: &str) -> Response {
    let len = data.len();
    let mut r = Response::new(Body::from(data));
    r.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(ct).unwrap_or(HeaderValue::from_static("application/octet-stream")),
    );
    r.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_str(cache).unwrap_or(HeaderValue::from_static("no-cache")),
    );
    if cache.starts_with("public") {
        r.headers_mut().insert(
            HeaderName::from_static("cdn-cache-control"),
            HeaderValue::from_str(cache)
                .unwrap_or(HeaderValue::from_static("public, max-age=604800")),
        );
        r.headers_mut().insert(
            HeaderName::from_static("cloudflare-cdn-cache-control"),
            HeaderValue::from_str(cache)
                .unwrap_or(HeaderValue::from_static("public, max-age=604800")),
        );
    }
    r.headers_mut().insert(
        header::CONTENT_LENGTH,
        HeaderValue::from_str(&len.to_string()).unwrap(),
    );
    r
}
fn mime(path: &str) -> &'static str {
    match path.rsplit('.').next().unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" => "application/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "woff2" => "font/woff2",
        "json" => "application/json",
        _ => "application/octet-stream",
    }
}
pub async fn spa(State(_): State<AppState>, req: Request<Body>) -> Response {
    let raw_path = req.uri().path();
    if raw_path == "/api"
        || raw_path.starts_with("/api/")
        || raw_path.starts_with("/.well-known/")
    {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"code":404,"st":404,"error":"Not Found","errorMsg":"Not Found"})),
        )
            .into_response();
    }
    let mut p = raw_path.trim_start_matches('/').to_string();
    if p.is_empty() {
        p = "index.html".into()
    }
    if p.contains("..") {
        p = "index.html".into()
    }
    let ae = req
        .headers()
        .get(header::ACCEPT_ENCODING)
        .and_then(|x| x.to_str().ok())
        .unwrap_or("");
    let want_br = ae.contains("br");
    let want_gz = ae.contains("gzip");
    let missing_file = WEBDIST.get_file(&p).is_none() && p.contains('.');
    let mut enc = "";
    let mut isindex = p == "index.html";
    let f = if !missing_file {
        if let Some(file) = (want_br)
            .then(|| WEBDIST.get_file(format!("{p}.br")))
            .flatten()
        {
            enc = "br";
            Some(file)
        } else if let Some(file) = (want_gz)
            .then(|| WEBDIST.get_file(format!("{p}.gz")))
            .flatten()
        {
            enc = "gzip";
            Some(file)
        } else if let Some(file) = WEBDIST.get_file(&p) {
            Some(file)
        } else {
            isindex = true;
            if want_br {
                if let Some(file) = WEBDIST.get_file("index.html.br") {
                    enc = "br";
                    Some(file)
                } else {
                    WEBDIST.get_file("index.html")
                }
            } else if want_gz {
                if let Some(file) = WEBDIST.get_file("index.html.gz") {
                    enc = "gzip";
                    Some(file)
                } else {
                    WEBDIST.get_file("index.html")
                }
            } else {
                WEBDIST.get_file("index.html")
            }
        }
    } else {
        None
    };
    let Some(f) = f else {
        return (StatusCode::NOT_FOUND, "not found").into_response();
    };
    let mut r = Response::new(Body::from(Bytes::from_static(f.contents())));
    let h = r.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(if isindex {
            "text/html; charset=utf-8"
        } else {
            mime(&p)
        }),
    );
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(if isindex {
            "no-cache"
        } else if p.starts_with("assets/") {
            "public, max-age=31536000, immutable"
        } else {
            "public, max-age=3600"
        }),
    );
    if !enc.is_empty() {
        h.insert(
            header::CONTENT_ENCODING,
            HeaderValue::from_static(enc),
        );
        h.insert(header::VARY, HeaderValue::from_static("Accept-Encoding"));
    }
    // 后台现在复用主站 SPA，因此整个静态入口都按同源应用处理：
    // 脚本只允许本站构建产物；MUI/Emotion 需要 inline style，但脚本不放行 inline。
    // 不设置 form-action，以免拦截 OAuth 授权回调跳转。
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(
            "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob: http: https:; connect-src 'self'; font-src 'self' data:; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; manifest-src 'self'",
        ),
    );
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("strict-origin-when-cross-origin"),
    );
    r
}

fn site_users_map_mut(d: &mut Value) -> &mut serde_json::Map<String, Value> {
    let compatible = d.get("users").and_then(|x| x.as_object()).is_some();
    if !compatible {
        let old = std::mem::replace(d, Value::Null);
        let mut users = serde_json::Map::new();
        if let Some(obj) = old.as_object() {
            if let Some(existing) = obj.get("users").and_then(|x| x.as_object()) {
                users = existing.clone();
            } else {
                for (k, v) in obj {
                    if v.get("salt_b64").is_some() && v.get("hash_b64").is_some() {
                        users.insert(k.clone(), v.clone());
                    }
                }
            }
        }
        *d = json!({"v":1,"users":users});
    }
    d.get_mut("users").and_then(|x| x.as_object_mut()).unwrap()
}

fn yaml_scalar(v: &str) -> String {
    let mut x = v.trim().to_string();
    if let Some(pos) = x.find(" #") {
        x.truncate(pos);
    }
    x = x.trim().trim_matches('"').trim_matches('\'').to_string();
    x
}
fn migrate_op_yml_credentials(st: &AppState, site_user_name: &str) {
    if site_user_name.is_empty() || !cred_get(st, site_user_name).0.is_empty() {
        return;
    }
    let mut candidates = vec![];
    if let Ok(p) = std::env::var("JM_AURA_CONFIG_PATH") {
        if !p.trim().is_empty() {
            candidates.push(PathBuf::from(p));
        }
    }
    candidates.push(PathBuf::from("config/op.yml"));
    candidates.push(PathBuf::from("../config/op.yml"));
    candidates.push(st.store.path("op.yml"));
    let Some(path) = candidates.into_iter().find(|p| p.is_file()) else {
        return;
    };
    let Ok(txt) = std::fs::read_to_string(&path) else {
        return;
    };
    let mut user = String::new();
    let mut pass = String::new();
    let mut out_lines = vec![];
    for line in txt.lines() {
        let trimmed = line.trim_start();
        let indent = line.len() - trimmed.len();
        if indent == 0 {
            if let Some(v) = trimmed.strip_prefix("username:") {
                user = yaml_scalar(v);
                continue;
            }
            if let Some(v) = trimmed.strip_prefix("password:") {
                pass = yaml_scalar(v);
                continue;
            }
        }
        out_lines.push(line);
    }
    if !user.is_empty() && !pass.is_empty() {
        cred_set(st, site_user_name, &user, &pass);
        let mut rewritten = out_lines.join("\n");
        if txt.ends_with('\n') {
            rewritten.push('\n');
        }
        let tmp = path.with_extension("yml.tmp");
        if std::fs::write(&tmp, rewritten).is_ok() {
            let _ = std::fs::rename(tmp, &path);
        }
    }
}
fn migrate_legacy_cookies(st: &AppState, user: &str) {
    if user.is_empty() || !st.store.read_cookies(user).is_empty() {
        return;
    }
    let candidates = [
        PathBuf::from("config/cookies.json"),
        PathBuf::from("../config/cookies.json"),
        st.store.path("cookies.json"),
    ];
    let Some(path) = candidates.into_iter().find(|p| p.is_file()) else {
        return;
    };
    let Ok(txt) = std::fs::read_to_string(path) else {
        return;
    };
    let Ok(v) = serde_json::from_str::<Value>(&txt) else {
        return;
    };
    let mut cookies = HashMap::new();
    for (k, x) in obj(&v) {
        let val = match x {
            Value::String(s) => s,
            Value::Number(n) => n.to_string(),
            Value::Bool(b) => b.to_string(),
            _ => continue,
        };
        if !k.trim().is_empty() && !val.is_empty() {
            cookies.insert(k, val);
        }
    }
    if !cookies.is_empty() {
        st.store.write_cookies(user, &cookies);
    }
}
fn run_post_auth_migrations(st: &AppState, user: &str) {
    migrate_op_yml_credentials(st, user);
    migrate_legacy_cookies(st, user);
}
pub async fn site_login(
    State(st): State<AppState>,
    axum::extract::ConnectInfo(addr): axum::extract::ConnectInfo<std::net::SocketAddr>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let ip = headers
        .get("x-forwarded-for")
        .and_then(|x| x.to_str().ok())
        .and_then(|x| x.split(',').next())
        .map(str::trim)
        .filter(|x| !x.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| addr.ip().to_string());
    static LOGIN_RATE: once_cell::sync::Lazy<dashmap::DashMap<String, Vec<i64>>> =
        once_cell::sync::Lazy::new(dashmap::DashMap::new);
    if LOGIN_RATE.len() >= 4096 {
        LOGIN_RATE.clear();
    }
    let cutoff = now() - 60;
    let mut hits = LOGIN_RATE.entry(format!("login:{ip}")).or_default();
    hits.retain(|x| *x > cutoff);
    if hits.len() >= 10 {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            Json(errst(1006, "Rate limit exceeded")),
        )
            .into_response();
    }
    hits.push(now());
    drop(hits);

    let u = norm_user(body.get("username").and_then(|x| x.as_str()).unwrap_or(""));
    let pw = body.get("password").and_then(|x| x.as_str()).unwrap_or("");
    if u.is_empty() || pw.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(errst(1002, "Username and password required")),
        )
            .into_response();
    }
    match st.jm.login(&u, pw).await {
        Err(e) => {
            return (
                StatusCode::UNAUTHORIZED,
                Json(errst(1002, &format!("JM Login failed: {e}"))),
            )
                .into_response()
        }
        Ok((_raw, captured)) => {
            let salt = random_b64(16);
            let sb = general_purpose::STANDARD
                .decode(&salt)
                .unwrap_or_else(|_| salt.as_bytes().to_vec());
            let h = hash_pw_async(pw.to_string(), sb.clone()).await;
            st.store.update("site_users.json", json!({"v":1,"users":{}}), true, |d| {
                let users = site_users_map_mut(d);
                let old_admin = users
                    .get(&u)
                    .and_then(|x| x.get("is_admin"))
                    .and_then(|x| x.as_bool())
                    .unwrap_or(false);
                users.insert(
                    u.clone(),
                    json!({"salt_b64":general_purpose::STANDARD.encode(&sb),"hash_b64":general_purpose::STANDARD.encode(h),"is_admin":old_admin,"created_at":now()}),
                );
            });
            migrate_op_yml_credentials(&st, &u);
            cred_set(&st, &u, &u, pw);
            st.store.write_cookies(&u, &captured);
            migrate_legacy_cookies(&st, &u);
            jm_profile_store(&st, &u, &_raw);
            let sid = create_session(&st.store, &u);
            let is_admin = st.store.read_doc("site_users.json", |users| {
                site_user(users, &u)
                    .and_then(|x| x.get("is_admin"))
                    .and_then(|x| x.as_bool())
                    .unwrap_or(false)
            });
            let mut resp = Json(ok(json!({"username":u,"is_admin":is_admin}))).into_response();
            if let Ok(v) = HeaderValue::from_str(&format!(
                "jm_aura_sid={sid}; Path=/; HttpOnly; Max-Age=604800; SameSite=Lax"
            )) {
                resp.headers_mut().insert(header::SET_COOKIE, v);
            }
            resp
        }
    }
}
pub async fn site_me(State(st): State<AppState>, id: Extension<Identity>) -> Json<Value> {
    let id = id.0;
    if id.site_user.is_empty() {
        return fail(1014, "未登录");
    }
    let admin = st.store.read_doc("site_users.json", |users| {
        site_user(users, &id.site_user)
            .and_then(|x| x.get("is_admin"))
            .and_then(|x| x.as_bool())
            .unwrap_or(false)
    });
    env(json!({"username":id.site_user,"is_admin":admin}))
}
pub async fn site_logout(State(st): State<AppState>, req: Request<Body>) -> Response {
    if let Some(c) = req
        .headers()
        .get(header::COOKIE)
        .and_then(|x| x.to_str().ok())
    {
        for p in c.split(';') {
            if let Some((a, b)) = p.trim().split_once('=') {
                if a == "jm_aura_sid" {
                    delete_session(&st.store, b);
                }
            }
        }
    }
    let mut resp = Json(ok(json!({"status":"success"}))).into_response();
    resp.headers_mut().insert(
        header::SET_COOKIE,
        HeaderValue::from_static("jm_aura_sid=; Path=/; HttpOnly; Max-Age=0; SameSite=Lax"),
    );
    resp
}
pub async fn site_online(State(st): State<AppState>) -> Json<Value> {
    let cutoff = now() - 120;
    let n = st.online.iter().filter(|x| *x.value() >= cutoff).count();
    env(json!({"online":n}))
}
fn announcement_text(st: &AppState) -> String {
    crate::admin::content_text(&st.store, "announcement")
}
pub async fn config_get(State(st): State<AppState>, id: Extension<Identity>) -> Json<Value> {
    let id = id.0;
    let u = if id.site_user.is_empty() {
        String::new()
    } else {
        crate::api::cred_user(&st, &id.site_user)
    };
    let logged = !u.is_empty() && !st.store.read_cookies(&id.user).is_empty();
    let txt = announcement_text(&st);
    let about = crate::admin::content_text(&st.store, "about");
    Json(
        json!({"st":1001,"msg":"ok","username":u.clone(),"is_logged_in":logged,"announcement":txt.clone(),"about":about.clone(),"data":{"username":u,"is_logged_in":logged,"announcement":txt,"about":about}}),
    )
}
pub fn cred_active(st: &AppState, site: &str) -> String {
    let d = st.store.doc("credentials.json");
    s(d.pointer(&format!("/users/{}/active", site)))
}
pub fn cred_get(st: &AppState, site: &str) -> (String, String) {
    let d = st.store.doc("credentials.json");
    let mut u = cred_active(st, site);
    if u.is_empty() {
        let mut keys: Vec<String> = d
            .pointer(&format!("/users/{}/accounts", site))
            .and_then(|x| x.as_object())
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default();
        keys.sort();
        u = keys.first().cloned().unwrap_or_default()
    }
    let p = s(d.pointer(&format!("/users/{}/accounts/{}/password_plain", site, u)));
    (u, p)
}
pub fn cred_set(st: &AppState, site: &str, user: &str, pass: &str) {
    st.store
        .update("credentials.json", json!({"v":2,"users":{}}), true, |d| {
            if !d.is_object() {
                *d = json!({"v":2,"users":{}})
            }
            let root = d.as_object_mut().unwrap();
            root.insert("v".into(), json!(2));
            if !root.contains_key("users") {
                root.insert("users".into(), json!({}));
            }
            let users = root.get_mut("users").unwrap().as_object_mut().unwrap();
            if !users.contains_key(site) {
                users.insert(site.into(), json!({"accounts":{}}));
            }
            let b = users.get_mut(site).unwrap().as_object_mut().unwrap();
            if !b.contains_key("accounts") {
                b.insert("accounts".into(), json!({}));
            }
            let acc = b.get_mut("accounts").unwrap().as_object_mut().unwrap();
            acc.insert(
                user.into(),
                json!({"password_plain":pass,"password_keyring":false}),
            );
            b.insert("active".into(), json!(user));
        });
}
pub fn cred_clear(st: &AppState, site: &str) {
    st.store
        .update("credentials.json", json!({"v":2,"users":{}}), true, |d| {
            if let Some(b) = d
                .pointer_mut(&format!("/users/{site}"))
                .and_then(|x| x.as_object_mut())
            {
                b.insert("accounts".into(), json!({}));
                b.remove("active");
            }
        });
}
pub fn cred_user(st: &AppState, site: &str) -> String {
    cred_active(st, site)
}
pub async fn credentials_get(State(st): State<AppState>, id: Extension<Identity>) -> Json<Value> {
    let id = id.0;
    let u = cred_user(&st, &id.site_user);
    env(json!({"has_saved":!u.is_empty(),"username":u}))
}
pub async fn credentials_del(State(st): State<AppState>, id: Extension<Identity>) -> Json<Value> {
    let id = id.0;
    if !id.site_user.is_empty() {
        cred_clear(&st, &id.site_user)
    }
    env(json!({"status":"success"}))
}

fn parsev(b: &Bytes) -> Result<Value, String> {
    serde_json::from_slice(b).map_err(|e| e.to_string())
}
fn v2sum(item: &Value, withcat: bool) -> Option<Value> {
    let mut x = comic_summary(item)?;
    let mut m = item.clone();
    if let Some(o) = m.as_object_mut() {
        o.insert(
            "album_id".into(),
            x.get("comic_id").cloned().unwrap_or_default(),
        );
    }
    if std::env::var("JM_AURA_LIST_RAW")
        .map(|x| matches!(x.as_str(), "1" | "true" | "on"))
        .unwrap_or(false)
    {
        x.as_object_mut()?.insert("raw".into(), m);
    }
    if !withcat {
        x.as_object_mut()?.remove("category");
    }
    Some(x)
}
fn v2list(data: &Value, withcat: bool) -> Vec<Value> {
    let empty = vec![];
    let a = data
        .get("content")
        .or(data.get("list"))
        .and_then(|x| x.as_array())
        .unwrap_or(&empty);
    a.iter().filter_map(|x| v2sum(x, withcat)).collect()
}
async fn jm_relogin_saved(st: &AppState, id: &Identity) -> bool {
    if id.site_user.is_empty() {
        return false;
    }
    let (u, p) = cred_get(st, &id.site_user);
    if u.is_empty() || p.is_empty() {
        return false;
    }
    match st.jm.login(&u, &p).await {
        Ok((raw, ck)) => {
            st.store.write_cookies(&id.user, &ck);
            jm_profile_store(st, &id.user, &raw);
            true
        }
        Err(_) => false,
    }
}

async fn jm_data(
    st: &AppState,
    id: &Identity,
    path: &str,
    q: Vec<(String, String)>,
    shared: bool,
) -> Result<Value, String> {
    let ck = st.store.read_cookies(&id.user);
    let b = match st.jm.get(path, q.clone(), ck, shared).await {
        Ok(x) => x,
        Err(e) => {
            if e.contains("HTTP 401") && jm_relogin_saved(st, id).await {
                let ck = st.store.read_cookies(&id.user);
                st.jm.get(path, q, ck, shared).await?
            } else {
                return Err(e);
            }
        }
    };
    parsev(&b)
}
fn collect_cover_urls(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::Object(m) => {
            for k in ["image", "cover_url"] {
                if let Some(x) = m.get(k).and_then(|x| x.as_str()) {
                    if x.starts_with("http") && !out.iter().any(|y| y == x) {
                        out.push(x.into())
                    }
                }
            }
            for x in m.values() {
                collect_cover_urls(x, out)
            }
        }
        Value::Array(a) => {
            for x in a {
                collect_cover_urls(x, out)
            }
        }
        _ => {}
    }
}
fn prewarm_covers(st: AppState, v: &Value) {
    let mut urls = vec![];
    collect_cover_urls(v, &mut urls);
    if urls.is_empty() {
        return;
    }
    urls.truncate(240);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(1200)).await;
        futures::stream::iter(urls.into_iter().map(|u| {
            let st = st.clone();
            async move {
                if let Ok(raw) = st.img.fetch_fast(&u, 5).await {
                    if crate::img::dimensions(&raw.0)
                        .map(|(sw, _)| sw > 336)
                        .unwrap_or(false)
                    {
                        let key = format!("thumb:320:{u}");
                        let src = raw.0.clone();
                        let _ = st
                            .img
                            .transform(key, &src, move |b| crate::img::thumb(b, 320))
                            .await;
                    }
                }
            }
        }))
        .buffer_unordered(2)
        .collect::<Vec<_>>()
        .await;
    });
}
fn fillcovers(mut v: Value) -> Value {
    fn walk(v: &mut Value) {
        match v {
            Value::Object(m) => {
                let id = s(m.get("id").or(m.get("album_id")));
                if !id.is_empty() && !truthy(m.get("image").unwrap_or(&Value::Null)) {
                    m.insert("image".into(), json!(cover_url(&id)));
                }
                for x in m.values_mut() {
                    walk(x)
                }
            }
            Value::Array(a) => {
                for x in a {
                    walk(x)
                }
            }
            _ => {}
        }
    }
    walk(&mut v);
    v
}
pub async fn api_promote(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Query(q): Query<HashMap<String, String>>,
    h: HeaderMap,
) -> Response {
    let page = qv(&q, "page", "0");
    let key = format!("promote:{page}");
    if !rule_active(&filter_rule(&st.store, &id.user, "jm")) {
        if let Some(r) = packed_lookup(&key, &h) {
            return r;
        }
    }
    match jm_data(&st, &id, "/promote", vec![("page".into(), page)], true).await {
        Ok(v) => {
            let rule = filter_rule(&st.store, &id.user, "jm");
            if rule_active(&rule) {
                Json(mask_legacy_value(fillcovers(v), &rule)).into_response()
            } else {
                let out = fillcovers(v);
                prewarm_covers(st.clone(), &out);
                packed_raw_json(key, 30, &h, out)
            }
        }
        Err(e) => fail(1002, &e).into_response(),
    }
}
pub async fn api_latest(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Query(q): Query<HashMap<String, String>>,
    h: HeaderMap,
) -> Response {
    let page = qv(&q, "page", "0");
    let key = format!("latest:{page}");
    if let Some(r) = packed_lookup(&key, &h) {
        return r;
    }
    match jm_data(&st, &id, "/latest", vec![("page".into(), page)], true).await {
        Ok(v) => {
            let out = fillcovers(v);
            prewarm_covers(st.clone(), &out);
            packed_raw_json(key, 15, &h, out)
        }
        Err(e) => fail(1002, &e).into_response(),
    }
}
pub async fn v2_caps(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path(src): Path<String>,
) -> Json<Value> {
    if src == "bika" {
        bika_migrate_legacy(&st, &id.site_user);
        let (_, _, user_tok) = bika_cred_login(&st, &id.site_user);
        return env(
            json!({"source":"bika","caps":{"search":true,"categories":true,"leaderboard":true,"random":true,"comic_detail":true,"chapter":true,"also_viewed":true,"favorite":true,"favorite_folder":false,"like":true,"comment":true,"comment_like":false,"novel":false,"novel_export":false,"download":true,"checkin":true,"register":true,"daily":true},"logged_in":!user_tok.is_empty(),"public_account":!(std::env::var("BIKA_ACCOUNT").unwrap_or_default().is_empty()||std::env::var("BIKA_PASSWORD").unwrap_or_default().is_empty())}),
        );
    }
    env(
        json!({"source":"jm","caps":{"search":true,"categories":true,"leaderboard":true,"random":true,"comic_detail":true,"chapter":true,"also_viewed":true,"favorite":true,"favorite_folder":true,"like":true,"comment":true,"comment_like":true,"novel":true,"novel_export":true,"download":true,"checkin":true,"register":false,"daily":false},"logged_in":!cred_user(&st,&id.site_user).is_empty(),"register_url":"https://18comic.ink/signup","public_account":false}),
    )
}
pub async fn v2_categories(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path(src): Path<String>,
) -> Json<Value> {
    if src == "bika" {
        let tok = bika_token(&st, &id).await;
        match st
            .bika
            .request(reqwest::Method::GET, "/categories", vec![], None, &tok)
            .await
        {
            Ok(d) => {
                let out = arr(d.get("categories"))
                    .iter()
                    .filter_map(|c| {
                        if c.get("isWeb").and_then(|x| x.as_bool()).unwrap_or(false) {
                            return None;
                        }
                        let title = s(c.get("title"));
                        if title.is_empty() {
                            return None;
                        }
                        let th = c.get("thumb").cloned().unwrap_or(json!({}));
                        let raw = bika_img(&s(th.get("fileServer")), &s(th.get("path")), true);
                        let cover = if raw.is_empty() {
                            String::new()
                        } else {
                            format!(
                                "/api/image-proxy.jpg?url={}",
                                url::form_urlencoded::byte_serialize(raw.as_bytes())
                                    .collect::<String>()
                            )
                        };
                        Some(json!({"id":title,"title":title,"name":title,"cover":cover}))
                    })
                    .collect::<Vec<_>>();
                return env(json!(out));
            }
            Err(e) => return fail(1002, &e),
        }
    }
    match jm_data(&st, &id, "/categories", vec![], true).await {
        Ok(v) => env(v
            .get("categories")
            .cloned()
            .or(v.get("data").cloned())
            .unwrap_or(json!([]))),
        Err(e) => fail(1002, &e),
    }
}
pub async fn v2_search(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path(src): Path<String>,
    Query(q): Query<HashMap<String, String>>,
    h: HeaderMap,
) -> Response {
    let page = qv(&q, "page", "1");
    let kw = qv(&q, "q", "");
    st.stats.record_search(&src, &kw);
    let packed_key = format!("v2search:{src}:{kw}:{page}");
    if uncached_rule(&st, &id, &src) {
        if let Some(r) = packed_lookup(&packed_key, &h) {
            return r;
        }
    }
    if src == "bika" {
        let tok = bika_token(&st, &id).await;
        let body = json!({"sort":"dd","keyword":kw,"categories":[]});
        match st
            .bika
            .request(
                reqwest::Method::POST,
                "/comics/advanced-search",
                vec![("page".into(), page)],
                Some(body),
                &tok,
            )
            .await
        {
            Ok(d) => {
                let docs = d
                    .pointer("/comics/docs")
                    .and_then(|x| x.as_array())
                    .cloned()
                    .unwrap_or_default();
                let items = filter_summaries(
                    &st,
                    &id,
                    &src,
                    docs.iter().filter_map(bika_sum).collect::<Vec<_>>(),
                );
                let out = json!(items);
                if uncached_rule(&st, &id, &src) {
                    return packed_json(packed_key, 30, &h, out);
                }
                return env(out).into_response();
            }
            Err(e) => return fail(1002, &e).into_response(),
        }
    }
    match jm_data(
        &st,
        &id,
        "/search",
        vec![
            ("search_query".into(), kw.clone()),
            ("o".into(), "mr".into()),
            ("page".into(), page.clone()),
        ],
        true,
    )
    .await
    {
        Ok(v) => {
            let out = json!(filter_summaries(&st, &id, &src, v2list(&v, true)));
            prewarm_covers(st.clone(), &out);
            if uncached_rule(&st, &id, &src) {
                packed_json(packed_key, 30, &h, out)
            } else {
                env(out).into_response()
            }
        }
        Err(e) => fail(1002, &e).into_response(),
    }
}
pub async fn v2_leaderboard(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path(src): Path<String>,
    Query(q): Query<HashMap<String, String>>,
    h: HeaderMap,
) -> Response {
    let page = qv(&q, "page", "1");
    let cat = qv(&q, "category", "0");
    let sort = qv(&q, "sort", "mr");
    let tag = qv(&q, "tag", "");
    let period_key = qv(&q, "period", "H24");
    let packed_key = format!("v2leader:{src}:{cat}:{sort}:{tag}:{page}:{period_key}");
    if uncached_rule(&st, &id, &src) {
        if let Some(r) = packed_lookup(&packed_key, &h) {
            return r;
        }
    }
    if src == "bika" {
        let tok = bika_token(&st, &id).await;
        if !tag.is_empty() {
            let body = json!({"sort":"dd","keyword":tag,"categories":[]});
            return match st
                .bika
                .request(
                    reqwest::Method::POST,
                    "/comics/advanced-search",
                    vec![("page".into(), page)],
                    Some(body),
                    &tok,
                )
                .await
            {
                Ok(d) => {
                    let docs = d
                        .pointer("/comics/docs")
                        .and_then(|x| x.as_array())
                        .cloned()
                        .unwrap_or_default();
                    let out = json!(filter_summaries(
                        &st,
                        &id,
                        &src,
                        docs.iter().filter_map(bika_sum).collect::<Vec<_>>(),
                    ));
                    if uncached_rule(&st, &id, &src) {
                        packed_json(packed_key.clone(), 30, &h, out)
                    } else {
                        env(out).into_response()
                    }
                }
                Err(e) => fail(1002, &e).into_response(),
            };
        }
        let tt = match qv(&q, "period", "H24").as_str() {
            "D7" | "7d" | "week" => "D7",
            "D30" | "30d" | "month" => "D30",
            _ => "H24",
        };
        match st
            .bika
            .request(
                reqwest::Method::GET,
                "/comics/leaderboard",
                vec![("tt".into(), tt.into()), ("ct".into(), "VC".into())],
                None,
                &tok,
            )
            .await
        {
            Ok(d) => {
                let docs = d
                    .get("comics")
                    .and_then(|x| x.as_array())
                    .cloned()
                    .unwrap_or_default();
                let out = json!(filter_summaries(
                    &st,
                    &id,
                    &src,
                    docs.iter().filter_map(bika_sum).collect::<Vec<_>>(),
                ));
                if uncached_rule(&st, &id, &src) {
                    return packed_json(packed_key, 30, &h, out);
                }
                return env(out).into_response();
            }
            Err(e) => return fail(1002, &e).into_response(),
        }
    }
    let (path, qq) = if !tag.is_empty() {
        (
            "/search",
            vec![
                ("search_query".into(), tag.clone()),
                (
                    "o".into(),
                    if sort.is_empty() {
                        "tf".into()
                    } else {
                        sort.clone()
                    },
                ),
                ("page".into(), page.clone()),
            ],
        )
    } else {
        (
            "/categories/filter",
            vec![
                ("page".into(), page.clone()),
                ("o".into(), sort.clone()),
                ("c".into(), cat.clone()),
            ],
        )
    };
    match jm_data(&st, &id, path, qq, true).await {
        Ok(v) => {
            let out = json!(filter_summaries(&st, &id, &src, v2list(&v, false)));
            prewarm_covers(st.clone(), &out);
            if uncached_rule(&st, &id, &src) {
                packed_json(packed_key, 30, &h, out)
            } else {
                env(out).into_response()
            }
        }
        Err(e) => fail(1002, &e).into_response(),
    }
}
pub async fn v2_random(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path(src): Path<String>,
) -> Json<Value> {
    if src == "bika" {
        let tok = bika_token(&st, &id).await;
        if tok.is_empty() {
            return fail(1002, "登录已过期");
        }
        let mut cats = vec![];
        if let Ok(d) = st
            .bika
            .request(reqwest::Method::GET, "/categories", vec![], None, &tok)
            .await
        {
            cats = arr(d.get("categories"))
                .iter()
                .filter(|x| !x.get("isWeb").and_then(|v| v.as_bool()).unwrap_or(false))
                .map(|x| s(x.get("title")))
                .filter(|x| !x.is_empty())
                .collect::<Vec<_>>();
        }
        let bsorts = ["dd", "da", "ld", "vd"];
        let mut specs = (0..4)
            .map(|_| (true, String::new(), "dd".to_string(), 1usize))
            .collect::<Vec<_>>();
        {
            use rand::Rng;
            let mut rng = rand::rng();
            for _ in 0..3 {
                let cat = if cats.is_empty() {
                    String::new()
                } else {
                    cats[rng.random_range(0..cats.len())].clone()
                };
                specs.push((
                    false,
                    cat,
                    bsorts[rng.random_range(0..bsorts.len())].to_string(),
                    rng.random_range(1..=6usize),
                ));
            }
        }
        let results = futures::future::join_all(specs.into_iter().map(|(rnd, cat, sort, page)| {
            let st = st.clone();
            let tok = tok.clone();
            async move {
                if rnd {
                    st.bika
                        .request(reqwest::Method::GET, "/comics/random", vec![], None, &tok)
                        .await
                        .ok()
                        .map(|d| arr(d.get("comics")))
                        .unwrap_or_default()
                } else {
                    let mut q = vec![
                        ("page".to_string(), page.to_string()),
                        ("s".to_string(), sort),
                    ];
                    if !cat.is_empty() {
                        q.push(("c".to_string(), cat));
                    }
                    st.bika
                        .request(reqwest::Method::GET, "/comics", q, None, &tok)
                        .await
                        .ok()
                        .map(|d| arr(d.pointer("/comics/docs")))
                        .unwrap_or_default()
                }
            }
        }))
        .await;
        let mut out = vec![];
        let mut seen = std::collections::HashSet::new();
        for docs in results {
            for x in docs.iter().filter_map(bika_sum) {
                let cid = s(x.get("comic_id"));
                if seen.insert(cid) {
                    out.push(x)
                }
                if out.len() >= 10 {
                    break;
                }
            }
            if out.len() >= 10 {
                break;
            }
        }
        return env(json!(filter_summaries(&st, &id, &src, out)));
    }
    use rand::seq::SliceRandom;
    let sorts = ["mr", "tf", "mv", "mp"];
    let specs = {
        let mut rng = rand::rng();
        (0..5)
            .map(|_| {
                use rand::Rng;
                (
                    (rng.random_range(1..=50)).to_string(),
                    sorts[rng.random_range(0..sorts.len())],
                )
            })
            .collect::<Vec<_>>()
    };
    let results = futures::future::join_all(specs.into_iter().map(|(page, sort)| {
        let st = st.clone();
        let id = id.clone();
        async move {
            jm_data(
                &st,
                &id,
                "/categories/filter",
                vec![
                    ("page".into(), page),
                    ("o".into(), sort.into()),
                    ("c".into(), "0".into()),
                ],
                true,
            )
            .await
            .ok()
        }
    }))
    .await;
    let mut pool = vec![];
    let mut seen = std::collections::HashSet::new();
    for v in results.into_iter().flatten() {
        for x in v2list(&v, false) {
            let cid = s(x.get("comic_id"));
            if !cid.is_empty() && seen.insert(cid) {
                pool.push(x)
            }
        }
    }
    let mut rng = rand::rng();
    pool.shuffle(&mut rng);
    pool.truncate(10);
    env(json!(filter_summaries(&st, &id, &src, pool)))
}
async fn v2_comic_data(st: &AppState, id: &Identity, src: &str, cid: &str) -> Json<Value> {
    if src == "bika" {
        return bika_comic_detail(&st, &id, &cid).await;
    }
    match jm_data(
        &st,
        &id,
        "/album",
        vec![
            ("comicName".into(), "".into()),
            ("id".into(), cid.to_string()),
        ],
        true,
    )
    .await
    {
        Ok(v) => {
            let mut chapters = vec![];
            for (idx, ep) in arr(v.get("series")).iter().enumerate() {
                let eid = s(ep.get("id"));
                if eid.is_empty() {
                    continue;
                }
                let mut title = s(ep.get("name"));
                if title.is_empty() {
                    title = format!(
                        "第 {} 话",
                        s(ep.get("sort")).parse::<i64>().unwrap_or((idx + 1) as i64)
                    )
                }
                chapters.push(json!({"id":eid,"title":title,"order":idx}))
            }
            if chapters.is_empty() {
                chapters.push(json!({"id":cid,"title":"第 1 话","order":0}))
            }
            let author = crate::util::author(v.get("author"));
            let cover = cover_url(&cid);
            let fav = st
                .store
                .doc("jm_favorites.json")
                .get(&id.user)
                .and_then(|x| x.get(&cid))
                .is_some();
            {
                let detail = json!({"source":"jm","comic_id":cid,"title":s(v.get("name")),"author":author,"cover_url":cover,"description":s(v.get("description")),"tags":tags(v.get("tags")),"category":null,"is_favorite":fav,"chapters":chapters,"raw":v});
                env(mark_detail(&st, &id, &src, detail).await)
            }
        }
        Err(e) => fail(1002, &e),
    }
}
fn envelope_title(x: &Json<Value>) -> String {
    x.0.pointer("/data/title")
        .and_then(|v| v.as_str())
        .or_else(|| x.0.pointer("/data/name").and_then(|v| v.as_str()))
        .unwrap_or("")
        .to_string()
}

pub async fn v2_comic(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path((src, cid)): Path<(String, String)>,
    h: HeaderMap,
) -> Response {
    st.stats
        .record_work(&src, "comic", &cid, crate::stats::WorkEvent::Detail, "");
    if src == "jm" {
        let cacheable = uncached_rule(&st, &id, &src) && !local_fav(&st, &id.user, &cid);
        let key = format!("comic:{cid}");
        if cacheable {
            if let Some(r) = packed_lookup(&key, &h) {
                return r;
            }
        }
        let x = v2_comic_data(&st, &id, &src, &cid).await;
        st.stats
            .title_work(&src, "comic", &cid, &envelope_title(&x));
        if cacheable && x.0.get("st").and_then(|v| v.as_i64()) == Some(1001) {
            return packed_json(key, 900, &h, x.0.get("data").cloned().unwrap_or(json!({})));
        }
        return x.into_response();
    }
    let x = v2_comic_data(&st, &id, &src, &cid).await;
    st.stats
        .title_work(&src, "comic", &cid, &envelope_title(&x));
    x.into_response()
}
struct ChapterViewEntry {
    exp: i64,
    scramble: String,
    domain: String,
}
static CHAPTER_VIEW: once_cell::sync::Lazy<dashmap::DashMap<String, ChapterViewEntry>> =
    once_cell::sync::Lazy::new(|| dashmap::DashMap::new());
static CHAPTER_VIEW_FLIGHTS: once_cell::sync::Lazy<dashmap::DashMap<String, ()>> =
    once_cell::sync::Lazy::new(|| dashmap::DashMap::new());
fn parse_chapter_view(html: &str) -> (String, String) {
    static RE_SC: once_cell::sync::Lazy<regex::Regex> = once_cell::sync::Lazy::new(|| {
        regex::Regex::new(r"(?i)scramble[_\s-]?id\s*[:=]\s*(\d+)").unwrap()
    });
    static RE_DOM1: once_cell::sync::Lazy<regex::Regex> = once_cell::sync::Lazy::new(|| {
        regex::Regex::new(r#"(?i)data-original-domain\s*=\s*"([^"]+)""#).unwrap()
    });
    static RE_DOM2: once_cell::sync::Lazy<regex::Regex> = once_cell::sync::Lazy::new(|| {
        regex::Regex::new(r#"(?i)data_original_domain\s*[:=]\s*"([^"]+)""#).unwrap()
    });
    static RE_ORIG: once_cell::sync::Lazy<regex::Regex> = once_cell::sync::Lazy::new(|| {
        regex::Regex::new(r#"(?i)data-original\s*=\s*"(https?://[^"]+)""#).unwrap()
    });
    let sc = RE_SC
        .captures(html)
        .and_then(|c| c.get(1))
        .map(|x| x.as_str().to_string())
        .unwrap_or_else(|| "220980".into());
    let mut dom = RE_DOM1
        .captures(html)
        .or_else(|| RE_DOM2.captures(html))
        .and_then(|c| c.get(1))
        .map(|x| x.as_str().to_string())
        .unwrap_or_default();
    if dom.is_empty() {
        if let Some(u) = RE_ORIG
            .captures(html)
            .and_then(|c| c.get(1))
            .map(|x| x.as_str().to_string())
        {
            if let Ok(u) = url::Url::parse(&u) {
                dom = u.host_str().unwrap_or("").to_string()
            }
        }
    }
    (sc, dom)
}
fn chapter_view_cached(photo: &str) -> Option<(String, String)> {
    let x = CHAPTER_VIEW.get(photo)?;
    if x.exp <= now() {
        drop(x);
        CHAPTER_VIEW.remove(photo);
        return None;
    }
    Some((x.scramble.clone(), x.domain.clone()))
}
fn chapter_view_prefetch(st: &AppState, user: &str, photo: &str) {
    if chapter_view_cached(photo).is_some()
        || CHAPTER_VIEW_FLIGHTS.insert(photo.to_string(), ()).is_some()
    {
        return;
    }
    let st = st.clone();
    let user = user.to_string();
    let photo = photo.to_string();
    tokio::spawn(async move {
        let ck = st.store.read_cookies(&user);
        if let Ok(b) = st.jm.chapter_view_template(&photo, &ck).await {
            let html = String::from_utf8_lossy(&b);
            let (sc, dom) = parse_chapter_view(&html);
            if (!sc.is_empty() && sc != "0") || !dom.is_empty() {
                if CHAPTER_VIEW.len() > 512 {
                    CHAPTER_VIEW.clear()
                }
                CHAPTER_VIEW.insert(
                    photo.clone(),
                    ChapterViewEntry {
                        exp: now() + 7200,
                        scramble: sc,
                        domain: dom,
                    },
                );
            }
        }
        CHAPTER_VIEW_FLIGHTS.remove(&photo);
    });
}
fn chapter_names(v: &Value) -> Vec<String> {
    arr(v.get("images"))
        .iter()
        .map(|x| {
            let z = s(Some(x));
            if z.starts_with("http") {
                z.rsplit('/').next().unwrap_or(&z).to_string()
            } else {
                z.rsplit('/').next().unwrap_or(&z).to_string()
            }
        })
        .filter(|x| !x.is_empty())
        .collect()
}
async fn v2_chapter_data(st: &AppState, id: &Identity, src: &str, cid: &str) -> Json<Value> {
    if src == "bika" {
        return bika_chapter_detail(&st, &id, &cid).await;
    }
    match jm_data(
        &st,
        &id,
        "/chapter",
        vec![
            ("comicName".into(), "".into()),
            ("skip".into(), "".into()),
            ("id".into(), cid.to_string()),
        ],
        true,
    )
    .await
    {
        Ok(v) => {
            let names = chapter_names(&v);
            if names.is_empty() {
                return fail(1002, "本章图片暂时取不到（上游可能临时故障），请稍后重试");
            }
            let mut aid = s(v.get("series_id"));
            if aid.is_empty() || aid == "0" {
                aid = s(v.get("id"));
                if aid.is_empty() {
                    aid = cid.to_string()
                }
            }
            let idx = i(v.get("sort"));
            let mut sc = s(v.get("scramble_id"));
            let mut dom = s(v.get("data_original_domain"));
            if sc.is_empty() || sc == "0" || dom.is_empty() {
                if let Some((csc, cdom)) = chapter_view_cached(&cid) {
                    if sc.is_empty() || sc == "0" {
                        sc = csc
                    }
                    if dom.is_empty() {
                        dom = cdom
                    }
                } else {
                    chapter_view_prefetch(&st, &id.user, &cid)
                }
            }
            if sc.is_empty() || sc == "0" {
                sc = "220980".into()
            }
            let domv = if dom.is_empty() {
                v.get("data_original_domain")
                    .cloned()
                    .unwrap_or(Value::Null)
            } else {
                json!(dom)
            };
            let raw = json!({"photo_id":cid,"album_id":aid,"scramble_id":sc.parse::<i64>().unwrap_or(220980).to_string(),"data_original_domain":domv,"images":names,"title":s(v.get("name")),"index":if idx==2&&s(v.get("series_id"))=="0"{1}else{idx}});
            let images = names
                .iter()
                .map(|n| json!({"name":n,"url":null}))
                .collect::<Vec<_>>();
            env(
                json!({"source":"jm","chapter_id":cid,"title":s(v.get("name")),"images":images,"raw":raw}),
            )
        }
        Err(e) => fail(1002, &e),
    }
}

fn chapter_work_id(src: &str, cid: &str) -> String {
    if src == "bika" {
        cid.split(':').next().unwrap_or(cid).to_string()
    } else {
        cid.to_string()
    }
}

pub async fn v2_chapter(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path((src, cid)): Path<(String, String)>,
    h: HeaderMap,
) -> Response {
    let work_id = chapter_work_id(&src, &cid);
    st.stats
        .record_work(&src, "comic", &work_id, crate::stats::WorkEvent::Read, "");
    if src == "jm" {
        let key = format!("chapter:{cid}");
        if let Some(r) = packed_lookup(&key, &h) {
            return r;
        }
        let x = v2_chapter_data(&st, &id, &src, &cid).await;
        st.stats
            .title_work(&src, "comic", &work_id, &envelope_title(&x));
        if x.0.get("st").and_then(|v| v.as_i64()) == Some(1001)
            && chapter_view_cached(&cid).is_some()
        {
            return packed_json(key, 1800, &h, x.0.get("data").cloned().unwrap_or(json!({})));
        }
        return x.into_response();
    }
    if src == "bika" {
        let key = format!("bika:chapter:{cid}");
        if let Some(r) = packed_lookup(&key, &h) {
            return r;
        }
        let x = v2_chapter_data(&st, &id, &src, &cid).await;
        st.stats
            .title_work(&src, "comic", &work_id, &envelope_title(&x));
        if x.0.get("st").and_then(|v| v.as_i64()) == Some(1001) {
            return packed_json(key, 1800, &h, x.0.get("data").cloned().unwrap_or(json!({})));
        }
        return x.into_response();
    }
    let x = v2_chapter_data(&st, &id, &src, &cid).await;
    st.stats
        .title_work(&src, "comic", &work_id, &envelope_title(&x));
    x.into_response()
}
pub fn bika_img_kind(file_server: &str, pathv: &str, kind: &str) -> String {
    let mut u = file_server.trim().to_string();
    let mut p = pathv.trim().to_string();
    if u.is_empty() || p.is_empty() {
        return String::new();
    }
    if u == "https://storage1.picacomic.com" {
        u = if kind == "cover" {
            "https://img.picacomic.com".into()
        } else {
            "https://s3.picacomic.com".into()
        }
    } else if u == "https://storage-b.picacomic.com" {
        u = if kind == "creator" {
            "https://storage-b.picacomic.com".into()
        } else if kind == "cover" {
            "https://img.picacomic.com".into()
        } else {
            "https://storage-b.diwodiwo.xyz".into()
        }
    }
    if p.contains("picacomic-paint.jpg") || p.contains("picacomic-gift.jpg") {
        u = "https://s3.picacomic.com/static".into()
    } else if p.contains("tobeimg/") {
        p = p.replacen("tobeimg/", "", 1)
    } else if p.contains("tobs/") {
        p = format!("static/{}", p.replacen("tobs/", "", 1))
    } else if !p.contains('/') && !u.contains("static") {
        p = format!("static/{p}")
    }
    format!("{u}/{p}")
}
pub fn bika_img(file_server: &str, pathv: &str, cover: bool) -> String {
    bika_img_kind(file_server, pathv, if cover { "cover" } else { "else" })
}
fn bika_sum_mode(x: &Value, favorite: bool) -> Option<Value> {
    let m = x.as_object()?;
    let id = s(m.get("_id").or(m.get("id")));
    if id.is_empty() {
        return None;
    }
    let th = m.get("thumb").cloned().unwrap_or(json!({}));
    let cover = bika_img_kind(
        &s(th.get("fileServer")),
        &s(th.get("path")),
        if favorite { "favourite" } else { "cover" },
    );
    let cats = arr(m.get("categories"))
        .iter()
        .map(|x| s(Some(x)))
        .filter(|x| !x.is_empty())
        .collect::<Vec<_>>();
    Some(
        json!({"source":"bika","comic_id":id,"title":s(m.get("title")),"author":author(m.get("author")),"cover_url":cover,"tags":tags(m.get("tags")),"category":cats.first().cloned(),"views":m.get("totalViews").cloned(),"likes":m.get("likesCount").cloned().or(m.get("totalLikes").cloned()),"raw":x}),
    )
}
fn bika_sum(x: &Value) -> Option<Value> {
    bika_sum_mode(x, false)
}
fn bika_sum_fav(x: &Value) -> Option<Value> {
    bika_sum_mode(x, true)
}

static BIKA_PUBLIC_TOKEN: once_cell::sync::Lazy<dashmap::DashMap<String, String>> =
    once_cell::sync::Lazy::new(|| dashmap::DashMap::new());
pub(crate) fn bika_cred_login(st: &AppState, site: &str) -> (String, String, String) {
    let doc = st.store.doc("bika_credentials.json");
    let base = format!("/users/{site}");
    let mut email = s(doc.pointer(&format!("{base}/active")));
    if email.is_empty() {
        let mut keys: Vec<String> = doc
            .pointer(&format!("{base}/accounts"))
            .and_then(|x| x.as_object())
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default();
        keys.sort();
        email = keys.first().cloned().unwrap_or_default();
    }
    if email.is_empty() {
        return (String::new(), String::new(), String::new());
    }
    let rec = doc.pointer(&format!("{base}/accounts/{email}"));
    (
        email,
        s(rec.and_then(|x| x.get("password_plain"))),
        s(rec.and_then(|x| x.get("token"))),
    )
}
fn bika_cred_set(st: &AppState, site: &str, email: &str, password: &str, token: &str) {
    st.store.update(
        "bika_credentials.json",
        json!({"v":1,"users":{}}),
        true,
        |d| {
            if !d.is_object() {
                *d = json!({"v":1,"users":{}});
            }
            let root = d.as_object_mut().unwrap();
            root.insert("v".into(), json!(1));
            if !root.contains_key("users") {
                root.insert("users".into(), json!({}));
            }
            let users = root.get_mut("users").unwrap().as_object_mut().unwrap();
            if !users.contains_key(site) {
                users.insert(site.into(), json!({"accounts":{}}));
            }
            let b = users.get_mut(site).unwrap().as_object_mut().unwrap();
            if !b.contains_key("accounts") {
                b.insert("accounts".into(), json!({}));
            }
            let acc = b.get_mut("accounts").unwrap().as_object_mut().unwrap();
            acc.insert(
                email.into(),
                json!({"password_plain":password,"password_keyring":false,"token":token,"token_at":now()}),
            );
            b.insert("active".into(), json!(email));
        },
    );
}
fn bika_cred_set_token(st: &AppState, site: &str, email: &str, token: &str) {
    let (_, pw, _) = bika_cred_login(st, site);
    bika_cred_set(st, site, email, &pw, token);
}
fn bika_cred_clear(st: &AppState, site: &str) {
    st.store.update(
        "bika_credentials.json",
        json!({"v":1,"users":{}}),
        true,
        |d| {
            if let Some(users) = d.get_mut("users").and_then(|x| x.as_object_mut()) {
                users.remove(site);
            }
        },
    );
}
pub(crate) fn bika_migrate_legacy(st: &AppState, site: &str) {
    let (email, _, _) = bika_cred_login(st, site);
    if !email.is_empty() || site.is_empty() {
        return;
    }
    let old = st
        .store
        .doc(&format!("bika/{}.json", crate::state::safe_user(site)));
    let email = s(old.get("email"));
    let pw = s(old.get("password_plain"));
    let token = s(old.get("token"));
    if !email.is_empty() && (!token.is_empty() || !pw.is_empty()) {
        bika_cred_set(st, site, &email, &pw, &token);
    }
}

fn bika_token_expiring(token: &str) -> bool {
    let Some(payload) = token.split('.').nth(1) else {
        return false;
    };
    let Ok(raw) = general_purpose::URL_SAFE_NO_PAD.decode(payload) else {
        return false;
    };
    let Ok(v) = serde_json::from_slice::<Value>(&raw) else {
        return false;
    };
    v.get("exp")
        .and_then(|x| x.as_i64())
        .map(|exp| exp <= now() + 300)
        .unwrap_or(false)
}

async fn bika_user_token(st: &AppState, id: &Identity) -> String {
    if id.site_user.is_empty() {
        return String::new();
    }
    bika_migrate_legacy(st, &id.site_user);
    let (email, pw, token) = bika_cred_login(st, &id.site_user);
    if !token.is_empty() && !bika_token_expiring(&token) {
        return crate::bika::pack_token(&token, &email, &pw);
    }
    if !email.is_empty() && !pw.is_empty() {
        if let Ok(t) = st.bika.sign_in(&email, &pw).await {
            bika_cred_set_token(st, &id.site_user, &email, &t);
            return crate::bika::pack_token(&t, &email, &pw);
        }
    }
    String::new()
}
fn bika_public_saved_token(st: &AppState, email: &str) -> String {
    let v = st.store.doc("bika_public_token.json");
    let saved_email = s(v.get("email"));
    let token = s(v.get("token"));
    if saved_email == email && !token.is_empty() && !bika_token_expiring(&token) {
        token
    } else {
        String::new()
    }
}

fn bika_public_save_token(st: &AppState, email: &str, token: &str) {
    st.store
        .update("bika_public_token.json", json!({"v":1}), true, |v| {
            *v = json!({
                "v": 1,
                "email": email,
                "token": token,
                "updated_at": now(),
            });
        });
}

pub(crate) async fn bika_token(st: &AppState, id: &Identity) -> String {
    let user_token = bika_user_token(st, id).await;
    if !user_token.is_empty() {
        return user_token;
    }
    let email = std::env::var("BIKA_ACCOUNT")
        .unwrap_or_default()
        .trim()
        .to_string();
    let pw = std::env::var("BIKA_PASSWORD").unwrap_or_default();
    if email.is_empty() || pw.is_empty() {
        return String::new();
    }
    if let Some(t) = BIKA_PUBLIC_TOKEN.get("token").map(|x| x.clone()) {
        if !bika_token_expiring(&t) {
            return crate::bika::pack_token(&t, &email, &pw);
        }
    }
    let saved = bika_public_saved_token(st, &email);
    if !saved.is_empty() {
        BIKA_PUBLIC_TOKEN.insert("token".into(), saved.clone());
        return crate::bika::pack_token(&saved, &email, &pw);
    }
    if let Ok(t) = st.bika.sign_in(&email, &pw).await {
        BIKA_PUBLIC_TOKEN.insert("token".into(), t.clone());
        bika_public_save_token(st, &email, &t);
        return crate::bika::pack_token(&t, &email, &pw);
    }
    String::new()
}

pub(crate) async fn bika_eps_page_cached(
    st: &AppState,
    tok: &str,
    cid: &str,
    page: i64,
) -> Result<Arc<Value>, String> {
    static EPS_CACHE: once_cell::sync::Lazy<moka::sync::Cache<String, Arc<Value>>> =
        once_cell::sync::Lazy::new(|| {
            moka::sync::Cache::builder()
                .max_capacity(2000)
                .time_to_live(std::time::Duration::from_secs(21600))
                .build()
        });
    let key = format!("eps:{cid}:{page}");
    if let Some(v) = EPS_CACHE.get(&key) {
        return Ok(v);
    }
    static EPS_FLIGHTS: once_cell::sync::Lazy<
        dashmap::DashMap<String, Arc<tokio::sync::Mutex<()>>>,
    > = once_cell::sync::Lazy::new(dashmap::DashMap::new);
    let flight = EPS_FLIGHTS
        .entry(key.clone())
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
        .clone();
    let _guard = flight.lock().await;
    if let Some(v) = EPS_CACHE.get(&key) {
        EPS_FLIGHTS.remove(&key);
        return Ok(v);
    }
    let v = st
        .bika
        .request(
            reqwest::Method::GET,
            &format!("/comics/{cid}/eps"),
            vec![("page".into(), page.to_string())],
            None,
            tok,
        )
        .await;
    EPS_FLIGHTS.remove(&key);
    let v = Arc::new(v?);
    EPS_CACHE.insert(key.clone(), v.clone());
    EPS_FLIGHTS.remove(&key);
    Ok(v)
}
pub(crate) async fn bika_pages_cached(
    st: &AppState,
    tok: &str,
    cid: &str,
    order: i64,
    page: i64,
) -> Result<Arc<Value>, String> {
    static PAGES_CACHE: once_cell::sync::Lazy<moka::sync::Cache<String, Arc<Value>>> =
        once_cell::sync::Lazy::new(|| {
            moka::sync::Cache::builder()
                .max_capacity(1200)
                .time_to_live(std::time::Duration::from_secs(21600))
                .build()
        });
    let key = format!("pages:{cid}:{order}:{page}");
    if let Some(v) = PAGES_CACHE.get(&key) {
        return Ok(v);
    }
    static PAGE_FLIGHTS: once_cell::sync::Lazy<
        dashmap::DashMap<String, Arc<tokio::sync::Mutex<()>>>,
    > = once_cell::sync::Lazy::new(dashmap::DashMap::new);
    let flight = PAGE_FLIGHTS
        .entry(key.clone())
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
        .clone();
    let _guard = flight.lock().await;
    if let Some(v) = PAGES_CACHE.get(&key) {
        PAGE_FLIGHTS.remove(&key);
        return Ok(v);
    }
    let v = st
        .bika
        .request(
            reqwest::Method::GET,
            &format!("/comics/{cid}/order/{order}/pages"),
            vec![("page".into(), page.to_string())],
            None,
            tok,
        )
        .await;
    PAGE_FLIGHTS.remove(&key);
    let v = Arc::new(v?);
    PAGES_CACHE.insert(key.clone(), v.clone());
    PAGE_FLIGHTS.remove(&key);
    Ok(v)
}

fn bika_strip_favorite(v: &mut Value) {
    if let Some(c) = v.get_mut("comic").and_then(|x| x.as_object_mut()) {
        c.insert("isFavourite".into(), json!(false));
    } else if let Some(c) = v.as_object_mut() {
        c.insert("isFavourite".into(), json!(false));
    }
}
async fn bika_comic_info_public_cached(
    st: &AppState,
    tok: &str,
    cid: &str,
) -> Result<Arc<Value>, String> {
    static COMIC_CACHE: once_cell::sync::Lazy<moka::sync::Cache<String, Arc<Value>>> =
        once_cell::sync::Lazy::new(|| {
            moka::sync::Cache::builder()
                .max_capacity(5000)
                .time_to_live(std::time::Duration::from_secs(600))
                .build()
        });
    let key = format!("comic:{cid}");
    if let Some(v) = COMIC_CACHE.get(&key) {
        return Ok(v);
    }
    static COMIC_FLIGHTS: once_cell::sync::Lazy<
        dashmap::DashMap<String, Arc<tokio::sync::Mutex<()>>>,
    > = once_cell::sync::Lazy::new(dashmap::DashMap::new);
    let flight = COMIC_FLIGHTS
        .entry(key.clone())
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
        .clone();
    let _guard = flight.lock().await;
    if let Some(v) = COMIC_CACHE.get(&key) {
        COMIC_FLIGHTS.remove(&key);
        return Ok(v);
    }
    let res = st
        .bika
        .request(
            reqwest::Method::GET,
            &format!("/comics/{cid}"),
            vec![],
            None,
            tok,
        )
        .await;
    COMIC_FLIGHTS.remove(&key);
    let mut v = res?;
    bika_strip_favorite(&mut v);
    let v = Arc::new(v);
    COMIC_CACHE.insert(key, v.clone());
    Ok(v)
}

async fn bika_comic_detail(st: &AppState, id: &Identity, cid: &str) -> Json<Value> {
    let tok = bika_token(st, id).await;
    let user_logged = !bika_cred_login(st, &id.site_user).0.is_empty();
    let comic_result = if user_logged {
        st.bika
            .request(
                reqwest::Method::GET,
                &format!("/comics/{cid}"),
                vec![],
                None,
                &tok,
            )
            .await
    } else {
        bika_comic_info_public_cached(st, &tok, cid)
            .await
            .map(|x| (*x).clone())
    };
    match comic_result {
        Ok(d) => {
            let c = d.get("comic").cloned().unwrap_or(d.clone());
            let epsn = i(c.get("epsCount"));
            let pages = (epsn / 40 + 1).max(1);
            let mut eps = vec![];
            for p in 1..=pages {
                if let Ok(ed) = bika_eps_page_cached(st, &tok, cid, p).await {
                    eps.extend(arr(ed.pointer("/eps/docs")))
                }
            }
            eps.sort_by_key(|x| i(x.get("order")));
            let chapters=eps.iter().filter_map(|e|{let ord=i(e.get("order"));if ord<=0{None}else{Some(json!({"id":format!("{cid}:{ord}"),"title":s(e.get("title")),"order":ord}))}}).collect::<Vec<_>>();
            let th = c.get("thumb").cloned().unwrap_or(json!({}));
            let cover = bika_img(&s(th.get("fileServer")), &s(th.get("path")), true);
            let cats = arr(c.get("categories"))
                .iter()
                .map(|x| s(Some(x)))
                .filter(|x| !x.is_empty())
                .collect::<Vec<_>>();
            let desc = sanitize_comment_text(&s(c.get("description")))
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            let detail = json!({"source":"bika","comic_id":cid,"title":s(c.get("title")),"author":author(c.get("author")),"cover_url":cover,"description":desc,"tags":tags(c.get("tags")),"category":cats.first().cloned(),"is_favorite":user_logged&&c.get("isFavourite").and_then(|x|x.as_bool()).unwrap_or(false),"chapters":chapters,"raw":c});
            env(mark_detail(st, id, "bika", detail).await)
        }
        Err(e) => fail(1002, &e),
    }
}
async fn bika_chapter_detail(st: &AppState, id: &Identity, key: &str) -> Json<Value> {
    let Some((cid, ords)) = key.rsplit_once(':') else {
        return fail(1002, "无效的章节标识");
    };
    let Ok(order) = ords.parse::<i64>() else {
        return fail(1002, "无效的章节标识");
    };
    let tok = bika_token(st, id).await;
    let mut docs = vec![];
    let mut title = String::new();
    for page in 1..=50 {
        match bika_pages_cached(st, &tok, cid, order, page).await {
            Ok(d) => {
                if title.is_empty() {
                    title = s(d.pointer("/ep/title"))
                }
                docs.extend(arr(d.pointer("/pages/docs")));
                let total = i(d.pointer("/pages/pages"));
                if page >= total || total <= 1 {
                    break;
                }
            }
            Err(e) => {
                if page == 1 {
                    return fail(1002, &e);
                } else {
                    break;
                }
            }
        }
    }
    let images = docs
        .iter()
        .map(|x| {
            let media = x.get("media").cloned().unwrap_or(json!({}));
            let raw = bika_img(&s(media.get("fileServer")), &s(media.get("path")), false);
            let mut name = s(media.get("originalName"));
            if name.is_empty() {
                name = s(media.get("path")).rsplit('/').next().unwrap_or("").into()
            }
            let url = if raw.is_empty() {
                Value::Null
            } else {
                json!(format!(
                    "/api/image-proxy.jpg?url={}",
                    url::form_urlencoded::byte_serialize(raw.as_bytes()).collect::<String>()
                ))
            };
            json!({"name":name,"url":url})
        })
        .collect::<Vec<_>>();
    env(
        json!({"source":"bika","chapter_id":key,"title":title,"images":images,"raw":{"scramble_id":"0","album_id":cid,"photo_id":order.to_string(),"index":order}}),
    )
}

pub async fn fetch_jm_image(st: &AppState, url: &str) -> Result<Arc<(Bytes, String)>, String> {
    let mut urls = vec![url.to_string()];
    if let Ok(mut u) = url::Url::parse(url) {
        if let Some(host) = u.host_str() {
            if host.starts_with("cdn-msp") {
                for d in IMAGE_DOMAINS {
                    if *d != host {
                        let mut x = u.clone();
                        if x.set_host(Some(d)).is_ok() {
                            urls.push(x.to_string())
                        }
                    }
                }
            }
        }
    }
    let mut last = "image fetch failed".to_string();
    for u in urls {
        match st.img.fetch_fast(&u, 3).await {
            Ok(v) => return Ok(v),
            Err(e) => last = e,
        }
    }
    Err(last)
}
fn img_error_resp(status: StatusCode, msg: &str) -> Response {
    let mut r = (status, Json(errst(1002, msg))).into_response();
    r.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}
pub fn is_allowed_jm_image_domain(d: &str) -> bool {
    if IMAGE_DOMAINS.contains(&d) {
        return true;
    }
    let dl = d.to_ascii_lowercase();
    if dl.len() < 8 || dl.len() > 128 || dl.contains("..") {
        return false;
    }
    if !dl
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
    {
        return false;
    }
    dl.starts_with("cdn-msp")
        && (dl.contains(".jmapiproxy") || dl.contains(".jmapinode") || dl.contains(".18comic"))
}
fn is_allowed_image_content_type(ct: &str) -> bool {
    let c = ct.trim().to_ascii_lowercase();
    c.starts_with("image/") || c == "application/octet-stream" || c == "binary/octet-stream"
}
pub async fn image_proxy(
    State(st): State<AppState>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let url = qv(&q, "url", "");
    if let Err(e) = crate::img::validate_public_url(&url).await {
        return img_error_resp(StatusCode::BAD_REQUEST, &e);
    }
    let w = qi(&q, "w", 0).clamp(0, 1600) as u32;
    let raw = match fetch_jm_image(&st, &url).await {
        Ok(x) => x,
        Err(e) => return img_error_resp(StatusCode::BAD_GATEWAY, &e),
    };
    if !is_allowed_image_content_type(&raw.1) {
        return img_error_resp(StatusCode::UNSUPPORTED_MEDIA_TYPE, "upstream response is not an image");
    }
    if w >= 32 {
        let small_enough = crate::img::dimensions(&raw.0)
            .map(|(sw, _)| sw <= w + 16)
            .unwrap_or(false);
        if !small_enough {
            let key = format!("thumb:{w}:{url}");
            let src = raw.0.clone();
            if let Ok(v) = st
                .img
                .transform(key, &src, move |b| crate::img::thumb(b, w))
                .await
            {
                return bytes_resp(
                    v.0.clone(),
                    &v.1,
                    "public, max-age=604800, stale-while-revalidate=86400, stale-if-error=86400",
                );
            }
        }
    }
    bytes_resp(
        raw.0.clone(),
        &raw.1,
        "public, max-age=604800, stale-while-revalidate=86400, stale-if-error=86400",
    )
}
pub async fn chapter_image(
    State(st): State<AppState>,
    Path((photo, name)): Path<(String, String)>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let mut domains = vec![];
    let d = qv(&q, "domain", "");
    if is_allowed_jm_image_domain(&d) {
        domains.push(d)
    }
    for x in IMAGE_DOMAINS {
        if !domains.iter().any(|y| y == x) {
            domains.push((*x).to_string())
        }
    }
    let mut last = String::new();
    let mut raw = None;
    for d in domains {
        let url = format!("https://{d}/media/photos/{photo}/{name}");
        match st.img.fetch_fast(&url, 3).await {
            Ok(v) => {
                raw = Some(v);
                break;
            }
            Err(e) => last = e,
        }
    }
    let Some(raw) = raw else {
        return img_error_resp(
            StatusCode::BAD_GATEWAY,
            &if last.is_empty() {
                String::from("Image not found")
            } else {
                last
            },
        );
    };
    let eps = photo.parse::<i64>().unwrap_or(0);
    let sid = qi(&q, "scramble", 0);
    let lname = name.to_lowercase();
    let pic = name.split('.').next().unwrap_or(&name);
    let num = crate::img::segnum(eps, sid, pic);
    if sid > 0 && !lname.ends_with(".gif") && num > 1 {
        let key = format!("dsc:{sid}:{photo}:{name}");
        let src = raw.0.clone();
        if let Ok(v) = st
            .img
            .transform(key, &src, move |b| {
                crate::img::descramble(b, num, false, 90)
            })
            .await
        {
            return bytes_resp(v.0.clone(), &v.1, "public, max-age=31536000, immutable, stale-while-revalidate=86400, stale-if-error=86400");
        }
    }
    bytes_resp(
        raw.0.clone(),
        &raw.1,
        "public, max-age=31536000, immutable, stale-while-revalidate=86400, stale-if-error=86400",
    )
}

fn aura_doc_mut<'a>(d: &'a mut Value, user: &str) -> &'a mut serde_json::Map<String, Value> {
    if !d.is_object() {
        *d = json!({"v":1,"users":{}})
    }
    let root = d.as_object_mut().unwrap();
    if !root.contains_key("users") {
        root.insert("users".into(), json!({}));
    }
    let users = root.get_mut("users").unwrap().as_object_mut().unwrap();
    if !users.contains_key(user) {
        users.insert(user.into(), json!({"history":{}}));
    }
    users.get_mut(user).unwrap().as_object_mut().unwrap()
}
fn aura_file(user: &str) -> String {
    format!("aura/{}.json", crate::state::safe_user(user))
}
fn aura_prepare(st: &AppState, user: &str) -> String {
    let file = aura_file(user);
    if !st.store.path(&file).exists() {
        if let Some(v) = st
            .store
            .doc("aura_library.json")
            .pointer(&format!("/users/{user}"))
            .cloned()
            .filter(|x| x.is_object())
        {
            st.store.update(&file, json!({}), true, |d| *d = v);
        }
    }
    file
}
fn aura_user_doc(st: &AppState, user: &str) -> Value {
    let file = aura_prepare(st, user);
    st.store.doc(&file)
}
pub async fn aura_history_get(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Query(q): Query<HashMap<String, String>>,
) -> Json<Value> {
    if id.site_user.is_empty() {
        return fail(1014, "Not authenticated");
    }
    let limit = qi(&q, "limit", 50).clamp(1, 500) as usize;
    let d = aura_user_doc(&st, &id.site_user);
    let h = d
        .get("history")
        .and_then(|x| x.as_object())
        .cloned()
        .unwrap_or_default();
    let mut xs = h.into_iter().map(|(aid, r)| (aid, r)).collect::<Vec<_>>();
    xs.sort_by_key(|(_, r)| -i(r.get("timestamp")));
    xs.truncate(limit);
    let out=xs.into_iter().map(|(aid,r)|json!({"album_id":aid,"album_title":s(r.get("album_title")),"photo_id":s(r.get("photo_id")),"title":s(r.get("title")),"page_index":i(r.get("page_index")).max(0),"timestamp":i(r.get("timestamp")),"type":if s(r.get("type")).is_empty(){"comic".into()}else{s(r.get("type"))},"scroll_pct":f(r.get("scroll_pct")).clamp(0.0,1.0),"source":if s(r.get("source")).is_empty(){"jm".into()}else{s(r.get("source"))},"lang":s(r.get("lang"))})).collect::<Vec<_>>();
    env(json!(out))
}
pub async fn aura_history_post(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Json(body): Json<Value>,
) -> Json<Value> {
    if id.site_user.is_empty() {
        return fail(1014, "Not authenticated");
    }
    let aid = s(body.get("album_id"));
    if aid.is_empty() {
        return fail(1002, "Missing album_id");
    }
    let afile = aura_prepare(&st, &id.site_user);
    st.store.update(&afile, json!({}), false, |d| {
        let b = d.as_object_mut().unwrap();
        if !b.contains_key("history") {
            b.insert("history".into(), json!({}));
        }
        let h = b.get_mut("history").unwrap().as_object_mut().unwrap();
        let mut rec = h.get(&aid).cloned().unwrap_or(json!({}));
        let m = rec.as_object_mut().unwrap();
        for (srckey, dst) in [
            ("album_title", "album_title"),
            ("photo_id", "photo_id"),
            ("title", "title"),
            ("type", "type"),
            ("source", "source"),
            ("lang", "lang"),
        ] {
            if let Some(x) = body
                .get(srckey)
                .and_then(|x| x.as_str())
                .filter(|x| !x.trim().is_empty())
            {
                m.insert(dst.into(), json!(x.trim()));
            }
        }
        if let Some(x) = body.get("page_index") {
            m.insert("page_index".into(), json!(i(Some(x)).max(0)));
        }
        if let Some(x) = body.get("scroll_pct") {
            m.insert("scroll_pct".into(), json!(f(Some(x)).clamp(0.0, 1.0)));
        }
        let mut ts = i(body.get("timestamp"));
        if ts <= 0 {
            ts = now() * 1000
        }
        m.insert("timestamp".into(), json!(ts));
        h.insert(aid.clone(), rec);
    });
    env(json!({"status":"success"}))
}
pub async fn reader_settings_get(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
) -> Json<Value> {
    if id.site_user.is_empty() {
        return fail(1014, "Not authenticated");
    }
    let v = aura_user_doc(&st, &id.site_user)
        .get("reader_settings")
        .cloned()
        .unwrap_or(Value::Null);
    env(if v.is_null() { Value::Null } else { v })
}
pub async fn reader_settings_put(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Json(body): Json<Value>,
) -> Json<Value> {
    if id.site_user.is_empty() {
        return fail(1014, "Not authenticated");
    }
    let afile = aura_prepare(&st, &id.site_user);
    st.store.update(&afile, json!({}), false, |d| {
        let b = d.as_object_mut().unwrap();
        let old = b.get("reader_settings").cloned().unwrap_or(json!({}));
        let mut m = old.as_object().cloned().unwrap_or_default();
        let mut changed = false;
        for (k, lo, hi) in [
            ("width", 20, 100),
            ("gap", 0, 50),
            ("initial", 1, 12),
            ("batch", 1, 6),
            ("keep_pages", 1, 4),
        ] {
            if let Some(x) = body.get(k) {
                m.insert(k.into(), json!(i(Some(x)).clamp(lo, hi)));
                changed = true;
            }
        }
        if changed {
            let ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as i64;
            m.insert("updated_at".into(), json!(ms));
            b.insert("reader_settings".into(), Value::Object(m));
        }
    });
    let v = aura_user_doc(&st, &id.site_user)
        .get("reader_settings")
        .cloned()
        .unwrap_or(Value::Null);
    env(v)
}

fn novel_list_out(v: &Value) -> Vec<Value> {
    list_content(v).iter().filter_map(novel_summary).collect()
}
pub async fn v2_novels(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path(src): Path<String>,
    Query(q): Query<HashMap<String, String>>,
    h: HeaderMap,
) -> Response {
    if src != "jm" {
        return fail(1002, "Not supported source").into_response();
    }
    let page = qv(&q, "page", "1");
    let order = qv(&q, "o", "mr");
    let packed_key = format!("novels:{page}:{order}");
    if let Some(r) = packed_lookup(&packed_key, &h) {
        return r;
    }
    match jm_data(
        &st,
        &id,
        "/novels",
        vec![("page".into(), page.clone()), ("o".into(), order.clone())],
        true,
    )
    .await
    {
        Ok(v) => packed_json(
            packed_key,
            30,
            &h,
            json!({"list":novel_list_out(&v),"total":i(v.get("total"))}),
        ),
        Err(e) => fail(1002, &e).into_response(),
    }
}
pub async fn v2_novel_search(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path(src): Path<String>,
    Query(q): Query<HashMap<String, String>>,
    h: HeaderMap,
) -> Response {
    if src != "jm" {
        return fail(1002, "Not supported source").into_response();
    }
    let kw = qv(&q, "q", "");
    let page = qv(&q, "page", "1");
    st.stats.record_search("jm:novel", &kw);
    let order = qv(&q, "o", "mr");
    let packed_key = format!("novelsearch:{kw}:{page}:{order}");
    if let Some(r) = packed_lookup(&packed_key, &h) {
        return r;
    }
    match jm_data(
        &st,
        &id,
        "/search_novels",
        vec![
            ("search_query".into(), kw.clone()),
            ("page".into(), page.clone()),
            ("o".into(), order.clone()),
        ],
        true,
    )
    .await
    {
        Ok(v) => packed_json(
            packed_key,
            30,
            &h,
            json!({"list":novel_list_out(&v),"total":i(v.get("total")),"redirect_aid":s(v.get("redirect_aid"))}),
        ),
        Err(e) => fail(1002, &e).into_response(),
    }
}
pub async fn v2_novel(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path((src, nid)): Path<(String, String)>,
) -> Json<Value> {
    if src != "jm" {
        return fail(1002, "Not supported source");
    }
    st.stats
        .record_work(&src, "novel", &nid, crate::stats::WorkEvent::Detail, "");
    match jm_data(&st, &id, "/novel", vec![("nid".into(), nid.clone())], true).await {
        Ok(v) => {
            let mut chapters = vec![];
            for (idx, ep) in arr(v.get("series")).iter().enumerate() {
                let cid = s(ep.get("id"));
                if cid.is_empty() {
                    continue;
                }
                let mut title = s(ep.get("name"));
                if title.is_empty() {
                    title = format!("第 {} 章", idx + 1)
                }
                chapters.push(json!({"id":cid,"title":title,"order":idx}))
            }
            {
                st.stats.title_work(&src, "novel", &nid, &s(v.get("name")));
                let detail = json!({"source":"jm","novel_id":nid,"title":s(v.get("name")),"author":author(v.get("author")),"cover_url":novel_cover_url(&nid),"description":s(v.get("description")),"tags":tags(v.get("tags")),"category":null,"is_favorite":v.get("is_favorite").cloned().unwrap_or(Value::Null),"chapters":chapters,"raw":v});
                env(mark_detail(&st, &id, &src, detail).await)
            }
        }
        Err(e) => fail(1002, &e),
    }
}
pub async fn v2_novel_chapter(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path((src, cid)): Path<(String, String)>,
    Query(q): Query<HashMap<String, String>>,
) -> Json<Value> {
    if src != "jm" {
        return fail(1002, "Not supported source");
    }
    match jm_data(
        &st,
        &id,
        "/novelchapters",
        vec![
            ("ncid".into(), cid.clone()),
            ("lang".into(), qv(&q, "lang", "tw")),
        ],
        true,
    )
    .await
    {
        Ok(v) => {
            let nid = s(v.get("nid"));
            if !nid.is_empty() {
                st.stats
                    .record_work(&src, "novel", &nid, crate::stats::WorkEvent::Read, "");
            }
            env(
                json!({"source":"jm","chapter_id":if s(v.get("id")).is_empty(){cid}else{s(v.get("id"))},"title":if s(v.get("name")).is_empty(){s(v.get("title"))}else{s(v.get("name"))},"content":s(v.get("content")),"raw":v}),
            )
        }
        Err(e) => fail(1002, &e),
    }
}

pub async fn config_post(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Json(body): Json<Value>,
) -> Response {
    if id.site_user.is_empty() {
        return (
            StatusCode::UNAUTHORIZED,
            Json(errst(1014, "Aura login required")),
        )
            .into_response();
    }
    let u = s(body.get("username"));
    let p = s(body.get("password"));
    if u.is_empty() || p.is_empty() {
        return fail(1002, "Missing username or password").into_response();
    }
    match st.jm.login(&u, &p).await {
        Ok((raw, ck)) => {
            st.store.write_cookies(&id.user, &ck);
            jm_profile_store(&st, &id.user, &raw);
            let save = body
                .get("save_password")
                .and_then(|x| x.as_bool())
                .unwrap_or(false)
                || body
                    .get("auto_login")
                    .and_then(|x| x.as_bool())
                    .unwrap_or(false);
            if save {
                cred_set(&st, &id.site_user, &u, &p)
            };
            Json(json!({"status":"success","message":"Login successful and configuration updated","st":1001,"msg":"","raw":raw})).into_response()
        }
        Err(_) => (
            StatusCode::UNAUTHORIZED,
            Json(errst(
                1002,
                "Login failed. Please check your username and password.",
            )),
        )
            .into_response(),
    }
}
pub async fn session_relogin(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Json(body): Json<Value>,
) -> Json<Value> {
    if id.site_user.is_empty() {
        return fail(1014, "Aura login required");
    }
    let (mut u, mut p) = (s(body.get("username")), s(body.get("password")));
    if u.is_empty() || p.is_empty() {
        let x = cred_get(&st, &id.site_user);
        if u.is_empty() {
            u = x.0
        }
        if p.is_empty() {
            p = x.1
        }
    }
    if u.is_empty() || p.is_empty() {
        return fail(1002, "Missing username or password");
    }
    match st.jm.login(&u, &p).await {
        Ok((raw, ck)) => {
            st.store.write_cookies(&id.user, &ck);
            jm_profile_store(&st, &id.user, &raw);
            env(json!({"status":"success","raw":raw}))
        }
        Err(_) => fail(1014, "Relogin failed"),
    }
}
pub async fn v2_auth_login(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path(src): Path<String>,
    Json(body): Json<Value>,
) -> Json<Value> {
    let u = s(body.get("username"));
    let p = s(body.get("password"));
    if u.is_empty() || p.is_empty() {
        return fail(1002, "Missing username or password");
    }
    if src == "bika" {
        if id.site_user.is_empty() {
            return fail(1014, "请先登录站点账号");
        }
        match st.bika.sign_in(&u, &p).await {
            Ok(t) => {
                bika_cred_set(&st, &id.site_user, &u, &p, &t);
                return env(json!({"ok":true,"username":u}));
            }
            Err(e) => return fail(1002, &e),
        }
    }
    match st.jm.login(&u, &p).await {
        Ok((raw, ck)) => {
            st.store.write_cookies(&id.user, &ck);
            jm_profile_store(&st, &id.user, &raw);
            if !id.site_user.is_empty() {
                cred_set(&st, &id.site_user, &u, &p)
            }
            env(raw)
        }
        Err(e) => fail(1002, &e),
    }
}
pub async fn v2_auth_logout(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path(src): Path<String>,
) -> Json<Value> {
    if src == "bika" && !id.site_user.is_empty() {
        bika_cred_clear(&st, &id.site_user);
    } else {
        st.store.write_cookies(&id.user, &HashMap::new());
        if !id.site_user.is_empty() {
            cred_clear(&st, &id.site_user)
        }
    }
    env(json!({"ok":true}))
}
pub async fn v2_profile(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path(src): Path<String>,
) -> Json<Value> {
    if src == "bika" {
        let tok = bika_user_token(&st, &id).await;
        if tok.is_empty() {
            return fail(1002, "请先登录哔咔账号");
        }
        match st
            .bika
            .request(reqwest::Method::GET, "/users/profile", vec![], None, &tok)
            .await
        {
            Ok(d) => {
                let u = d.get("user").cloned().unwrap_or(d);
                let av = u.get("avatar").cloned().unwrap_or(json!({}));
                let rawav = bika_img_kind(&s(av.get("fileServer")), &s(av.get("path")), "creator");
                let avatar_url = if rawav.is_empty() {
                    Value::Null
                } else {
                    json!(format!(
                        "/api/image-proxy.jpg?url={}",
                        url::form_urlencoded::byte_serialize(rawav.as_bytes()).collect::<String>()
                    ))
                };
                return env(
                    json!({"source":"bika","username":u.get("email").cloned(),"nickname":u.get("name").cloned(),"avatar_url":avatar_url,"signature":u.get("slogan").cloned(),"raw":u}),
                );
            }
            Err(e) => return fail(1002, &e),
        }
    }
    let u = cred_user(&st, &id.site_user);
    let raw = jm_profile_raw(&st, &id.user);
    let nick = s(raw.get("fname").or(raw.get("username")));
    env(
        json!({"source":"jm","username":u,"nickname":if nick.is_empty(){Value::Null}else{json!(nick)},"avatar_url":null,"signature":null,"raw":raw}),
    )
}
pub async fn v2_checkin(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path(src): Path<String>,
) -> Json<Value> {
    if src == "bika" {
        let tok = bika_user_token(&st, &id).await;
        if tok.is_empty() {
            return fail(1002, "请先登录哔咔账号");
        }
        match st
            .bika
            .request(
                reqwest::Method::POST,
                "/users/punch-in",
                vec![],
                Some(json!({})),
                &tok,
            )
            .await
        {
            Ok(d) => return env(json!({"result":d})),
            Err(e) => return fail(1002, &e),
        }
    }
    let uid = jm_user_id(&st, &id.user);
    if uid.is_empty() {
        return fail(1002, "Missing user_id, please login again");
    }
    match jm_data(
        &st,
        &id,
        "/daily",
        vec![("user_id".into(), uid.clone())],
        false,
    )
    .await
    {
        Ok(d) => {
            let daily = find_daily_id(&d);
            if daily.is_empty() {
                return fail(1002, "Unable to get daily_id");
            }
            match jm_post_data(
                &st,
                &id,
                "/daily_chk",
                vec![("user_id".into(), uid), ("daily_id".into(), daily)],
            )
            .await
            {
                Ok(x) => env(x),
                Err(e) => fail(1002, &e),
            }
        }
        Err(e) => fail(1002, &e),
    }
}

async fn jm_post_data(
    st: &AppState,
    id: &Identity,
    path: &str,
    form: Vec<(String, String)>,
) -> Result<Value, String> {
    let ck = st.store.read_cookies(&id.user);
    let b = match st.jm.post(path, form.clone(), ck).await {
        Ok(x) => x,
        Err(e) => {
            if e.contains("HTTP 401") && jm_relogin_saved(st, id).await {
                let ck = st.store.read_cookies(&id.user);
                st.jm.post(path, form, ck).await?
            } else {
                return Err(e);
            }
        }
    };
    parsev(&b)
}
fn adapt_favorites(v: &Value) -> Value {
    if !v.is_object() {
        return json!({"content":[],"total":0,"pages":1,"folders":[]});
    }
    let content_src = if truthy(v.get("content").unwrap_or(&Value::Null)) {
        arr(v.get("content"))
    } else {
        arr(v.get("list"))
    };
    let mut content = vec![];
    for item in content_src {
        let Some(m) = item.as_object() else {
            continue;
        };
        let aid = s(m.get("id").or(m.get("album_id")));
        if aid.is_empty() {
            continue;
        }
        let mut image = s(m.get("image"));
        if image.is_empty() {
            image = cover_url(&aid);
        }
        let mut category = cat_title(m.get("category"));
        if category.is_empty() {
            category = "Favorite".into();
        }
        content.push(json!({"album_id":aid,"title":s(m.get("name").or(m.get("title"))),"author":author(m.get("author")),"image":image,"category":category}));
    }
    let folder_src = if truthy(v.get("folder_list").unwrap_or(&Value::Null)) {
        arr(v.get("folder_list"))
    } else {
        arr(v.get("folders"))
    };
    let folders = folder_src
        .iter()
        .filter_map(|f| {
            let m = f.as_object()?;
            let mut id = s(m.get("FID").or(m.get("id")));
            if id.is_empty() {
                id = "0".into();
            }
            Some(json!({"id":id,"name":s(m.get("name"))}))
        })
        .collect::<Vec<_>>();
    let total = if truthy(v.get("total").unwrap_or(&Value::Null)) {
        i(v.get("total"))
    } else {
        0
    };
    let mut page_size = content.len() as i64;
    if truthy(v.get("count").unwrap_or(&Value::Null)) {
        page_size = i(v.get("count"));
    }
    let pages_raw = if truthy(v.get("page_count").unwrap_or(&Value::Null)) {
        i(v.get("page_count"))
    } else {
        i(v.get("pages"))
    };
    let pages = if pages_raw > 0 {
        pages_raw
    } else if total > 0 && page_size > 0 {
        (total + page_size - 1) / page_size
    } else {
        1
    };
    json!({"content":content,"total":total,"pages":pages,"folders":folders})
}
fn jm_favorite_ids(st: &AppState, identity: &str) -> Vec<String> {
    let mut out = arr(Some(&jm_store_field(st, identity, "favorite_ids")))
        .iter()
        .map(|x| s(Some(x)))
        .filter(|x| !x.is_empty())
        .collect::<Vec<_>>();
    if let Some(m) = st
        .store
        .doc("jm_favorites.json")
        .get(identity)
        .and_then(|x| x.as_object())
    {
        out.extend(m.keys().cloned());
    }
    out.sort();
    out.dedup();
    out
}
fn write_jm_favorite_ids(st: &AppState, identity: &str, ids: Vec<String>) {
    st.store
        .update("jm.json", json!({"v":1,"users":{}}), false, |d| {
            if !d.is_object() {
                *d = json!({"v":1,"users":{}});
            }
            let root = d.as_object_mut().unwrap();
            root.insert("v".into(), json!(1));
            if !root.contains_key("users") {
                root.insert("users".into(), json!({}));
            }
            let users = root.get_mut("users").unwrap().as_object_mut().unwrap();
            if !users.contains_key(identity) {
                users.insert(identity.into(), json!({}));
            }
            let b = users.get_mut(identity).unwrap().as_object_mut().unwrap();
            b.insert("favorite_ids".into(), json!(ids));
        });
}
fn add_jm_favorite_ids(st: &AppState, identity: &str, add: &[String]) {
    if add.is_empty() {
        return;
    }
    let mut ids = jm_favorite_ids(st, identity);
    for x in add {
        if !x.is_empty() && !ids.contains(x) {
            ids.push(x.clone());
        }
    }
    ids.sort();
    ids.dedup();
    write_jm_favorite_ids(st, identity, ids);
}
pub async fn v2_favorites(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path(src): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Json<Value> {
    let page = qv(&q, "page", "1");
    if src == "bika" {
        let tok = bika_user_token(&st, &id).await;
        if tok.is_empty() {
            return fail(1002, "请先登录哔咔账号");
        }
        match st
            .bika
            .request(
                reqwest::Method::GET,
                "/users/favourite",
                vec![("s".into(), "dd".into()), ("page".into(), page)],
                None,
                &tok,
            )
            .await
        {
            Ok(d) => {
                let docs = d
                    .pointer("/comics/docs")
                    .and_then(|x| x.as_array())
                    .cloned()
                    .unwrap_or_default();
                return env(
                    json!({"items":docs.iter().filter_map(bika_sum_fav).collect::<Vec<_>>(),"folders":[],"pages":d.pointer("/comics/pages").cloned().unwrap_or(json!(1))}),
                );
            }
            Err(e) => return fail(1002, &e),
        }
    }
    match jm_data(
        &st,
        &id,
        "/favorite",
        vec![
            ("page".into(), page),
            ("folder_id".into(), qv(&q, "folder_id", "0")),
            ("o".into(), "mr".into()),
        ],
        false,
    )
    .await
    {
        Ok(v) => {
            let v = adapt_favorites(&v);
            let ids = arr(v.get("content"))
                .iter()
                .map(|x| s(x.get("album_id")))
                .filter(|x| !x.is_empty())
                .collect::<Vec<_>>();
            add_jm_favorite_ids(&st, &id.user, &ids);
            let items = v2list(&v, false);
            env(
                json!({"items":items,"folders":v.get("folders").cloned().unwrap_or(json!([])),"pages":v.get("pages").cloned().unwrap_or(json!(1))}),
            )
        }
        Err(e) => fail(1002, &e),
    }
}
pub async fn legacy_favorites(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Query(q): Query<HashMap<String, String>>,
) -> Json<Value> {
    match jm_data(
        &st,
        &id,
        "/favorite",
        vec![
            ("page".into(), qv(&q, "page", "1")),
            ("folder_id".into(), qv(&q, "folder_id", "0")),
            ("o".into(), "mr".into()),
        ],
        false,
    )
    .await
    {
        Ok(v) => {
            let v = adapt_favorites(&v);
            let ids = arr(v.get("content"))
                .iter()
                .map(|x| s(x.get("album_id")))
                .filter(|x| !x.is_empty())
                .collect::<Vec<_>>();
            add_jm_favorite_ids(&st, &id.user, &ids);
            env(v)
        }
        Err(e) => fail(1002, &e),
    }
}
fn fav_state(raw: &Value, desired: Option<bool>, cur: bool) -> bool {
    if let Some(x) = raw
        .get("type")
        .or(raw.get("action"))
        .or(raw.get("op"))
        .and_then(|x| x.as_str())
    {
        match x.to_lowercase().as_str() {
            "add" | "added" | "favorite" | "fav" | "on" | "1" | "true" => return true,
            "del" | "delete" | "removed" | "remove" | "unfavorite" | "off" | "0" | "false" => {
                return false
            }
            _ => {}
        }
    }
    if let Some(b) = raw.get("is_favorite").and_then(|x| x.as_bool()) {
        return b;
    }
    desired.unwrap_or(!cur)
}
fn local_fav(st: &AppState, user: &str, cid: &str) -> bool {
    !cid.is_empty() && jm_favorite_ids(st, user).iter().any(|x| x == cid)
}
fn set_local_fav(st: &AppState, user: &str, cid: &str, on: bool) {
    st.store.update("jm_favorites.json", json!({}), false, |d| {
        let root = d.as_object_mut().unwrap();
        if !root.contains_key(user) {
            root.insert(user.into(), json!({}));
        }
        let m = root.get_mut(user).unwrap().as_object_mut().unwrap();
        if on {
            m.insert(cid.into(), json!({"at":now()}));
        } else {
            m.remove(cid);
        }
    });
    let mut ids = jm_favorite_ids(st, user);
    if on {
        if !ids.iter().any(|x| x == cid) {
            ids.push(cid.to_string());
        }
    } else {
        ids.retain(|x| x != cid);
    }
    ids.sort();
    ids.dedup();
    write_jm_favorite_ids(st, user, ids);
}
pub async fn v2_toggle_favorite(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path((src, cid)): Path<(String, String)>,
    body: Option<Json<Value>>,
) -> Json<Value> {
    let desired = body.and_then(|x| x.get("desired_state").and_then(|v| v.as_bool()));
    if src == "bika" {
        let tok = bika_user_token(&st, &id).await;
        if tok.is_empty() {
            return fail(1002, "请先登录哔咔账号");
        }
        match st
            .bika
            .request(
                reqwest::Method::POST,
                &format!("/comics/{cid}/favourite"),
                vec![],
                Some(json!({})),
                &tok,
            )
            .await
        {
            Ok(d) => {
                let inferred = d
                    .get("action")
                    .and_then(|x| x.as_str())
                    .map(|x| x == "favourite")
                    .unwrap_or(desired.unwrap_or(true));
                let actual = st
                    .bika
                    .request(
                        reqwest::Method::GET,
                        &format!("/comics/{cid}"),
                        vec![],
                        None,
                        &tok,
                    )
                    .await
                    .ok()
                    .and_then(|x| {
                        x.get("comic")
                            .cloned()
                            .unwrap_or(x)
                            .get("isFavourite")
                            .and_then(|v| v.as_bool())
                    })
                    .unwrap_or(inferred);
                return env(json!({"result":d,"is_favorite":actual}));
            }
            Err(e) => return fail(1002, &e),
        }
    }
    let cur = local_fav(&st, &id.user, &cid);
    if desired == Some(cur) {
        return env(json!({"result":{"skipped":true},"is_favorite":cur}));
    }
    match jm_post_data(&st, &id, "/favorite", vec![("aid".into(), cid.clone())]).await {
        Ok(raw) => {
            let state = fav_state(&raw, desired, cur);
            set_local_fav(&st, &id.user, &cid, state);
            env(json!({"result":raw,"is_favorite":state}))
        }
        Err(e) => fail(1002, &e),
    }
}
pub async fn legacy_favorite_folder(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Json(body): Json<Value>,
) -> Json<Value> {
    let mut form = vec![("type".into(), s(body.get("type")))];
    for k in ["folder_id", "folder_name", "aid"] {
        let v = s(body.get(k));
        if !v.is_empty() {
            form.push((k.into(), v))
        }
    }
    if !form.iter().any(|(k, _)| k == "aid") {
        let aid = s(body.get("album_id"));
        if !aid.is_empty() {
            form.push(("aid".into(), aid));
        }
    }
    match jm_post_data(&st, &id, "/favorite_folder", form).await {
        Ok(v) => env(v),
        Err(e) => fail(1002, &e),
    }
}
fn bika_comment_node(item: &Value) -> Value {
    let user = item.get("_user").cloned().unwrap_or(json!({}));
    let avatar = user.get("avatar").cloned().unwrap_or(json!({}));
    let rawav = bika_img_kind(
        &s(avatar.get("fileServer")),
        &s(avatar.get("path")),
        "creator",
    );
    let avatar_url = if rawav.is_empty() {
        Value::Null
    } else {
        json!(format!(
            "/api/image-proxy.jpg?url={}",
            url::form_urlencoded::byte_serialize(rawav.as_bytes()).collect::<String>()
        ))
    };
    let mut reply_count = i(item.get("commentsCount"));
    if reply_count == 0 {
        reply_count = i(item.get("totalComments"));
    }
    let content = sanitize_comment_text(&s(item.get("content")))
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    json!({"CID":s(item.get("_id").or(item.get("id"))),"nickname":s(user.get("name")),"username":s(user.get("name")),"avatar":avatar_url,"content":content,"created_at":s(item.get("created_at")),"likes":i(item.get("likesCount")),"reply_count":reply_count,"replys":[]})
}

pub async fn v2_comments(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path((src, cid)): Path<(String, String)>,
    Query(q): Query<HashMap<String, String>>,
) -> Json<Value> {
    let page = qv(&q, "page", "1");
    if src == "bika" {
        let tok = bika_token(&st, &id).await;
        match st
            .bika
            .request(
                reqwest::Method::GET,
                &format!("/comics/{cid}/comments"),
                vec![("page".into(), page)],
                None,
                &tok,
            )
            .await
        {
            Ok(d) => {
                let docs = d
                    .pointer("/comments/docs")
                    .and_then(|x| x.as_array())
                    .cloned()
                    .unwrap_or_default();
                let mut list = docs.iter().map(bika_comment_node).collect::<Vec<_>>();
                let total = {
                    let t = i(d.pointer("/comments/total"));
                    if t == 0 {
                        list.len() as i64
                    } else {
                        t
                    }
                };
                let jobs = list
                    .iter()
                    .enumerate()
                    .filter_map(|(idx, x)| {
                        if i(x.get("reply_count")) > 0 {
                            let cid = s(x.get("CID"));
                            if !cid.is_empty() {
                                Some((idx, cid))
                            } else {
                                None
                            }
                        } else {
                            None
                        }
                    })
                    .collect::<Vec<_>>();
                if !jobs.is_empty() {
                    let children: Vec<_> =
                        futures::stream::iter(jobs.into_iter().take(20).map(|(idx, cid)| {
                            let st = st.clone();
                            let tok = tok.clone();

                            async move {
                                let kids = st
                                    .bika
                                    .request(
                                        reqwest::Method::GET,
                                        &format!("/comments/{cid}/childrens"),
                                        vec![("page".into(), "1".into())],
                                        None,
                                        &tok,
                                    )
                                    .await
                                    .ok()
                                    .map(|d| {
                                        arr(d.pointer("/comments/docs"))
                                            .iter()
                                            .map(bika_comment_node)
                                            .collect::<Vec<_>>()
                                    })
                                    .unwrap_or_default();
                                (idx, kids)
                            }
                        }))
                        .buffered(6)
                        .collect()
                        .await;
                    for (idx, kids) in children {
                        if let Some(node) = list.get_mut(idx).and_then(|x| x.as_object_mut()) {
                            node.insert("replys".into(), json!(kids));
                        }
                    }
                }
                return env(json!({"list":list,"total":total}));
            }
            Err(e) => return fail(1002, &e),
        }
    }
    match jm_data(
        &st,
        &id,
        "/forum",
        vec![
            ("mode".into(), "manhua".into()),
            ("aid".into(), cid),
            ("page".into(), page),
        ],
        false,
    )
    .await
    {
        Ok(v) => env(sanitize_comments(v)),
        Err(e) => fail(1002, &e),
    }
}
pub async fn v2_send_comment(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path((src, cid)): Path<(String, String)>,
    Json(body): Json<Value>,
) -> Json<Value> {
    let content = s(body.get("content"));
    if content.is_empty() {
        return fail(1002, "Field required");
    }
    let reply = s(body.get("reply_to"));
    if src == "bika" {
        let tok = bika_user_token(&st, &id).await;
        if tok.is_empty() {
            return fail(1002, "请先登录哔咔账号");
        }
        let (path, bodyv) = if reply.is_empty() {
            (
                format!("/comics/{cid}/comments"),
                json!({"content":content}),
            )
        } else {
            (format!("/comments/{reply}"), json!({"content":content}))
        };
        match st
            .bika
            .request(reqwest::Method::POST, &path, vec![], Some(bodyv), &tok)
            .await
        {
            Ok(d) => return env(json!({"result":d})),
            Err(e) => return fail(1002, &e),
        }
    }
    let mut form = vec![("comment".into(), content), ("aid".into(), cid)];
    if !reply.is_empty() {
        form.push(("comment_id".into(), reply))
    }
    match jm_post_data(&st, &id, "/comment", form).await {
        Ok(v) => env(sanitize_comments(v)),
        Err(e) => fail(1002, &e),
    }
}
pub async fn v2_like_comment(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path((src, cid)): Path<(String, String)>,
) -> Json<Value> {
    if src == "bika" {
        return fail(1002, "哔咔暂不支持评论点赞");
    }
    match jm_post_data(&st, &id, "/comment/like", vec![("cid".into(), cid)]).await {
        Ok(v) => env(v),
        Err(e) => fail(1002, &e),
    }
}
pub async fn v2_like_comic(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path((src, cid)): Path<(String, String)>,
) -> Json<Value> {
    if src == "bika" {
        let tok = bika_user_token(&st, &id).await;
        if tok.is_empty() {
            return fail(1002, "请先登录哔咔账号");
        }
        match st
            .bika
            .request(
                reqwest::Method::POST,
                &format!("/comics/{cid}/like"),
                vec![],
                Some(json!({})),
                &tok,
            )
            .await
        {
            Ok(d) => return env(json!({"result":d})),
            Err(e) => return fail(1002, &e),
        }
    }
    fail(1002, "JM comic like not supported in current API")
}

fn adapt_novel_favorites(v: &Value) -> Value {
    if !v.is_object() {
        return json!({"content":[],"total":0,"pages":1,"folders":[]});
    }
    let content_src = if truthy(v.get("content").unwrap_or(&Value::Null)) {
        arr(v.get("content"))
    } else {
        arr(v.get("list"))
    };
    let mut content = vec![];
    for item in content_src {
        let Some(m) = item.as_object() else {
            continue;
        };
        let nid = s(m.get("id").or(m.get("novel_id")));
        if nid.is_empty() {
            continue;
        }
        let mut image = s(m.get("image"));
        if image.is_empty() {
            image = novel_cover_url(&nid);
        }
        let mut category = cat_title(m.get("category"));
        if category.is_empty() {
            category = "Novel Favorite".into();
        }
        content.push(json!({"novel_id":nid,"title":s(m.get("name").or(m.get("title"))),"author":author(m.get("author")),"image":image,"category":category}));
    }
    let folder_src = if truthy(v.get("folder_list").unwrap_or(&Value::Null)) {
        arr(v.get("folder_list"))
    } else {
        arr(v.get("folders"))
    };
    let folders = folder_src
        .iter()
        .filter_map(|f| {
            let m = f.as_object()?;
            let mut id = s(m.get("FID").or(m.get("id")));
            if id.is_empty() {
                id = "0".into();
            }
            Some(json!({"id":id,"name":s(m.get("name"))}))
        })
        .collect::<Vec<_>>();
    let total = if truthy(v.get("total").unwrap_or(&Value::Null)) {
        i(v.get("total"))
    } else {
        0
    };
    let mut page_size = content.len() as i64;
    if truthy(v.get("count").unwrap_or(&Value::Null)) {
        page_size = i(v.get("count"));
    }
    let pages_raw = if truthy(v.get("page_count").unwrap_or(&Value::Null)) {
        i(v.get("page_count"))
    } else {
        i(v.get("pages"))
    };
    let pages = if pages_raw > 0 {
        pages_raw
    } else if total > 0 && page_size > 0 {
        (total + page_size - 1) / page_size
    } else {
        1
    };
    json!({"content":content,"total":total,"pages":pages,"folders":folders})
}
pub async fn v2_novel_favorites(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path(src): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Json<Value> {
    if src != "jm" {
        return fail(1002, "Not supported source");
    }
    match jm_data(
        &st,
        &id,
        "/novel_favorites",
        vec![
            ("page".into(), qv(&q, "page", "1")),
            ("folder_id".into(), qv(&q, "folder_id", "")),
            ("o".into(), qv(&q, "o", "mr")),
        ],
        false,
    )
    .await
    {
        Ok(v) => {
            let v = adapt_novel_favorites(&v);
            env(
                json!({"list":novel_list_out(&v),"total":i(v.get("total")),"pages":v.get("pages").cloned().unwrap_or(json!(1)),"folders":v.get("folders").cloned().unwrap_or(json!([]))}),
            )
        }
        Err(e) => fail(1002, &e),
    }
}
pub async fn v2_novel_like(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path((src, nid)): Path<(String, String)>,
) -> Json<Value> {
    if src != "jm" {
        return fail(1002, "Not supported source");
    }
    match jm_post_data(&st, &id, "/like", vec![("nid".into(), nid)]).await {
        Ok(v) => env(v),
        Err(e) => fail(1002, &e),
    }
}
pub async fn v2_novel_toggle_favorite(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path((src, nid)): Path<(String, String)>,
    body: Option<Json<Value>>,
) -> Json<Value> {
    if src != "jm" {
        return fail(1002, "Not supported source");
    }
    let desired = body.and_then(|x| x.get("desired_state").and_then(|v| v.as_bool()));
    match jm_post_data(&st, &id, "/novel_favorites", vec![("nid".into(), nid)]).await {
        Ok(raw) => {
            let state = fav_state(&raw, desired, false);
            env(json!({"result":raw,"is_favorite":state}))
        }
        Err(e) => fail(1002, &e),
    }
}
pub async fn v2_novel_favorite_folder(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path((src, nid)): Path<(String, String)>,
    Json(body): Json<Value>,
) -> Json<Value> {
    if src != "jm" {
        return fail(1002, "Not supported source");
    }
    let mut form = vec![("type".into(), s(body.get("type"))), ("nid".into(), nid)];
    for k in ["folder_id", "folder_name"] {
        let v = s(body.get(k));
        if !v.is_empty() {
            form.push((k.into(), v))
        }
    }
    match jm_post_data(&st, &id, "/novel_favorites_folder", form).await {
        Ok(v) => env(json!({"result":v})),
        Err(e) => fail(1002, &e),
    }
}
pub async fn v2_novel_comments(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path((src, nid)): Path<(String, String)>,
    Query(q): Query<HashMap<String, String>>,
) -> Json<Value> {
    if src != "jm" {
        return fail(1002, "Not supported source");
    }
    match jm_data(
        &st,
        &id,
        "/forum",
        vec![
            ("mode".into(), "novel".into()),
            ("nid".into(), nid),
            ("page".into(), qv(&q, "page", "1")),
        ],
        false,
    )
    .await
    {
        Ok(v) => env(sanitize_comments(v)),
        Err(e) => fail(1002, &e),
    }
}
pub async fn v2_novel_send_comment(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path((src, nid)): Path<(String, String)>,
    Json(body): Json<Value>,
) -> Json<Value> {
    if src != "jm" {
        return fail(1002, "Not supported source");
    }
    let content = s(body.get("content"));
    if content.is_empty() {
        return fail(1002, "Field required");
    }
    let mut form = vec![("comment".into(), content), ("nid".into(), nid)];
    let parent = s(body.get("comment_id"));
    if !parent.is_empty() {
        form.push(("comment_id".into(), parent))
    }
    match jm_post_data(&st, &id, "/comment", form).await {
        Ok(v) => env(sanitize_comments(v)),
        Err(e) => fail(1002, &e),
    }
}

fn filter_rule(st: &Store, user: &str, src: &str) -> Value {
    let doc = st.doc("filters.json");
    let v = doc.pointer(&format!("/users/{user}/{src}")).cloned();
    if v.is_some() {
        return v.unwrap();
    }
    if user.starts_with("g:") || user == "anon" {
        if let Some(v) = doc.pointer(&format!("/users/anon/{src}")) {
            return v.clone();
        }
    }
    json!({"words":[],"presets":{"ntr":false},"auto":[]})
}
fn filter_view(rule: Value) -> Value {
    let mut out = rule;
    if let Some(m) = out.as_object_mut() {
        m.insert(
            "presets_meta".into(),
            json!([{"key":"ntr","label":"屏蔽 NTR（牛头人）","hint":"牛头人 / 人妻 / 出轨 / 嫖娼 / 强制 / 哥布林 等同类（中·日·英）","count":83}]),
        );
    }
    out
}

pub async fn filter_get(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path(src): Path<String>,
) -> Json<Value> {
    env(filter_view(filter_rule(&st.store, &id.user, &src)))
}
pub async fn filter_put(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path(src): Path<String>,
    Json(body): Json<Value>,
) -> Json<Value> {
    let mut words = arr(body.get("words"))
        .iter()
        .map(|x| s(Some(x)).trim().to_string())
        .filter(|x| !x.is_empty())
        .collect::<Vec<_>>();
    words.dedup();
    words.truncate(500);
    let presets = body.get("presets").cloned().unwrap_or(json!({"ntr":false}));
    let auto = arr(filter_rule(&st.store, &id.user, &src).get("auto"));
    st.store
        .update("filters.json", json!({"v":1,"users":{}}), false, |d| {
            let root = d.as_object_mut().unwrap();
            if !root.contains_key("users") {
                root.insert("users".into(), json!({}));
            }
            let users = root.get_mut("users").unwrap().as_object_mut().unwrap();
            if !users.contains_key(&id.user) {
                users.insert(id.user.clone(), json!({}));
            }
            users
                .get_mut(&id.user)
                .unwrap()
                .as_object_mut()
                .unwrap()
                .insert(
                    src.clone(),
                    json!({"words":words,"presets":presets,"auto":auto}),
                );
        });
    env(filter_view(filter_rule(&st.store, &id.user, &src)))
}
pub async fn filter_block(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path(src): Path<String>,
    Json(body): Json<Value>,
) -> Json<Value> {
    let mut cur = filter_rule(&st.store, &id.user, &src);
    let w = s(body.get("word")).trim().to_string();
    if !w.is_empty() {
        let mut words = arr(cur.get("words"))
            .iter()
            .map(|x| s(Some(x)))
            .collect::<Vec<_>>();
        if !words.iter().any(|x| x.eq_ignore_ascii_case(&w)) {
            words.push(w.clone())
        }
        cur.as_object_mut()
            .unwrap()
            .insert("words".into(), json!(words));
        st.store
            .update("filters.json", json!({"v":1,"users":{}}), false, |d| {
                let root = d.as_object_mut().unwrap();
                if !root.contains_key("users") {
                    root.insert("users".into(), json!({}));
                }
                let users = root.get_mut("users").unwrap().as_object_mut().unwrap();
                if !users.contains_key(&id.user) {
                    users.insert(id.user.clone(), json!({}));
                }
                users
                    .get_mut(&id.user)
                    .unwrap()
                    .as_object_mut()
                    .unwrap()
                    .insert(src.clone(), cur.clone());
            });
    }
    env(filter_view(filter_rule(&st.store, &id.user, &src)))
}

fn dl_max_queued() -> usize {
    std::env::var("JM_AURA_DL_MAX_QUEUED")
        .ok()
        .and_then(|x| x.parse().ok())
        .unwrap_or(10)
        .clamp(1, 100)
}
pub async fn dl_create(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path(src): Path<String>,
    Json(body): Json<Value>,
) -> Json<Value> {
    if id.site_user.is_empty() {
        return fail(1014, "Not authenticated");
    }
    let comic = s(body.get("comic_id"));
    if comic.is_empty() {
        return fail(1002, "Missing comic_id");
    }
    let max_queued = dl_max_queued();
    if st.dl.queued_count(&id.site_user) >= max_queued {
        return fail(
            1006,
            &format!("排队中的下载任务已达上限（{max_queued} 个），请等待现有任务完成后再试"),
        );
    }
    let mut chapters = arr(body.get("chapters"))
        .iter()
        .map(|x| json!({"id":s(x.get("id")),"title":s(x.get("title"))}))
        .filter(|x| !s(x.get("id")).is_empty())
        .collect::<Vec<_>>();
    let mut title = s(body.get("comic_title"));
    if body
        .get("include_all")
        .and_then(|x| x.as_bool())
        .unwrap_or(false)
        || chapters.is_empty()
    {
        if src == "bika" {
            let detail = bika_comic_detail(&st, &id, &comic).await.0;
            let d = detail.get("data").cloned().unwrap_or(json!({}));
            chapters = arr(d.get("chapters"))
                .iter()
                .map(|x| json!({"id":s(x.get("id")),"title":s(x.get("title"))}))
                .collect();
            if title.is_empty() {
                title = s(d.get("title"))
            }
        } else if let Ok(v) = jm_data(
            &st,
            &id,
            "/album",
            vec![
                ("comicName".into(), "".into()),
                ("id".into(), comic.clone()),
            ],
            true,
        )
        .await
        {
            let series = arr(v.get("series"));
            if series.is_empty() {
                chapters = vec![json!({"id":comic,"title":"第 1 话"})]
            } else {
                chapters=series.iter().enumerate().map(|(idx,e)|json!({"id":s(e.get("id")),"title":if s(e.get("name")).is_empty(){format!("第 {} 话",idx+1)}else{s(e.get("name"))}})).filter(|x|!s(x.get("id")).is_empty()).collect()
            }
            if title.is_empty() {
                title = s(v.get("name"))
            }
        }
    }
    if title.is_empty() {
        title = comic.clone()
    }
    if chapters.is_empty() {
        return fail(1002, "没有可下载章节");
    }
    let tid = uuid::Uuid::new_v4().to_string();
    let identity = if src == "bika" {
        format!("site:{}", id.site_user)
    } else {
        id.user.clone()
    };
    let lossless = body
        .get("lossless")
        .and_then(|x| x.as_bool())
        .unwrap_or(false);
    if lossless && !afdian_bound(&st, &id.site_user) {
        return fail(
            1002,
            "无损下载为爱发电赞助者专享，请在「设置」中绑定赞助订单号",
        );
    }
    st.stats.record_work(
        &src,
        "comic",
        &comic,
        crate::stats::WorkEvent::Download,
        &title,
    );
    let task = json!({"task_id":tid,"album_id":comic,"album_title":title,"status":"queued","stage":"queued","message":"排队中","total_images":0,"downloaded_images":0,"total_zip_files":0,"zipped_files":0,"percent":0,"chapters":chapters,"source":src,"owner":id.site_user,"identity":identity,"lossless":lossless,"created_at":now()});
    st.dl.insert(tid.clone(), task.clone());
    st.dl.persist(&st.store);
    let st2 = st.clone();
    let tid2 = tid.clone();
    tokio::spawn(async move { crate::download::run_comic_task(st2, tid2).await });
    env(crate::download::public(&task, &src))
}
pub async fn dl_get(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path((src, tid)): Path<(String, String)>,
) -> Json<Value> {
    if id.site_user.is_empty() {
        return fail(1014, "Not authenticated");
    }
    match st.dl.snapshot(&tid, &id.site_user) {
        Some(t) => env(crate::download::public(&t, &src)),
        None => fail(1002, "Task not found"),
    }
}
pub async fn dl_cancel(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path((src, tid)): Path<(String, String)>,
) -> Json<Value> {
    let _ = src;
    if id.site_user.is_empty() {
        return fail(1014, "Not authenticated");
    }
    if st.dl.snapshot(&tid, &id.site_user).is_none() {
        return fail(1002, "Task not found");
    }
    if st.dl.cancel(&tid) {
        st.dl.persist(&st.store);
        env(json!({"status":"cancelled"}))
    } else {
        fail(1002, "Task not found or cannot be cancelled")
    }
}
pub async fn dl_file(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path((_src, tid)): Path<(String, String)>,
) -> Response {
    if id.site_user.is_empty() {
        return (
            StatusCode::UNAUTHORIZED,
            Json(errst(1014, "Not authenticated")),
        )
            .into_response();
    }
    let Some(t) = st.dl.snapshot(&tid, &id.site_user) else {
        return (StatusCode::NOT_FOUND, "Zip not available").into_response();
    };
    if s(t.get("status")) != "completed" {
        return (StatusCode::NOT_FOUND, "Zip not available").into_response();
    }
    let zp = s(t.get("zip_path"));
    let f = match tokio::fs::File::open(&zp).await {
        Ok(f) => f,
        Err(_) => return (StatusCode::NOT_FOUND, "File not found").into_response(),
    };
    let len = f.metadata().await.map(|x| x.len()).unwrap_or(0);
    let stream = tokio_util::io::ReaderStream::new(f);
    let mut r = Response::new(Body::from_stream(stream));
    let ext = std::path::Path::new(&zp)
        .extension()
        .and_then(|x| x.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let content_type = match ext.as_str() {
        "txt" => "text/plain; charset=utf-8",
        "epub" => "application/epub+zip",
        "zip" => "application/zip",
        _ => "application/octet-stream",
    };
    r.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(content_type),
    );
    r.headers_mut().insert(
        header::CONTENT_LENGTH,
        HeaderValue::from_str(&len.to_string()).unwrap(),
    );
    if let Some(name) = std::path::Path::new(&zp)
        .file_name()
        .and_then(|x| x.to_str())
    {
        let cd = content_disposition_attachment(name);
        if let Ok(v) = HeaderValue::from_str(&cd) {
            r.headers_mut().insert(header::CONTENT_DISPOSITION, v);
        }
    }
    r
}
pub fn content_disposition_attachment(name: &str) -> String {
    let ascii_fallback: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let fallback = if ascii_fallback.trim_matches('_').is_empty() {
        "download".to_string()
    } else {
        ascii_fallback
    };
    let mut encoded = String::with_capacity(name.len() * 3);
    for &b in name.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            encoded.push(b as char);
        } else {
            encoded.push_str(&format!("%{b:02X}"));
        }
    }
    format!("attachment; filename=\"{fallback}\"; filename*=UTF-8''{encoded}")
}
pub async fn cache_stats(State(st): State<AppState>) -> Json<Value> {
    env(
        json!({"upstream_api":st.jm.cache_stats(),"packed_responses":json_resp_cache_stats(),"images":st.img.stats(),"downloads":{"tasks":st.dl.tasks.len()}}),
    )
}
pub async fn cache_cleanup(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    if id.site_user.is_empty() {
        return (
            StatusCode::UNAUTHORIZED,
            Json(errst(1014, "Not authenticated")),
        )
            .into_response();
    }
    let is_admin = st.store.read_doc("site_users.json", |users| {
        site_user(users, &id.site_user)
            .and_then(|x| x.get("is_admin"))
            .and_then(|x| x.as_bool())
            .unwrap_or(false)
    });
    let min_keep = if is_admin { 0 } else { 1 };
    let keep = qi(&q, "keep_days", 7).max(min_keep);
    let cutoff = now() - keep * 86400;
    let dir = (*st.dl.dir).clone();
    let removed = tokio::task::spawn_blocking(move || {
        let mut removed = 0;
        if let Ok(rd) = std::fs::read_dir(&dir) {
            for e in rd.flatten() {
                if let Ok(md) = e.metadata() {
                    if md
                        .modified()
                        .ok()
                        .and_then(|x| x.duration_since(std::time::UNIX_EPOCH).ok())
                        .map(|x| x.as_secs() as i64)
                        .unwrap_or(0)
                        < cutoff
                    {
                        if std::fs::remove_file(e.path()).is_ok() {
                            removed += 1
                        }
                    }
                }
            }
        }
        removed
    })
    .await
    .unwrap_or(0);
    env(json!({"removed_dirs":removed,"removed_work":removed,"keep_days":keep})).into_response()
}

fn rec_doc_posts(d: &Value) -> Vec<Value> {
    arr(d.get("posts"))
}
fn rec_stats(p: &Value, me: &str) -> (i64, i64, bool) {
    let comments = arr(p.get("comments"));
    let (like_count, liked) = match p.get("likes") {
        Some(Value::Object(m)) => (m.len(), !me.is_empty() && m.contains_key(me)),
        Some(Value::Array(a)) => (
            a.len(),
            !me.is_empty() && a.iter().any(|x| s(Some(x)) == me),
        ),
        _ => (0, false),
    };
    (like_count as i64, comments.len() as i64, liked)
}
fn jm_display_name(st: &AppState, author: &str) -> String {
    let users = st.store.doc("jm.json");
    let Some(map) = users.get("users").and_then(|x| x.as_object()) else {
        return author.to_string();
    };
    let mut profile = map.get(author).and_then(|x| x.get("profile"));
    if profile.is_none() {
        let prefix = format!("{author}#jm#");
        profile = map
            .iter()
            .find(|(k, _)| k.starts_with(&prefix))
            .and_then(|(_, v)| v.get("profile"));
    }
    let name = profile
        .map(|p| {
            let a = s(p.get("fname"));
            if a.is_empty() {
                s(p.get("username"))
            } else {
                a
            }
        })
        .unwrap_or_default();
    if name.is_empty() {
        author.to_string()
    } else {
        name
    }
}
fn rec_comment_public(st: &AppState, c: &Value, me: &str, admin: bool) -> Value {
    let author = s(c.get("author"));
    json!({"id":s(c.get("id")),"body":s(c.get("body")),"author":author,"author_name":jm_display_name(st,&author),"created_at":i(c.get("created_at")),"can_delete":admin||(!me.is_empty()&&me==author)})
}

fn rec_public(st: &AppState, p: &Value, me: &str, admin: bool) -> Value {
    let (lc, cc, liked) = rec_stats(p, me);
    let author = s(p.get("author"));
    let source = if s(p.get("source")) == "bika" {
        "bika"
    } else {
        "jm"
    };
    let kind = if s(p.get("kind")) == "novel" {
        "novel"
    } else {
        "comic"
    };
    let cid = s(p.get("comic_id"));
    let mut cover = s(p.get("cover_url"));
    if cover.is_empty() && !cid.is_empty() && source != "bika" {
        cover = if kind == "novel" {
            novel_cover_url(&cid)
        } else {
            cover_url(&cid)
        }
    }
    json!({"id":s(p.get("id")),"comic_id":cid,"comic_title":s(p.get("comic_title")),"kind":kind,"source":source,"body":s(p.get("body")),"author":author.clone(),"author_name":jm_display_name(st,&author),"created_at":i(p.get("created_at")),"cover_url":cover,"images":p.get("images").cloned().unwrap_or(json!([])),"like_count":lc,"comment_count":cc,"liked_by_me":liked,"can_delete":admin||(!me.is_empty()&&me==author)})
}
static COMMUNITY_RATE: once_cell::sync::Lazy<dashmap::DashMap<String, Vec<i64>>> =
    once_cell::sync::Lazy::new(|| dashmap::DashMap::new());
fn community_rate_allow(key: &str, limit: usize) -> bool {
    let cutoff = now() - 60;
    let mut e = COMMUNITY_RATE.entry(key.into()).or_default();
    e.retain(|x| *x > cutoff);
    if e.len() >= limit {
        return false;
    }
    e.push(now());
    true
}

fn rec_admin(st: &AppState, u: &str) -> bool {
    if u.trim().is_empty() {
        return false;
    }
    let site_admin = site_user(&st.store.doc("site_users.json"), u)
        .and_then(|x| x.get("is_admin"))
        .and_then(|x| x.as_bool())
        .unwrap_or(false);
    site_admin
        || u.eq_ignore_ascii_case(
            &std::env::var("JM_AURA_RECOMMEND_ADMIN").unwrap_or_else(|_| "Tom6814".into()),
        )
}
pub async fn recommend_list(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Query(q): Query<HashMap<String, String>>,
) -> Json<Value> {
    let page = qi(&q, "page", 1).max(1) as usize;
    let size = (qi(&q, "page_size", 10).clamp(1, 50)) as usize;
    let me = &id.site_user;
    let mut posts = rec_doc_posts(&st.store.doc("recommendations.json"));
    posts.sort_by_key(|x| -i(x.get("created_at")));
    let total = posts.len();
    let start = ((page - 1) * size).min(total);
    let end = (start + size).min(total);
    let admin = rec_admin(&st, me);
    let items = posts[start..end]
        .iter()
        .map(|p| rec_public(&st, p, me, admin))
        .collect::<Vec<_>>();
    env(
        json!({"items":items,"total":total,"page":page,"page_size":size,"has_more":end<total,"is_moderator":admin}),
    )
}
fn valid_recommend_id(source: &str, id: &str) -> bool {
    let id = id.trim();
    if source == "bika" {
        return (6..=32).contains(&id.len()) && id.chars().all(|c| c.is_ascii_hexdigit());
    }
    !id.is_empty() && id.len() <= 12 && id.chars().all(|c| c.is_ascii_digit())
}
pub async fn recommend_create(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Json(body): Json<Value>,
) -> Json<Value> {
    if id.site_user.is_empty() {
        return fail(1014, "Not authenticated");
    }
    if !community_rate_allow(&format!("post:{}", id.site_user), 5) {
        return fail(1006, "Rate limit exceeded");
    }
    let source = if s(body.get("source")) == "bika" {
        "bika"
    } else {
        "jm"
    };
    let cid = s(body.get("comic_id")).trim().to_string();
    let kind = if source == "bika" {
        "comic"
    } else if s(body.get("kind")) == "novel" {
        "novel"
    } else {
        "comic"
    };
    let mut title = String::new();
    let mut cover = String::new();
    if !cid.is_empty() {
        if !valid_recommend_id(source, &cid) {
            return fail(1006, "Invalid comic_id");
        }
        if source == "bika" {
            let d = bika_comic_detail(&st, &id, &cid).await.0;
            let x = d.get("data").cloned().unwrap_or(json!({}));
            title = s(x.get("title"));
            cover = s(x.get("cover_url"))
        } else if kind == "novel" {
            if let Ok(v) =
                jm_data(&st, &id, "/novel", vec![("nid".into(), cid.clone())], true).await
            {
                title = s(v.get("name"))
            }
        } else if let Ok(v) = jm_data(
            &st,
            &id,
            "/album",
            vec![("comicName".into(), "".into()), ("id".into(), cid.clone())],
            true,
        )
        .await
        {
            title = s(v.get("name"))
        }
    }
    let text = s(body.get("body"))
        .trim()
        .chars()
        .take(1000)
        .collect::<String>();
    let mut images = arr(body.get("images"))
        .iter()
        .map(|x| s(Some(x)))
        .filter(|x| x.starts_with("http://") || x.starts_with("https://"))
        .collect::<Vec<_>>();
    images.dedup();
    images.truncate(9);
    if text.is_empty() && images.is_empty() {
        return fail(1002, "Missing content");
    }
    let pid = random_b64(12);
    let post = json!({"id":pid,"comic_id":cid,"comic_title":title,"kind":kind,"source":source,"body":text,"author":id.site_user,"created_at":now()*1000,"images":images,"cover_url":cover,"likes":{},"comments":[]});
    st.store.update(
        "recommendations.json",
        json!({"v":1,"posts":[]}),
        false,
        |d| {
            let root = d.as_object_mut().unwrap();
            if !root.contains_key("posts") {
                root.insert("posts".into(), json!([]));
            }
            let a = root.get_mut("posts").unwrap().as_array_mut().unwrap();
            a.push(post.clone());
            if a.len() > 5000 {
                let n = a.len() - 5000;
                a.drain(0..n);
            }
        },
    );
    env(json!({"status":"success","post":rec_public(&st,&post,&id.site_user,true)}))
}
pub async fn recommend_delete(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path(pid): Path<String>,
) -> Json<Value> {
    if id.site_user.is_empty() {
        return fail(1014, "Not authenticated");
    }
    let admin = rec_admin(&st, &id.site_user);
    let mut result = Err("Post not found");
    st.store.update(
        "recommendations.json",
        json!({"v":1,"posts":[]}),
        false,
        |d| {
            if let Some(a) = d.get_mut("posts").and_then(|x| x.as_array_mut()) {
                if let Some(pos) = a.iter().position(|x| s(x.get("id")) == pid) {
                    if admin || s(a[pos].get("author")) == id.site_user {
                        a.remove(pos);
                        result = Ok(())
                    } else {
                        result = Err("Permission denied")
                    }
                }
            }
        },
    );
    match result {
        Ok(_) => env(json!({"status":"success"})),
        Err(e) => fail(1002, e),
    }
}
pub async fn recommend_like(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path(pid): Path<String>,
) -> Json<Value> {
    if id.site_user.is_empty() {
        return fail(1014, "Not authenticated");
    }
    if !community_rate_allow(&format!("like:{}", id.site_user), 40) {
        return fail(1006, "Too many requests");
    }
    let mut out = None;
    st.store.update(
        "recommendations.json",
        json!({"v":1,"posts":[]}),
        false,
        |d| {
            if let Some(p) = d
                .get_mut("posts")
                .and_then(|x| x.as_array_mut())
                .and_then(|a| a.iter_mut().find(|x| s(x.get("id")) == pid))
            {
                let m = p.as_object_mut().unwrap();
                if !m.get("likes").and_then(|x| x.as_object()).is_some() {
                    m.insert("likes".into(), json!({}));
                }
                let (liked, like_count) = {
                    let likes = m.get_mut("likes").unwrap().as_object_mut().unwrap();
                    let mut liked = false;
                    if likes.remove(&id.site_user).is_none() {
                        likes.insert(id.site_user.clone(), json!(now() * 1000));
                        liked = true;
                    }
                    (liked, likes.len())
                };
                if like_count == 0 {
                    m.remove("likes");
                }
                out = Some(json!({"liked":liked,"like_count":like_count}))
            }
        },
    );
    if let Some(x) = out {
        env(x)
    } else {
        fail(1002, "Post not found")
    }
}
pub async fn recommend_comments(
    State(_st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path(pid): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Json<Value> {
    let page = qi(&q, "page", 1).max(1) as usize;
    let size = qi(&q, "page_size", 20).clamp(1, 100) as usize;
    let d = _st.store.doc("recommendations.json");
    let posts_tmp = arr(d.get("posts"));
    let Some(p) = posts_tmp.iter().find(|x| s(x.get("id")) == pid) else {
        return fail(1002, "Post not found");
    };
    let mut cs = arr(p.get("comments"));
    cs.sort_by_key(|x| -i(x.get("created_at")));
    let total = cs.len();
    let start = ((page - 1) * size).min(total);
    let end = (start + size).min(total);
    let me = &id.site_user;
    let admin = rec_admin(&_st, me);
    let items = cs[start..end]
        .iter()
        .map(|c| rec_comment_public(&_st, c, me, admin))
        .collect::<Vec<_>>();
    env(json!({"items":items,"total":total,"page":page,"page_size":size,"has_more":end<total}))
}
pub async fn recommend_comment_create(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path(pid): Path<String>,
    Json(body): Json<Value>,
) -> Json<Value> {
    if id.site_user.is_empty() {
        return fail(1014, "Not authenticated");
    }
    let text = s(body.get("body"))
        .trim()
        .chars()
        .take(500)
        .collect::<String>();
    if !community_rate_allow(&format!("comment:{}", id.site_user), 20) {
        return fail(1006, "Too many requests");
    }
    if text.is_empty() {
        return fail(1002, "Missing content");
    }
    let c = json!({"id":random_b64(10),"body":text,"author":id.site_user,"author_name":jm_display_name(&st,&id.site_user),"created_at":now()*1000,"can_delete":true});
    let mut ok = false;
    st.store.update(
        "recommendations.json",
        json!({"v":1,"posts":[]}),
        false,
        |d| {
            if let Some(p) = d
                .get_mut("posts")
                .and_then(|x| x.as_array_mut())
                .and_then(|a| a.iter_mut().find(|x| s(x.get("id")) == pid))
            {
                let m = p.as_object_mut().unwrap();
                if !m.contains_key("comments") {
                    m.insert("comments".into(), json!([]));
                }
                let cs = m.get_mut("comments").unwrap().as_array_mut().unwrap();
                cs.push(c.clone());
                if cs.len() > 500 {
                    let n = cs.len() - 500;
                    cs.drain(0..n);
                }
                ok = true
            }
        },
    );
    if ok {
        env(c)
    } else {
        fail(1002, "Post not found")
    }
}
pub async fn recommend_comment_delete(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path(cid): Path<String>,
) -> Json<Value> {
    if id.site_user.is_empty() {
        return fail(1014, "Not authenticated");
    }
    let admin = rec_admin(&st, &id.site_user);
    let mut ok = false;
    st.store.update(
        "recommendations.json",
        json!({"v":1,"posts":[]}),
        false,
        |d| {
            if let Some(posts) = d.get_mut("posts").and_then(|x| x.as_array_mut()) {
                for p in posts {
                    if let Some(cs) = p.get_mut("comments").and_then(|x| x.as_array_mut()) {
                        if let Some(pos) = cs.iter().position(|x| s(x.get("id")) == cid) {
                            if admin || s(cs[pos].get("author")) == id.site_user {
                                cs.remove(pos);
                                ok = true;
                            }
                            break;
                        }
                    }
                }
            }
        },
    );
    if ok {
        env(json!({"status":"success"}))
    } else {
        fail(1002, "Permission denied")
    }
}

fn novel_public(t: &Value, src: &str) -> Value {
    let mut x = t.clone();
    if let Some(m) = x.as_object_mut() {
        m.remove("owner");
        m.remove("zip_path");
        m.remove("identity");
        if m.get("status").and_then(|v| v.as_str()) == Some("completed") {
            let id = s(m.get("task_id"));
            m.insert(
                "download_url".into(),
                json!(format!("/api/v2/{src}/novel/export/tasks/{id}/download")),
            );
        }
    }
    x
}
pub async fn novel_export_create(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path(src): Path<String>,
    Json(body): Json<Value>,
) -> Json<Value> {
    if id.site_user.is_empty() {
        return fail(1014, "Not authenticated");
    }
    if src != "jm" {
        return fail(1002, "Not supported source");
    }
    let nid = s(body.get("novel_id"));
    if nid.is_empty() {
        return fail(1002, "Missing novel_id");
    }
    if st.dl.queued_count(&id.site_user) >= dl_max_queued() {
        return fail(1006, "排队中的导出任务已达上限");
    }
    let mut chapters = arr(body.get("chapters"))
        .iter()
        .map(|x| json!({"id":s(x.get("id")),"title":s(x.get("title"))}))
        .filter(|x| !s(x.get("id")).is_empty())
        .collect::<Vec<_>>();
    let mut title = s(body.get("novel_title"));
    let mut author = s(body.get("author"));
    if body
        .get("include_all")
        .and_then(|x| x.as_bool())
        .unwrap_or(false)
        || chapters.is_empty()
        || title.is_empty()
    {
        if let Ok(v) = jm_data(&st, &id, "/novel", vec![("nid".into(), nid.clone())], true).await {
            if chapters.is_empty() {
                chapters=arr(v.get("series")).iter().enumerate().map(|(idx,e)|json!({"id":s(e.get("id")),"title":if s(e.get("name")).is_empty(){format!("第 {} 章",idx+1)}else{s(e.get("name"))}})).filter(|x|!s(x.get("id")).is_empty()).collect()
            }
            if title.is_empty() {
                title = s(v.get("name"))
            }
            if author.is_empty() {
                author = crate::util::author(v.get("author"))
            }
        }
    }
    if chapters.is_empty() {
        return fail(1002, "没有可导出章节");
    }
    if title.is_empty() {
        title = nid.clone()
    }
    let tid = uuid::Uuid::new_v4().to_string();
    let lang = if s(body.get("lang")) == "cn" {
        "cn"
    } else {
        "tw"
    };
    let format = if s(body.get("format")) == "epub" {
        "epub"
    } else {
        "txt"
    };
    st.stats.record_work(
        &src,
        "novel",
        &nid,
        crate::stats::WorkEvent::Download,
        &title,
    );
    let task = json!({"task_id":tid,"novel_id":nid,"novel_title":title,"author":author,"lang":lang,"format":format,"status":"queued","stage":"queued","message":"排队中","total_chapters":chapters.len(),"downloaded_chapters":0,"failed_chapters":0,"percent":0,"chapters":chapters,"source":src,"owner":id.site_user,"identity":id.user,"created_at":now()});
    st.dl.insert(tid.clone(), task.clone());
    st.dl.persist(&st.store);
    let st2 = st.clone();
    let tid2 = tid.clone();
    tokio::spawn(async move { crate::download::run_novel_task(st2, tid2).await });
    env(novel_public(&task, &src))
}
pub async fn novel_export_get(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path((src, tid)): Path<(String, String)>,
) -> Json<Value> {
    if id.site_user.is_empty() {
        return fail(1014, "Not authenticated");
    }
    match st.dl.snapshot(&tid, &id.site_user) {
        Some(t) => env(novel_public(&t, &src)),
        None => fail(1002, "Task not found"),
    }
}
pub async fn novel_export_cancel(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path((_src, tid)): Path<(String, String)>,
) -> Json<Value> {
    if id.site_user.is_empty() {
        return fail(1014, "Not authenticated");
    }
    if st.dl.snapshot(&tid, &id.site_user).is_none() {
        return fail(1002, "Task not found");
    }
    if st.dl.cancel(&tid) {
        st.dl.persist(&st.store);
        env(json!({"status":"cancelled"}))
    } else {
        fail(1002, "Task not found or cannot be cancelled")
    }
}
pub async fn novel_export_file(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path((_src, tid)): Path<(String, String)>,
) -> Response {
    dl_file(State(st), Extension(id), Path((_src, tid))).await
}

static DAILY_CACHE: once_cell::sync::Lazy<dashmap::DashMap<String, Value>> =
    once_cell::sync::Lazy::new(|| dashmap::DashMap::new());
pub async fn v2_daily(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path(src): Path<String>,
) -> Json<Value> {
    if src != "bika" {
        return fail(1002, "该内容源暂不支持每日精选");
    }
    let day = chrono::Utc::now().format("%Y-%m-%d").to_string();
    let key = format!("{src}:{day}");
    if let Some(v) = DAILY_CACHE.get(&key) {
        return env(json!(filter_summaries(&st, &id, &src, arr(Some(&*v)))));
    }
    let disk = st.store.doc("bika_daily.json");
    if s(disk.get("date")) == day {
        let items = arr(disk.get("items"));
        if !items.is_empty() {
            let v = json!(items);
            DAILY_CACHE.insert(key.clone(), v.clone());
            return env(json!(filter_summaries(&st, &id, &src, arr(Some(&v)))));
        }
    }
    let tok = bika_token(&st, &id).await;
    if tok.is_empty() {
        return fail(1002, "登录已过期");
    }
    let mut cats = vec![];
    if let Ok(d) = st
        .bika
        .request(reqwest::Method::GET, "/categories", vec![], None, &tok)
        .await
    {
        cats = arr(d.get("categories"))
            .iter()
            .filter(|x| !x.get("isWeb").and_then(|v| v.as_bool()).unwrap_or(false))
            .map(|x| s(x.get("title")))
            .filter(|x| !x.is_empty())
            .collect::<Vec<_>>();
    }
    let seed = day
        .bytes()
        .fold(0u64, |a, x| a.wrapping_mul(131) + x as u64);
    let sorts = ["dd", "da", "ld", "vd"];
    let mut specs = (0..4)
        .map(|_| (true, String::new(), "dd".to_string(), 1u64))
        .collect::<Vec<_>>();
    for n in 0..2u64 {
        let cat = if cats.is_empty() {
            String::new()
        } else {
            cats[((seed + n * 17) as usize) % cats.len()].clone()
        };
        specs.push((
            false,
            cat,
            sorts[((seed + n * 31) as usize) % sorts.len()].to_string(),
            1 + ((seed + n * 13) % 6),
        ));
    }
    let results = futures::future::join_all(specs.into_iter().map(|(rnd, cat, sort, page)| {
        let st = st.clone();
        let tok = tok.clone();
        async move {
            if rnd {
                st.bika
                    .request(reqwest::Method::GET, "/comics/random", vec![], None, &tok)
                    .await
                    .ok()
                    .map(|d| arr(d.get("comics")))
                    .unwrap_or_default()
            } else {
                let mut q = vec![
                    ("page".to_string(), page.to_string()),
                    ("s".to_string(), sort),
                ];
                if !cat.is_empty() {
                    q.push(("c".to_string(), cat));
                }
                st.bika
                    .request(reqwest::Method::GET, "/comics", q, None, &tok)
                    .await
                    .ok()
                    .map(|d| arr(d.pointer("/comics/docs")))
                    .unwrap_or_default()
            }
        }
    }))
    .await;
    let mut pool = vec![];
    for xs in results {
        pool.extend(xs)
    }
    let mut out = vec![];
    let mut seen = std::collections::HashSet::new();
    for x in pool.iter().filter_map(bika_sum) {
        let id = s(x.get("comic_id"));
        if seen.insert(id) {
            out.push(x)
        }
        if out.len() >= 40 {
            break;
        }
    }
    let v = json!(out);
    DAILY_CACHE.insert(key, v.clone());
    st.store.update("bika_daily.json", json!({}), false, |d| {
        *d = json!({"date":day,"items":v})
    });
    env(json!(filter_summaries(&st, &id, &src, arr(Some(&v)))))
}
pub async fn v2_also_viewed(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path((src, cid)): Path<(String, String)>,
) -> Json<Value> {
    if src == "bika" {
        let tok = bika_token(&st, &id).await;
        match st
            .bika
            .request(
                reqwest::Method::GET,
                &format!("/comics/{cid}/recommendation"),
                vec![],
                None,
                &tok,
            )
            .await
        {
            Ok(d) => {
                let docs = arr(d.get("comics"));
                return env(json!(filter_summaries(
                    &st,
                    &id,
                    &src,
                    docs.iter().filter_map(bika_sum).collect::<Vec<_>>(),
                )));
            }
            Err(e) => return fail(1002, &e),
        }
    }
    match jm_data(
        &st,
        &id,
        "/promote",
        vec![("page".into(), "0".into())],
        true,
    )
    .await
    {
        Ok(v) => {
            let mut out = vec![];
            let mut seen = std::collections::HashSet::from([cid]);
            if let Some(sections) = v.as_array() {
                for sec in sections {
                    for x in arr(sec.get("content")) {
                        if let Some(z) = v2sum(&x, false) {
                            let id = s(z.get("comic_id"));
                            if seen.insert(id) {
                                out.push(z)
                            }
                            if out.len() >= 24 {
                                break;
                            }
                        }
                    }
                    if out.len() >= 24 {
                        break;
                    }
                }
            }
            env(json!(out))
        }
        Err(e) => fail(1002, &e),
    }
}

pub async fn announcement(State(st): State<AppState>) -> Json<Value> {
    let txt = announcement_text(&st);
    let hash = if txt.is_empty() {
        String::new()
    } else {
        use sha2::Digest;
        hex::encode(sha2::Sha256::digest(txt.as_bytes()))
    };
    Json(
        json!({"st":1001,"msg":"ok","announcement":txt,"hash":hash,"data":{"announcement":txt,"hash":hash}}),
    )
}
fn afdian_credentials() -> (String, String) {
    (
        std::env::var("JM_AURA_AFDIAN_USER_ID")
            .unwrap_or_default()
            .trim()
            .to_string(),
        std::env::var("JM_AURA_AFDIAN_TOKEN")
            .unwrap_or_default()
            .trim()
            .to_string(),
    )
}
fn afdian_sign(token: &str, params: &str, ts: i64, user_id: &str) -> String {
    hex::encode(md5::compute(format!("{token}params{params}ts{ts}user_id{user_id}")).0)
}
static AFDIAN_HTTP: once_cell::sync::Lazy<reqwest::Client> = once_cell::sync::Lazy::new(|| {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(12))
        .build()
        .unwrap()
});
async fn afdian_query(
    api: &str,
    user_id: &str,
    token: &str,
    params: String,
) -> Result<Value, String> {
    let ts = now();
    let sign = afdian_sign(token, &params, ts, user_id);
    let body = json!({"user_id":user_id,"params":params,"ts":ts,"sign":sign});
    let resp = AFDIAN_HTTP
        .post(api)
        .header(
            reqwest::header::USER_AGENT,
            "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 Chrome/120 Safari/537.36",
        )
        .json(&body)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("afdian HTTP {}", resp.status()));
    }
    let v: Value = resp.json().await.map_err(|e| e.to_string())?;
    if i(v.get("ec")) != 200 {
        return Err(format!(
            "afdian ec={} em={}",
            i(v.get("ec")),
            s(v.get("em"))
        ));
    }
    Ok(v.get("data").cloned().unwrap_or(json!({})))
}
fn afdian_order_matches(data: &Value, order: &str) -> Option<Value> {
    arr(data.get("list"))
        .into_iter()
        .find(|x| s(x.get("out_trade_no")) == order)
}
async fn afdian_fetch_order(
    user_id: &str,
    token: &str,
    order: &str,
) -> Result<Option<Value>, String> {
    let api = "https://afdian.com/api/open/query-order";
    let mut first_page = None;
    if let Ok(page) = afdian_query(
        api,
        user_id,
        token,
        format!(r#"{{"out_trade_no":"{order}"}}"#),
    )
    .await
    {
        if let Some(x) = afdian_order_matches(&page, order) {
            return Ok(Some(x));
        }
        if !arr(page.get("list")).is_empty() {
            first_page = Some(page);
        }
    }
    for page_no in 1..=20 {
        let page = if page_no == 1 && first_page.is_some() {
            first_page.clone().unwrap()
        } else {
            afdian_query(api, user_id, token, format!(r#"{{"page":{page_no}}}"#)).await?
        };
        if let Some(x) = afdian_order_matches(&page, order) {
            return Ok(Some(x));
        }
        let total_page = i(page.get("total_page"));
        if arr(page.get("list")).is_empty() || (total_page > 0 && page_no >= total_page) {
            break;
        }
    }
    Ok(None)
}
pub(crate) fn afdian_migrate_legacy(st: &AppState) {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| afdian_migrate_legacy_inner(st));
}
fn afdian_migrate_legacy_inner(st: &AppState) {
    let legacy = st.store.doc("afdian.json");
    if !legacy.is_object() {
        return;
    }
    let mut moves = vec![];
    for (user, rec) in obj(&legacy) {
        let order = s(rec.get("order_no"));
        if !user.is_empty() && !order.is_empty() {
            moves.push((user, order, s(rec.get("amount")), i(rec.get("created_at"))));
        }
    }
    if moves.is_empty() {
        return;
    }
    st.store.update(
        "afdian_bindings.json",
        json!({"v":1,"orders":{}}),
        true,
        |d| {
            if !d.is_object() {
                *d = json!({"v":1,"orders":{}});
            }
            let root = d.as_object_mut().unwrap();
            root.insert("v".into(), json!(1));
            if !root.contains_key("orders") {
                root.insert("orders".into(), json!({}));
            }
            let orders = root.get_mut("orders").unwrap().as_object_mut().unwrap();
            for (user, order, amount, at) in moves {
                if orders.contains_key(&order) {
                    continue;
                }
                let mut rec = json!({"u":user,"at":at.max(1)});
                if !amount.is_empty() {
                    rec.as_object_mut()
                        .unwrap()
                        .insert("amt".into(), json!(amount));
                }
                orders.insert(order, rec);
            }
        },
    );
}
fn afdian_binding_of(st: &AppState, user: &str) -> Option<(String, i64, String)> {
    afdian_migrate_legacy(st);
    let doc = st.store.doc("afdian_bindings.json");
    let orders_doc = doc.get("orders").cloned().unwrap_or(json!({}));
    for (order, rec) in obj(&orders_doc) {
        if s(rec.get("u")) == user {
            return Some((order, i(rec.get("at")), s(rec.get("amt"))));
        }
    }
    None
}
fn afdian_order_owner(st: &AppState, order: &str) -> String {
    afdian_migrate_legacy(st);
    s(st.store
        .doc("afdian_bindings.json")
        .pointer(&format!("/orders/{order}/u")))
}
fn afdian_bind(st: &AppState, user: &str, order: &str, amount: &str) {
    st.store.update(
        "afdian_bindings.json",
        json!({"v":1,"orders":{}}),
        true,
        |d| {
            if !d.is_object() {
                *d = json!({"v":1,"orders":{}});
            }
            let root = d.as_object_mut().unwrap();
            root.insert("v".into(), json!(1));
            if !root.contains_key("orders") {
                root.insert("orders".into(), json!({}));
            }
            let orders = root.get_mut("orders").unwrap().as_object_mut().unwrap();
            let old = orders
                .iter()
                .filter_map(|(k, v)| {
                    if s(v.get("u")) == user {
                        Some(k.clone())
                    } else {
                        None
                    }
                })
                .collect::<Vec<_>>();
            for k in old {
                orders.remove(&k);
            }
            let mut rec = json!({"u":user,"at":now()});
            if !amount.is_empty() {
                rec.as_object_mut()
                    .unwrap()
                    .insert("amt".into(), json!(amount));
            }
            orders.insert(order.into(), rec);
        },
    );
}
fn afdian_bound(st: &AppState, u: &str) -> bool {
    !u.is_empty() && afdian_binding_of(st, u).is_some()
}
pub async fn afdian_binding_get(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
) -> Json<Value> {
    if id.site_user.is_empty() {
        return fail(1014, "Not authenticated");
    }
    let (user_id, token) = afdian_credentials();
    let configured = !user_id.is_empty() && !token.is_empty();
    let mut out = json!({"configured":configured,"donor":false});
    if let Some((order, at, amount)) = afdian_binding_of(&st, &id.site_user) {
        out.as_object_mut()
            .unwrap()
            .insert("donor".into(), json!(true));
        out.as_object_mut()
            .unwrap()
            .insert("order_no".into(), json!(order));
        out.as_object_mut()
            .unwrap()
            .insert("bound_at".into(), json!(at));
        if !amount.is_empty() {
            out.as_object_mut()
                .unwrap()
                .insert("amount".into(), json!(amount));
        }
    }
    env(out)
}
static AFDIAN_BIND_ATTEMPTS: once_cell::sync::Lazy<dashmap::DashMap<String, i64>> =
    once_cell::sync::Lazy::new(|| dashmap::DashMap::new());
pub async fn afdian_binding_post(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Json(body): Json<Value>,
) -> Json<Value> {
    if id.site_user.is_empty() {
        return fail(1014, "Not authenticated");
    }
    let order = s(body.get("order_no")).trim().to_string();
    if order.len() < 8 || order.len() > 64 || !order.bytes().all(|x| x.is_ascii_digit()) {
        return fail(1002, "订单号格式不正确，请填写纯数字的订单号");
    }
    let owner = afdian_order_owner(&st, &order);
    if !owner.is_empty() && owner != id.site_user {
        return fail(1002, "该订单号已被其他账号绑定");
    }
    let (user_id, token) = afdian_credentials();
    if user_id.is_empty() || token.is_empty() {
        return fail(1002, "本站尚未配置爱发电校验凭证，请联系管理员");
    }
    let t = now();
    if let Some(last) = AFDIAN_BIND_ATTEMPTS.get(&id.site_user).map(|x| *x) {
        let left = last + 20 - t;
        if left > 0 {
            return fail(1002, &format!("操作过于频繁，请 {left} 秒后再试"));
        }
    }
    AFDIAN_BIND_ATTEMPTS.insert(id.site_user.clone(), t);
    let found = match afdian_fetch_order(&user_id, &token, &order).await {
        Ok(x) => x,
        Err(_) => return fail(1002, "爱发电校验失败，请稍后重试"),
    };
    let Some(rec) = found else {
        return fail(
            1002,
            "未查询到该订单，请核对订单号（爱发电「我的」→「订单」）",
        );
    };
    if i(rec.get("status")) != 2 {
        return fail(1002, "该订单尚未支付成功，暂不能用于绑定");
    }
    let amount = s(rec.get("total_amount"));
    afdian_bind(&st, &id.site_user, &order, &amount);
    env(json!({"donor":true,"order_no":order,"bound_at":now(),"amount":amount}))
}
static AFDIAN_SPONSOR_CACHE: once_cell::sync::Lazy<dashmap::DashMap<i64, (i64, Value)>> =
    once_cell::sync::Lazy::new(|| dashmap::DashMap::new());
pub async fn afdian_sponsors(
    State(_): State<AppState>,
    Query(q): Query<HashMap<String, String>>,
) -> Json<Value> {
    let page = qv(&q, "page", "1").parse::<i64>().unwrap_or(1).max(1);
    let (user_id, token) = afdian_credentials();
    let configured = !user_id.is_empty() && !token.is_empty();
    let mut payload = json!({"configured":configured,"sponsors":[],"total_count":0,"page":page});
    if !configured {
        return env(payload);
    }
    if let Some((exp, cached)) = AFDIAN_SPONSOR_CACHE.get(&page).map(|x| x.clone()) {
        if exp > now() {
            return Json(ok(cached));
        }
    }
    let data = match afdian_query(
        "https://afdian.com/api/open/query-sponsor",
        &user_id,
        &token,
        format!(r#"{{"page":{page}}}"#),
    )
    .await
    {
        Ok(x) => x,
        Err(_) => {
            payload
                .as_object_mut()
                .unwrap()
                .insert("configured".into(), json!(false));
            return env(payload);
        }
    };
    let mut sponsors = arr(data.get("list"))
        .iter()
        .map(|x| {
            let name0 = s(x.pointer("/user/name"));
            json!({"name":if name0.is_empty(){"匿名赞助者".into()}else{name0},"avatar":s(x.pointer("/user/avatar")),"all_sum_amount":s(x.get("all_sum_amount")),"last_pay_time":i(x.get("last_pay_time")),"plan_name":s(x.pointer("/current_plan/name"))})
        })
        .collect::<Vec<_>>();
    sponsors.sort_by_key(|x| -i(x.get("last_pay_time")));
    payload
        .as_object_mut()
        .unwrap()
        .insert("sponsors".into(), json!(sponsors));
    payload
        .as_object_mut()
        .unwrap()
        .insert("total_count".into(), json!(i(data.get("total_count"))));
    AFDIAN_SPONSOR_CACHE.insert(page, (now() + 600, payload.clone()));
    env(payload)
}

const NTR_BASE_WORDS: &[&str] = &[
    "ntr",
    "有牛",
    "牛头人",
    "寝取",
    "寝盗",
    "ネトラレ",
    "ネトリ",
    "netora",
    "netori",
    "人妻",
    "少妇",
    "未亡人",
    "娇妻",
    "老婆",
    "ntr妻",
    "寝取妻",
    "cheating wife",
    "hitozuma",
    "出軌",
    "出轨",
    "外遇",
    "不倫",
    "浮気",
    "夫目前犯",
    "cuckold",
    "横刀夺爱",
    "略夺爱",
    "bss",
    "嫖娼",
    "嫖客",
    "娼妓",
    "妓女",
    "援交",
    "卖淫",
    "賣淫",
    "卖春",
    "買春",
    "买春",
    "滥交",
    "荡妇",
    "gangbang",
    "gang bang",
    "promiscuous",
    "强奸",
    "強姦",
    "轮奸",
    "輪姦",
    "迷奸",
    "睡奸",
    "强制",
    "强迫",
    "レイプ",
    "胁迫",
    "blackmail",
    "哥布林",
    "ゴブリン",
    "goblin",
    "オーク",
    "兽人",
    "獸人",
    "触手",
    "异种姦",
    "異種姦",
    "异种奸",
    "凌辱",
    "陵辱",
    "强暴",
    "強暴",
    "肉便器",
    "苗床",
    "托卵",
    "种付け",
    "孕ませ",
    "催眠",
    "洗脑",
    "洗腦",
    "調教",
    "调教",
    "堕落",
    "恶堕",
    "快楽堕",
    "mindbreak",
    "精神操作",
];
fn ntr_expanded_words() -> &'static Vec<String> {
    static EXPANDED: once_cell::sync::Lazy<Vec<String>> = once_cell::sync::Lazy::new(|| {
        let mut out = Vec::new();
        for word in NTR_BASE_WORDS {
            for variant in crate::s2t::word_variants(word) {
                let variant = variant.to_lowercase();
                if !out.contains(&variant) {
                    out.push(variant);
                }
            }
        }
        out
    });
    &EXPANDED
}
fn mask_words(rule: &Value) -> Vec<String> {
    let mut w = arr(rule.get("words"))
        .iter()
        .flat_map(|x| crate::s2t::word_variants(&s(Some(x))))
        .map(|x| x.to_lowercase())
        .filter(|x| !x.is_empty())
        .collect::<Vec<_>>();
    if rule
        .pointer("/presets/ntr")
        .and_then(|x| x.as_bool())
        .unwrap_or(false)
    {
        w.extend(ntr_expanded_words().iter().cloned());
    }
    w.sort();
    w.dedup();
    w
}
fn mask_compact(input: &str) -> String {
    input
        .chars()
        .filter(|c| {
            !matches!(
                c,
                ' ' | '\t' | '\n' | '\r' | '\u{3000}' | ',' | '，' | '、' | '·' | '・' | '／' | '/'
            )
        })
        .flat_map(char::to_lowercase)
        .collect()
}
fn hit_mask(rule: &Value, parts: &[String]) -> Option<String> {
    let id = parts.first().cloned().unwrap_or_default().to_lowercase();
    if arr(rule.get("auto"))
        .iter()
        .any(|x| s(Some(x)).eq_ignore_ascii_case(&id))
    {
        return Some("auto".into());
    }
    let text = parts.join("\n").to_lowercase();
    let words = mask_words(rule);
    for w in &words {
        if !w.is_empty() && text.contains(w) {
            return Some(w.clone());
        }
    }
    let author = mask_compact(parts.get(2).map(String::as_str).unwrap_or(""));
    if !author.is_empty() {
        for w in &words {
            let compact = mask_compact(w);
            if !compact.is_empty() && author.contains(&compact) {
                return Some(w.clone());
            }
        }
    }
    None
}
fn rule_active(rule: &Value) -> bool {
    !arr(rule.get("words")).is_empty()
        || !arr(rule.get("auto")).is_empty()
        || rule
            .pointer("/presets/ntr")
            .and_then(|x| x.as_bool())
            .unwrap_or(false)
}
fn sanitize_comment_text(input: &str) -> String {
    static BR: once_cell::sync::Lazy<regex::Regex> =
        once_cell::sync::Lazy::new(|| regex::Regex::new(r"(?i)<br\s*/?>").unwrap());
    static TAG: once_cell::sync::Lazy<regex::Regex> =
        once_cell::sync::Lazy::new(|| regex::Regex::new(r"(?is)<[^>]*>").unwrap());
    static GAP: once_cell::sync::Lazy<regex::Regex> =
        once_cell::sync::Lazy::new(|| regex::Regex::new(r"\n{3,}").unwrap());
    let x = BR.replace_all(input, "\n");
    let x = TAG.replace_all(&x, "");
    let x = html_escape::decode_html_entities(&x).replace("\r\n", "\n");
    let x = GAP.replace_all(&x, "\n\n");
    x.trim().to_string()
}
fn decode_comment_base64(input: &str) -> String {
    static B64: once_cell::sync::Lazy<regex::Regex> =
        once_cell::sync::Lazy::new(|| regex::Regex::new(r"^[A-Za-z0-9+/]+={0,2}$").unwrap());
    let t = input.trim();
    if t.len() < 4 || t.len() % 4 != 0 || !B64.is_match(t) {
        return input.into();
    }
    let Ok(raw) = general_purpose::STANDARD.decode(t) else {
        return input.into();
    };
    let Ok(text) = String::from_utf8(raw) else {
        return input.into();
    };
    if text.is_empty()
        || text
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\r' | '\n' | '\t'))
    {
        input.into()
    } else {
        text
    }
}
fn sanitize_comment_node(v: &Value, in_reply: bool) -> Value {
    match v {
        Value::Object(m) => {
            let mut out = serde_json::Map::new();
            for (k, x) in m {
                if k == "content" {
                    if let Some(text) = x.as_str() {
                        let mut clean = sanitize_comment_text(text);
                        if in_reply {
                            clean = decode_comment_base64(&clean)
                        }
                        out.insert(k.clone(), json!(clean));
                        continue;
                    }
                }
                if k == "replys" {
                    out.insert(k.clone(), sanitize_comment_node(x, true));
                    continue;
                }
                out.insert(k.clone(), sanitize_comment_node(x, in_reply));
            }
            Value::Object(out)
        }
        Value::Array(a) => Value::Array(
            a.iter()
                .map(|x| sanitize_comment_node(x, in_reply))
                .collect(),
        ),
        _ => v.clone(),
    }
}
fn sanitize_comments(v: Value) -> Value {
    sanitize_comment_node(&v, false)
}
fn filter_summaries(st: &AppState, id: &Identity, src: &str, items: Vec<Value>) -> Vec<Value> {
    let rule = filter_rule(&st.store, &id.user, src);
    if !rule_active(&rule) {
        return items;
    }
    items
        .into_iter()
        .filter(|x| {
            hit_mask(
                &rule,
                &[
                    s(x.get("comic_id").or(x.get("novel_id"))),
                    s(x.get("title")),
                    s(x.get("author")),
                    arr(x.get("tags"))
                        .iter()
                        .map(|y| s(Some(y)))
                        .collect::<Vec<_>>()
                        .join(" "),
                    s(x.get("category")),
                ],
            )
            .is_none()
        })
        .collect()
}
fn collect_comment_texts(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::Object(m) => {
            if let Some(x) = m.get("content").and_then(|x| x.as_str()) {
                let x = x.trim();
                if !x.is_empty() {
                    out.push(x.to_string());
                }
            }
            for x in m.values() {
                collect_comment_texts(x, out);
            }
        }
        Value::Array(a) => {
            for x in a {
                collect_comment_texts(x, out);
            }
        }
        _ => {}
    }
}
fn hit_mask_text(rule: &Value, text: &str) -> Option<String> {
    let text = text.to_lowercase();
    for w in mask_words(rule) {
        if !w.is_empty() && text.contains(&w) {
            return Some(w);
        }
    }
    None
}
async fn comment_texts_for_comic(
    st: &AppState,
    id: &Identity,
    src: &str,
    cid: &str,
) -> Vec<String> {
    static COMMENT_TEXT_CACHE: once_cell::sync::Lazy<moka::sync::Cache<String, Arc<Vec<String>>>> =
        once_cell::sync::Lazy::new(|| {
            moka::sync::Cache::builder()
                .max_capacity(2000)
                .time_to_live(std::time::Duration::from_secs(300))
                .build()
        });
    let cache_key = format!("{src}:{cid}");
    if let Some(v) = COMMENT_TEXT_CACHE.get(&cache_key) {
        return (*v).clone();
    }
    let v = if src == "bika" {
        let tok = bika_token(st, id).await;
        st.bika
            .request(
                reqwest::Method::GET,
                &format!("/comics/{cid}/comments"),
                vec![("page".into(), "1".into())],
                None,
                &tok,
            )
            .await
            .ok()
    } else {
        jm_data(
            st,
            id,
            "/forum",
            vec![
                ("mode".into(), "manhua".into()),
                ("aid".into(), cid.into()),
                ("page".into(), "1".into()),
            ],
            false,
        )
        .await
        .ok()
        .map(sanitize_comments)
    };
    let mut out = vec![];
    if let Some(v) = v {
        collect_comment_texts(&v, &mut out);
    }
    let out = out
        .into_iter()
        .map(|x| sanitize_comment_text(&x))
        .filter(|x| !x.is_empty())
        .collect::<Vec<_>>();
    COMMENT_TEXT_CACHE.insert(cache_key, Arc::new(out.clone()));
    out
}
fn filter_add_auto(st: &Store, user: &str, src: &str, comic_id: &str) {
    if comic_id.trim().is_empty() {
        return;
    }
    st.update("filters.json", json!({"v":1,"users":{}}), false, |d| {
        let root = d.as_object_mut().unwrap();
        if !root.contains_key("users") {
            root.insert("users".into(), json!({}));
        }
        let users = root.get_mut("users").unwrap().as_object_mut().unwrap();
        if !users.contains_key(user) {
            users.insert(user.into(), json!({}));
        }
        let bucket = users.get_mut(user).unwrap().as_object_mut().unwrap();
        let mut rule = bucket
            .get(src)
            .cloned()
            .unwrap_or(json!({"words":[],"presets":{"ntr":false},"auto":[]}));
        let mut auto = arr(rule.get("auto"))
            .iter()
            .map(|x| s(Some(x)))
            .collect::<Vec<_>>();
        if !auto.iter().any(|x| x.eq_ignore_ascii_case(comic_id)) {
            auto.push(comic_id.to_string());
            auto.truncate(2000);
            rule.as_object_mut()
                .unwrap()
                .insert("auto".into(), json!(auto));
            bucket.insert(src.into(), rule);
        }
    });
}
async fn mark_detail(st: &AppState, id: &Identity, src: &str, mut detail: Value) -> Value {
    let rule = filter_rule(&st.store, &id.user, src);
    if !rule_active(&rule) {
        return detail;
    }
    if let Some(w) = hit_mask(
        &rule,
        &[
            s(detail.get("comic_id").or(detail.get("novel_id"))),
            s(detail.get("title")),
            s(detail.get("author")),
            arr(detail.get("tags"))
                .iter()
                .map(|y| s(Some(y)))
                .collect::<Vec<_>>()
                .join(" "),
            s(detail.get("category")),
        ],
    ) {
        if let Some(m) = detail.as_object_mut() {
            m.insert("masked".into(), json!(true));
            m.insert("masked_reason".into(), json!(w));
        }
        return detail;
    }
    let cid = s(detail.get("comic_id"));
    if cid.is_empty() {
        return detail;
    }
    let texts = comment_texts_for_comic(st, id, src, &cid).await;
    let mut hits = 0usize;
    let mut first = String::new();
    for text in texts {
        if let Some(w) = hit_mask_text(&rule, &text) {
            hits += 1;
            if first.is_empty() {
                first = w;
            }
        }
    }
    if hits > 0 {
        let mut reason = format!("评论命中 {hits} 条：{first}");
        if hits >= 3 {
            reason.push_str("（已加入黑名单）");
            filter_add_auto(&st.store, &id.user, src, &cid);
        }
        if let Some(m) = detail.as_object_mut() {
            m.insert("masked".into(), json!(true));
            m.insert("masked_reason".into(), json!(reason));
        }
    }
    detail
}
fn mask_legacy_value(v: Value, rule: &Value) -> Value {
    match v {
        Value::Array(a) => Value::Array(
            a.into_iter()
                .map(|x| mask_legacy_value(x, rule))
                .filter(|x| {
                    if let Some(m) = x.as_object() {
                        let looks = m.contains_key("name")
                            && (m.contains_key("id") || m.contains_key("album_id"));
                        if looks {
                            hit_mask(
                                rule,
                                &[
                                    s(m.get("id").or(m.get("album_id"))),
                                    s(m.get("name").or(m.get("title"))),
                                    author(m.get("author")),
                                    tags(m.get("tags")).join(" "),
                                    cat_title(m.get("category")),
                                ],
                            )
                            .is_none()
                        } else {
                            true
                        }
                    } else {
                        true
                    }
                })
                .collect(),
        ),
        Value::Object(m) => {
            let mut out = serde_json::Map::new();
            for (k, x) in m {
                out.insert(k, mask_legacy_value(x, rule));
            }
            Value::Object(out)
        }
        x => x,
    }
}

fn env_flag(key: &str) -> bool {
    matches!(
        std::env::var(key)
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str(),
        "1" | "true" | "on" | "yes"
    )
}
fn mcp_require_auth() -> bool {
    env_flag("JM_AURA_MCP_REQUIRE_AUTH")
}
fn mcp_sponsor_only() -> bool {
    env_flag("JM_AURA_MCP_SPONSOR_ONLY")
}
fn mcp_write_enabled() -> bool {
    env_flag("JM_AURA_MCP_WRITE")
}
fn mcp_tools() -> Value {
    let all = json!([
     {"name":"search_comics","label":"搜索漫画","auth_required":false,"write":false},{"name":"get_comic","label":"漫画详情","auth_required":false,"write":false},{"name":"get_chapter_pages","label":"章节页表","auth_required":false,"write":false},{"name":"get_chapter_page_image","label":"取章节图","auth_required":false,"write":false},{"name":"get_comments","label":"评论区","auth_required":false,"write":false},{"name":"get_leaderboard","label":"排行榜","auth_required":false,"write":false},{"name":"get_random","label":"随机漫画","auth_required":false,"write":false},{"name":"get_my_favorites","label":"我的收藏","auth_required":true,"write":false},{"name":"get_my_history","label":"阅读历史","auth_required":true,"write":false},{"name":"search_novels","label":"搜索小说","auth_required":false,"write":false},{"name":"get_novel","label":"小说详情","auth_required":false,"write":false},{"name":"get_novel_chapter","label":"读小说章","auth_required":false,"write":false},{"name":"get_my_novel_favorites","label":"小说收藏","auth_required":true,"write":false},{"name":"get_novel_comments","label":"小说评论","auth_required":false,"write":false},{"name":"get_novel_list","label":"小说列表","auth_required":false,"write":false},{"name":"get_random_novels","label":"随机小说","auth_required":false,"write":false},{"name":"post_novel_comment","label":"发小说评论","auth_required":true,"write":true},{"name":"post_comment","label":"发评论","auth_required":true,"write":true}
    ]);
    json!(all
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(
            |x| !x.get("write").and_then(|v| v.as_bool()).unwrap_or(false) || mcp_write_enabled()
        )
        .collect::<Vec<_>>())
}
fn mcp_schema(props: Value, required: Vec<&str>) -> Value {
    json!({"type":"object","properties":props,"required":required})
}
fn mcp_list_schema() -> Value {
    let arr=mcp_tools().as_array().cloned().unwrap_or_default().into_iter().map(|t|{let n=s(t.get("name"));let schema=match n.as_str(){"search_comics"=>mcp_schema(json!({"query":{"type":"string"},"page":{"type":"integer"},"source":{"type":"string"}}),vec!["query"]),"get_comic"=>mcp_schema(json!({"comic_id":{"type":"string"},"source":{"type":"string"}}),vec!["comic_id"]),"get_chapter_pages"=>mcp_schema(json!({"chapter_id":{"type":"string"},"source":{"type":"string"}}),vec!["chapter_id"]),"get_chapter_page_image"=>mcp_schema(json!({"chapter_id":{"type":"string"},"page":{"type":"integer"},"source":{"type":"string"}}),vec!["chapter_id","page"]),"get_comments"=>mcp_schema(json!({"comic_id":{"type":"string"},"page":{"type":"integer"},"source":{"type":"string"}}),vec!["comic_id"]),"get_leaderboard"=>mcp_schema(json!({"category":{"type":"string"},"sort":{"type":"string"},"page":{"type":"integer"},"source":{"type":"string"}}),vec![]),"get_random"=>mcp_schema(json!({"source":{"type":"string"}}),vec![]),"get_my_favorites"=>mcp_schema(json!({"page":{"type":"integer"},"source":{"type":"string"}}),vec![]),"get_my_history"=>mcp_schema(json!({"limit":{"type":"integer"}}),vec![]),"search_novels"=>mcp_schema(json!({"query":{"type":"string"},"page":{"type":"integer"}}),vec!["query"]),"get_novel"=>mcp_schema(json!({"novel_id":{"type":"string"}}),vec!["novel_id"]),"get_novel_chapter"=>mcp_schema(json!({"chapter_id":{"type":"string"},"lang":{"type":"string"}}),vec!["chapter_id"]),"get_my_novel_favorites"=>mcp_schema(json!({"page":{"type":"integer"}}),vec![]),"get_novel_comments"=>mcp_schema(json!({"novel_id":{"type":"string"},"page":{"type":"integer"}}),vec!["novel_id"]),"get_novel_list"=>mcp_schema(json!({"page":{"type":"integer"}}),vec![]),"get_random_novels"=>mcp_schema(json!({}),vec![]),_=>mcp_schema(json!({"content":{"type":"string"},"comic_id":{"type":"string"},"novel_id":{"type":"string"}}),vec!["content"])};json!({"name":n,"description":s(t.get("label")),"inputSchema":schema})}).collect::<Vec<_>>();
    json!(arr)
}
fn mcp_text(v: Value) -> Value {
    json!({"content":[{"type":"text","text":serde_json::to_string(&v).unwrap_or_else(|_|"{}".into())}]})
}
fn mcp_err(msg: &str) -> Value {
    json!({"isError":true,"content":[{"type":"text","text":msg}]})
}
fn rpc_result(id: Value, result: Value) -> Value {
    json!({"jsonrpc":"2.0","id":id,"result":result})
}
fn rpc_error(id: Value, code: i64, msg: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":msg}})
}
fn sniff_image(b: &[u8], fallback: &str) -> String {
    if b.starts_with(&[0xff, 0xd8, 0xff]) {
        "image/jpeg".into()
    } else if b.starts_with(b"\x89PNG") {
        "image/png".into()
    } else if b.starts_with(b"GIF8") {
        "image/gif".into()
    } else if b.len() > 12 && b.starts_with(b"RIFF") && &b[8..12] == b"WEBP" {
        "image/webp".into()
    } else if fallback.is_empty() {
        "image/jpeg".into()
    } else {
        fallback.into()
    }
}
async fn mcp_page_image(
    st: &AppState,
    id: &Identity,
    src: &str,
    chapter: &str,
    page: usize,
    width: u32,
) -> Result<(Bytes, String), String> {
    if page == 0 {
        return Err("page 必须从 1 开始".into());
    }
    let x = v2_chapter_data(st, id, src, chapter).await.0;
    if x.get("st").and_then(|v| v.as_i64()) != Some(1001) {
        return Err(s(x.get("msg")));
    }
    let d = x.get("data").cloned().unwrap_or(json!({}));
    let (mut data, mut ct) = if src == "bika" {
        let imgs = arr(d.get("images"));
        if page > imgs.len() {
            return Err(format!("页码超出范围：本章共 {} 页", imgs.len()));
        }
        let mut target = s(imgs[page - 1].get("url"));
        if target.is_empty() {
            return Err("章节缺少图片地址".into());
        }
        if target.starts_with("/api/image-proxy") {
            if let Ok(u) = url::Url::parse(&format!("http://local{target}")) {
                if let Some((_, raw)) = u.query_pairs().find(|(k, _)| k == "url") {
                    target = raw.to_string()
                }
            }
        }
        let raw = fetch_jm_image(st, &target).await?;
        (raw.0.clone(), raw.1.clone())
    } else {
        let rawmeta = d.get("raw").cloned().unwrap_or(json!({}));
        let names = arr(rawmeta.get("images"))
            .iter()
            .map(|x| s(Some(x)))
            .collect::<Vec<_>>();
        if page > names.len() {
            return Err(format!("页码超出范围：本章共 {} 页", names.len()));
        }
        let name = names[page - 1].clone();
        let photo = if s(rawmeta.get("photo_id")).is_empty() {
            chapter.to_string()
        } else {
            s(rawmeta.get("photo_id"))
        };
        if name.is_empty() || photo.is_empty() {
            return Err("章节缺少图片标识".into());
        }
        let dom = s(rawmeta.get("data_original_domain"));
        let host = if dom.starts_with("cdn") {
            dom.as_str()
        } else {
            IMAGE_DOMAINS[0]
        };
        let url = format!("https://{host}/media/photos/{photo}/{name}");
        let raw = fetch_jm_image(st, &url).await?;
        let eps = photo.parse::<i64>().unwrap_or(0);
        let sid = s(rawmeta.get("scramble_id"))
            .parse::<i64>()
            .unwrap_or(220980);
        let pic = name.split('.').next().unwrap_or(&name);
        let num = crate::img::segnum(eps, sid, pic);
        if sid > 0 && num > 1 && !name.to_lowercase().ends_with(".gif") {
            let key = format!("dsc:{sid}:{photo}:{name}");
            let input = raw.0.clone();
            if let Ok(v) = st
                .img
                .transform(key, &input, move |b| {
                    crate::img::descramble(b, num, false, 90)
                })
                .await
            {
                (v.0.clone(), v.1.clone())
            } else {
                (raw.0.clone(), raw.1.clone())
            }
        } else {
            (raw.0.clone(), raw.1.clone())
        }
    };
    if crate::img::dimensions(&data)
        .map(|(sw, _)| sw > width + 16)
        .unwrap_or(false)
    {
        let key = format!("mcp:{src}:{chapter}:{page}:{width}");
        let input = data.clone();
        if let Ok(v) = st
            .img
            .transform(key, &input, move |b| crate::img::thumb(b, width))
            .await
        {
            data = v.0.clone();
            ct = v.1.clone()
        }
    }
    ct = sniff_image(&data, &ct);
    Ok((data, ct))
}
fn mcp_audit(st: &AppState, line: &str) {
    static MU: once_cell::sync::Lazy<std::sync::Mutex<()>> =
        once_cell::sync::Lazy::new(|| std::sync::Mutex::new(()));
    let _g = MU.lock().unwrap_or_else(|e| e.into_inner());
    let path = st.store.path("mcp_audit.log");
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
fn mcp_comment_rate_allow(user: &str) -> bool {
    static MCP_COMMENT_RATE: once_cell::sync::Lazy<dashmap::DashMap<String, Vec<i64>>> =
        once_cell::sync::Lazy::new(dashmap::DashMap::new);
    if MCP_COMMENT_RATE.len() >= 4096 {
        MCP_COMMENT_RATE.clear();
    }
    let cutoff = now() - 600;
    let mut hits = MCP_COMMENT_RATE.entry(format!("user:{user}")).or_default();
    hits.retain(|x| *x > cutoff);
    if hits.len() >= 3 {
        return false;
    }
    hits.push(now());
    true
}
async fn mcp_exec(
    st: &AppState,
    id: &Identity,
    name: &str,
    args: &Value,
    ip: &str,
) -> Result<Value, String> {
    let src = s(args.get("source"));
    let src: String = if src == "bika" {
        "bika".into()
    } else {
        "jm".into()
    };
    match name {
        "search_comics" => {
            let mut q = vec![
                ("main_tag".into(), "0".into()),
                ("search_query".into(), s(args.get("query"))),
                ("o".into(), "mr".into()),
            ];
            if i(args.get("page")) > 1 {
                q.push(("page".into(), i(args.get("page")).to_string()))
            };
            if src == "bika" {
                let body = json!({"sort":"dd","keyword":s(args.get("query")),"categories":[]});
                let d = st
                    .bika
                    .request(
                        reqwest::Method::POST,
                        "/comics/advanced-search",
                        vec![("page".into(), i(args.get("page")).max(1).to_string())],
                        Some(body),
                        &bika_token(st, id).await,
                    )
                    .await?;
                Ok(
                    json!({"items":arr(d.pointer("/comics/docs")).iter().filter_map(bika_sum).collect::<Vec<_>>()}),
                )
            } else {
                let ck = st.store.read_cookies(&id.user);
                let b = st.jm.get("/search", q, ck, true).await?;
                let v = parsev(&b)?;
                Ok(json!({"items":v2list(&v,true)}))
            }
        }
        "get_comic" => {
            let x = v2_comic_data(&st, &id, &src, &s(args.get("comic_id")))
                .await
                .0;
            Ok(x.get("data").cloned().unwrap_or(json!({})))
        }
        "get_chapter_pages" => {
            let x = v2_chapter_data(&st, &id, &src, &s(args.get("chapter_id")))
                .await
                .0;
            Ok(x.get("data").cloned().unwrap_or(json!({})))
        }
        "get_comments" => {
            let x = v2_comments(
                State(st.clone()),
                Extension(id.clone()),
                Path((src.clone(), s(args.get("comic_id")))),
                Query(HashMap::from([(
                    String::from("page"),
                    i(args.get("page")).max(1).to_string(),
                )])),
            )
            .await
            .0;
            Ok(x.get("data").cloned().unwrap_or(json!({})))
        }
        "get_leaderboard" => {
            let cat = s(args.get("category"));
            let cat = if cat.is_empty() { "0".into() } else { cat };
            let sort = s(args.get("sort"));
            let sort = if sort.is_empty() { "mr".into() } else { sort };
            let page = i(args.get("page")).max(1).to_string();
            if src == "bika" {
                let d = st
                    .bika
                    .request(
                        reqwest::Method::GET,
                        "/comics/leaderboard",
                        vec![("tt".into(), "H24".into()), ("ct".into(), "VC".into())],
                        None,
                        &bika_token(st, id).await,
                    )
                    .await?;
                Ok(arr(d.get("comics"))
                    .iter()
                    .filter_map(bika_sum)
                    .collect::<Vec<_>>()
                    .into())
            } else {
                let v = jm_data(
                    st,
                    id,
                    "/categories/filter",
                    vec![("page".into(), page), ("o".into(), sort), ("c".into(), cat)],
                    true,
                )
                .await?;
                Ok(json!(filter_summaries(st, id, &src, v2list(&v, false))))
            }
        }
        "get_random" => {
            let x = v2_random(State(st.clone()), Extension(id.clone()), Path(src))
                .await
                .0;
            Ok(x.get("data").cloned().unwrap_or(json!([])))
        }
        "get_my_favorites" => {
            if id.site_user.is_empty() {
                return Err("需要登录".into());
            }
            let x = v2_favorites(
                State(st.clone()),
                Extension(id.clone()),
                Path(src),
                Query(HashMap::from([(
                    String::from("page"),
                    i(args.get("page")).max(1).to_string(),
                )])),
            )
            .await
            .0;
            Ok(x.get("data").cloned().unwrap_or(json!({})))
        }
        "get_my_history" => {
            if id.site_user.is_empty() {
                return Err("需要登录".into());
            }
            let x = aura_history_get(
                State(st.clone()),
                Extension(id.clone()),
                Query(HashMap::from([(
                    String::from("limit"),
                    i(args.get("limit")).max(20).to_string(),
                )])),
            )
            .await
            .0;
            Ok(x.get("data").cloned().unwrap_or(json!([])))
        }
        "search_novels" => {
            let v = jm_data(
                st,
                id,
                "/search_novels",
                vec![
                    ("search_query".into(), s(args.get("query"))),
                    ("page".into(), i(args.get("page")).max(1).to_string()),
                    ("o".into(), "mr".into()),
                ],
                true,
            )
            .await?;
            Ok(
                json!({"list":novel_list_out(&v),"total":i(v.get("total")),"redirect_aid":s(v.get("redirect_aid"))}),
            )
        }
        "get_novel" => {
            let x = v2_novel(
                State(st.clone()),
                Extension(id.clone()),
                Path(("jm".into(), s(args.get("novel_id")))),
            )
            .await
            .0;
            Ok(x.get("data").cloned().unwrap_or(json!({})))
        }
        "get_novel_chapter" => {
            let x = v2_novel_chapter(
                State(st.clone()),
                Extension(id.clone()),
                Path(("jm".into(), s(args.get("chapter_id")))),
                Query(HashMap::from([(String::from("lang"), s(args.get("lang")))])),
            )
            .await
            .0;
            Ok(x.get("data").cloned().unwrap_or(json!({})))
        }
        "get_my_novel_favorites" => {
            if id.site_user.is_empty() {
                return Err("需要登录".into());
            }
            let x = v2_novel_favorites(
                State(st.clone()),
                Extension(id.clone()),
                Path("jm".into()),
                Query(HashMap::from([(
                    String::from("page"),
                    i(args.get("page")).max(1).to_string(),
                )])),
            )
            .await
            .0;
            Ok(x.get("data").cloned().unwrap_or(json!({})))
        }
        "get_novel_comments" => {
            let x = v2_novel_comments(
                State(st.clone()),
                Extension(id.clone()),
                Path(("jm".into(), s(args.get("novel_id")))),
                Query(HashMap::from([(
                    String::from("page"),
                    i(args.get("page")).max(1).to_string(),
                )])),
            )
            .await
            .0;
            Ok(x.get("data").cloned().unwrap_or(json!({})))
        }
        "get_novel_list" => {
            let v = jm_data(
                st,
                id,
                "/novels",
                vec![
                    ("page".into(), i(args.get("page")).max(1).to_string()),
                    ("o".into(), "mr".into()),
                ],
                true,
            )
            .await?;
            Ok(json!({"list":novel_list_out(&v),"total":i(v.get("total"))}))
        }
        "get_random_novels" => {
            let v = jm_data(
                st,
                id,
                "/novels",
                vec![
                    ("page".into(), ((now() % 20) + 1).to_string()),
                    ("o".into(), "mr".into()),
                ],
                true,
            )
            .await?;
            Ok(json!({"list":novel_list_out(&v),"total":i(v.get("total"))}))
        }
        "get_chapter_page_image" => {
            static MCP_IMAGE_RATE: once_cell::sync::Lazy<dashmap::DashMap<String, Vec<i64>>> =
                once_cell::sync::Lazy::new(dashmap::DashMap::new);
            if MCP_IMAGE_RATE.len() >= 4096 {
                MCP_IMAGE_RATE.clear();
            }
            let cutoff = now() - 60;
            let mut hits = MCP_IMAGE_RATE.entry(format!("img:{ip}")).or_default();
            hits.retain(|x| *x > cutoff);
            if hits.len() >= 30 {
                return Err("Rate limit exceeded".into());
            }
            hits.push(now());
            drop(hits);
            let page = i(args.get("page")).max(0) as usize;
            let w0 = i(args.get("width"));
            let width = (if w0 <= 0 { 720 } else { w0 }).clamp(320, 1200) as u32;
            let (data, mime) =
                mcp_page_image(st, id, &src, &s(args.get("chapter_id")), page, width).await?;
            Ok(
                json!({"_mcp_image":general_purpose::STANDARD.encode(&data),"mime":mime,"meta":{"source":src,"chapter_id":s(args.get("chapter_id")),"page":page,"width":width,"bytes":data.len()}}),
            )
        }
        "post_comment" => {
            if !mcp_write_enabled() {
                return Err("写操作未启用".into());
            }
            if id.site_user.is_empty() {
                return Err("需要登录".into());
            }
            let target = s(args.get("comic_id"));
            let content = s(args.get("content")).trim().to_string();
            let chars = content.chars().count();
            if target.is_empty() || content.is_empty() {
                return Err("comic_id 与 content 都不能为空".into());
            }
            if chars > 500 {
                return Err(format!("评论过长（{chars} 字），上限 500 字"));
            }
            if !mcp_comment_rate_allow(&id.site_user) {
                return Err("Rate limit exceeded".into());
            }
            let reply = s(args.get("reply_to"));
            let x = v2_send_comment(
                State(st.clone()),
                Extension(id.clone()),
                Path((src.clone(), target.clone())),
                Json(json!({"content":content,"reply_to":reply})),
            )
            .await
            .0;
            let ok = x.get("st").and_then(|v| v.as_i64()) == Some(1001);
            let err = if ok { "none".into() } else { s(x.get("msg")) };
            mcp_audit(
                st,
                &format!(
                    "post_comment user={} source={} comic={} reply={} chars={} err={}",
                    id.site_user,
                    src,
                    target,
                    s(args.get("reply_to")),
                    chars,
                    err
                ),
            );
            if ok {
                Ok(x.get("data").cloned().unwrap_or(json!({})))
            } else {
                Err(format!("发送失败: {err}"))
            }
        }
        "post_novel_comment" => {
            if !mcp_write_enabled() {
                return Err("写操作未启用".into());
            }
            if id.site_user.is_empty() {
                return Err("需要登录".into());
            }
            let target = s(args.get("novel_id"));
            let content = s(args.get("content")).trim().to_string();
            let chars = content.chars().count();
            if target.is_empty() || content.is_empty() {
                return Err("novel_id 与 content 都不能为空".into());
            }
            if chars > 500 {
                return Err(format!("评论过长（{chars} 字），上限 500 字"));
            }
            if !mcp_comment_rate_allow(&id.site_user) {
                return Err("Rate limit exceeded".into());
            }
            let reply = s(args.get("comment_id"));
            let x = v2_novel_send_comment(
                State(st.clone()),
                Extension(id.clone()),
                Path(("jm".into(), target.clone())),
                Json(json!({"content":content,"comment_id":reply})),
            )
            .await
            .0;
            let ok = x.get("st").and_then(|v| v.as_i64()) == Some(1001);
            let err = if ok { "none".into() } else { s(x.get("msg")) };
            mcp_audit(
                st,
                &format!(
                    "post_novel_comment user={} source={} novel={} reply={} chars={} err={}",
                    id.site_user,
                    src,
                    target,
                    s(args.get("comment_id")),
                    chars,
                    err
                ),
            );
            if ok {
                Ok(x.get("data").cloned().unwrap_or(json!({})))
            } else {
                Err(format!("发送失败: {err}"))
            }
        }
        _ => Err(format!("unknown tool: {name}")),
    }
}
pub async fn mcp_rpc(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    axum::extract::ConnectInfo(addr): axum::extract::ConnectInfo<std::net::SocketAddr>,
    headers: HeaderMap,
    Json(req): Json<Value>,
) -> Response {
    if matches!(
        std::env::var("JM_AURA_MCP_ENABLE")
            .unwrap_or_default()
            .to_ascii_lowercase()
            .as_str(),
        "0" | "false" | "off" | "no"
    ) {
        return (StatusCode::NOT_FOUND, Json(errst(1002, "MCP disabled"))).into_response();
    }
    let ip = headers
        .get("x-forwarded-for")
        .and_then(|x| x.to_str().ok())
        .and_then(|x| x.split(',').next())
        .map(str::trim)
        .filter(|x| !x.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| addr.ip().to_string());
    static MCP_RATE: once_cell::sync::Lazy<dashmap::DashMap<String, Vec<i64>>> =
        once_cell::sync::Lazy::new(dashmap::DashMap::new);
    if MCP_RATE.len() >= 4096 {
        MCP_RATE.clear();
    }
    let cutoff = now() - 60;
    let mut hits = MCP_RATE.entry(ip.clone()).or_default();
    hits.retain(|x| *x > cutoff);
    if hits.len() >= 120 {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            [(header::RETRY_AFTER, "60")],
            Json(errst(1006, "Rate limit exceeded")),
        )
            .into_response();
    }
    hits.push(now());
    drop(hits);
    let rid = req.get("id").cloned().unwrap_or(Value::Null);
    let method = s(req.get("method"));
    if mcp_require_auth() && id.site_user.is_empty() {
        st.stats.record_mcp(&method, "", &id.site_user, false);
        let host = headers
            .get(header::HOST)
            .and_then(|x| x.to_str().ok())
            .unwrap_or("localhost");
        let proto = headers
            .get("x-forwarded-proto")
            .and_then(|x| x.to_str().ok())
            .unwrap_or("http");
        let mut resp = (
            StatusCode::UNAUTHORIZED,
            Json(json!({"jsonrpc":"2.0","id":rid,"error":{"code":-32600,"message":"需要登录本站账号","data":{"http_status":401}}})),
        )
            .into_response();
        if let Ok(v) = HeaderValue::from_str(&format!(
            r#"Bearer resource_metadata="{proto}://{host}/.well-known/oauth-protected-resource""#
        )) {
            resp.headers_mut().insert(header::WWW_AUTHENTICATE, v);
        }
        resp.headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        return resp;
    }
    if mcp_sponsor_only() && !afdian_bound(&st, &id.site_user) {
        st.stats.record_mcp(&method, "", &id.site_user, false);
        let msg =
            "MCP 是爱发电赞助者专享：请先用本站账号登录，再到「设置」里绑定爱发电赞助订单号。";
        let mut resp = (
            StatusCode::FORBIDDEN,
            Json(json!({"jsonrpc":"2.0","id":rid,"error":{"code":-32600,"message":msg,"data":{"http_status":403,"reason":"not_sponsor"}}})),
        )
            .into_response();
        if let Ok(v) = HeaderValue::from_str(&format!(
            r#"Bearer error="insufficient_scope", error_description="{}""#,
            msg.replace('"', "'")
        )) {
            resp.headers_mut().insert(header::WWW_AUTHENTICATE, v);
        }
        resp.headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        return resp;
    }
    match method.as_str() {
        "initialize" => {
            st.stats.record_mcp(&method, "", &id.site_user, true);
            Json(rpc_result(
            rid,
            json!({"protocolVersion":"2025-06-18","capabilities":{"tools":{"listChanged":false}},"serverInfo":{"name":"jm-aura","version":"3.0.0"}}),
            ))
            .into_response()
        }
        "ping" => {
            st.stats.record_mcp(&method, "", &id.site_user, true);
            Json(rpc_result(rid, json!({}))).into_response()
        }
        "tools/list" => {
            st.stats.record_mcp(&method, "", &id.site_user, true);
            Json(rpc_result(rid, json!({"tools":mcp_list_schema()}))).into_response()
        }
        "tools/call" => {
            let params = req.get("params").cloned().unwrap_or(json!({}));
            let name = s(params.get("name"));
            let args = params.get("arguments").cloned().unwrap_or(json!({}));
            match mcp_exec(&st, &id, &name, &args, &ip).await {
                Ok(v) => {
                    st.stats.record_mcp(&method, &name, &id.site_user, true);
                    if let Some(b64) = v.get("_mcp_image").and_then(|x| x.as_str()) {
                        let text = serde_json::to_string(v.get("meta").unwrap_or(&json!({})))
                            .unwrap_or_else(|_| "{}".into());
                        Json(rpc_result(
                            rid,
                            json!({"content":[{"type":"image","data":b64,"mimeType":s(v.get("mime"))},{"type":"text","text":text}]}),
                        ))
                        .into_response()
                    } else {
                        Json(rpc_result(rid, mcp_text(v))).into_response()
                    }
                }
                Err(e) => {
                    st.stats.record_mcp(&method, &name, &id.site_user, false);
                    Json(rpc_result(rid, mcp_err(&e))).into_response()
                }
            }
        }
        _ => {
            st.stats.record_mcp(&method, "", &id.site_user, false);
            Json(rpc_error(rid, -32601, "method not found")).into_response()
        }
    }
}
pub async fn mcp_method_not_allowed() -> Response {
    let mut r = StatusCode::METHOD_NOT_ALLOWED.into_response();
    r.headers_mut()
        .insert(header::ALLOW, HeaderValue::from_static("POST"));
    r
}

fn public_base(headers: &HeaderMap) -> String {
    if let Ok(base) = std::env::var("JM_AURA_PUBLIC_BASE") {
        let base = base.trim().trim_end_matches('/');
        if !base.is_empty() {
            return base.to_string();
        }
    }
    let host = headers
        .get(header::HOST)
        .and_then(|x| x.to_str().ok())
        .unwrap_or("localhost");
    let proto = headers
        .get("x-forwarded-proto")
        .and_then(|x| x.to_str().ok())
        .unwrap_or("http");
    format!("{proto}://{host}")
}
pub async fn mcp_info(State(_): State<AppState>, req: Request<Body>) -> Json<Value> {
    let base = public_base(req.headers());
    env(
        json!({"enabled":!matches!(std::env::var("JM_AURA_MCP_ENABLE").unwrap_or_default().trim().to_ascii_lowercase().as_str(),"0"|"false"|"off"|"no"),"write_enabled":std::env::var("JM_AURA_MCP_WRITE").map(|x|matches!(x.as_str(),"1"|"true"|"on"|"yes")).unwrap_or(false),"endpoint":format!("{base}/api/mcp"),"protocol":"2025-06-18","server":{"name":"jm-aura","version":"3.0.0"},"tools":mcp_tools(),"limits":[{"label":"全部请求","value":"120 次/分钟/IP"},{"label":"取图","value":"30 次/分钟/IP"},{"label":"发评论","value":"3 条/10 分钟/账号"}],"sponsor_only":mcp_sponsor_only(),"sponsor_hint":"MCP 仅对爱发电赞助者开放：用本站账号连接，并在「设置」里绑定爱发电赞助订单号。","oauth":{"enabled":true,"require_auth":mcp_require_auth(),"authorize":format!("{base}/api/mcp/oauth/authorize"),"token_endpoint":format!("{base}/api/mcp/oauth/token"),"metadata":format!("{base}/.well-known/oauth-authorization-server")}}),
    )
}

static OAUTH_CODES: once_cell::sync::Lazy<dashmap::DashMap<String, Value>> =
    once_cell::sync::Lazy::new(|| dashmap::DashMap::new());
static OAUTH_TOKENS: once_cell::sync::Lazy<dashmap::DashMap<String, Value>> =
    once_cell::sync::Lazy::new(|| dashmap::DashMap::new());
pub async fn oauth_metadata(State(_): State<AppState>, req: Request<Body>) -> Json<Value> {
    let base = public_base(req.headers());
    Json(
        json!({"issuer":base,"authorization_endpoint":format!("{base}/api/mcp/oauth/authorize"),"token_endpoint":format!("{base}/api/mcp/oauth/token"),"registration_endpoint":format!("{base}/api/mcp/oauth/register"),"response_types_supported":["code"],"grant_types_supported":["authorization_code","client_credentials"],"code_challenge_methods_supported":["S256","plain"],"token_endpoint_auth_methods_supported":["client_secret_post","client_secret_basic","none"],"authorization_response_iss_parameter_supported":true,"require_pkce_for_public_clients":true,"client_id_metadata_document_supported":false,"scopes_supported":["mcp"],"service_documentation":format!("{base}/mcp")}),
    )
}
pub async fn oauth_resource(State(_): State<AppState>, req: Request<Body>) -> Json<Value> {
    let base = public_base(req.headers());
    Json(
        json!({"resource":format!("{base}/api/mcp"),"authorization_servers":[base.clone()],"bearer_methods_supported":["header"],"resource_documentation":format!("{base}/mcp")}),
    )
}
pub async fn oauth_register(headers: HeaderMap, Json(body): Json<Value>) -> Response {
    let same_host = headers
        .get(header::HOST)
        .and_then(|x| x.to_str().ok())
        .unwrap_or("")
        .split(':')
        .next()
        .unwrap_or("");
    let redirects = arr(body.get("redirect_uris"))
        .iter()
        .map(|x| s(Some(x)))
        .filter(|u| redirect_allowed(u, same_host))
        .collect::<Vec<_>>();
    (
        StatusCode::CREATED,
        Json(json!({"client_id":random_b64(18),"client_id_issued_at":now(),"token_endpoint_auth_method":"none","grant_types":["authorization_code"],"response_types":["code"],"redirect_uris":redirects})),
    )
        .into_response()
}
pub async fn oauth_authorize(
    Extension(id): Extension<Identity>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let qs = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(q.iter().map(|(a, b)| (a.as_str(), b.as_str())))
        .finish();
    let target = if id.site_user.is_empty() {
        format!(
            "/login?next={}",
            url::form_urlencoded::byte_serialize(
                format!("/api/mcp/oauth/authorize?{qs}").as_bytes()
            )
            .collect::<String>()
        )
    } else {
        format!("/oauth/authorize?{qs}")
    };
    let mut r = StatusCode::FOUND.into_response();
    r.headers_mut()
        .insert(header::LOCATION, HeaderValue::from_str(&target).unwrap());
    r.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}
fn redirect_allowed(u: &str, same_host: &str) -> bool {
    let Ok(x) = url::Url::parse(u) else {
        return false;
    };
    let host = x
        .host_str()
        .unwrap_or("")
        .trim_end_matches('.')
        .to_lowercase();
    if host.is_empty() {
        return false;
    }
    let loopback = host == "localhost" || host == "::1" || host.starts_with("127.");
    if x.scheme() != "https" && !(x.scheme() == "http" && loopback) {
        return false;
    }
    if !same_host.is_empty() && host == same_host.trim_end_matches('.').to_lowercase() {
        return true;
    }
    let mut allowed = vec![
        "oauth-redirect.googleusercontent.com",
        "claude.ai",
        "claude.com",
        "anthropic.com",
        "chatgpt.com",
        "chat.openai.com",
        "openai.com",
        "localhost",
        "127.0.0.1",
        "::1",
    ]
    .into_iter()
    .map(str::to_string)
    .collect::<Vec<_>>();
    if let Ok(extra) = std::env::var("JM_AURA_MCP_OAUTH_REDIRECT_HOSTS") {
        allowed.extend(
            extra
                .split(',')
                .map(|x| x.trim().to_lowercase())
                .filter(|x| !x.is_empty()),
        );
    }
    allowed
        .iter()
        .any(|suf| host == *suf || host.ends_with(&format!(".{suf}")))
}
pub async fn oauth_confirm(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if id.site_user.is_empty() {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({"detail":"请先登录站点账号"})),
        )
            .into_response();
    }
    if s(body.get("response_type")) != "code" {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"detail":"只支持 response_type=code"})),
        )
            .into_response();
    }
    let red = s(body.get("redirect_uri"));
    let same_host = headers
        .get(header::HOST)
        .and_then(|x| x.to_str().ok())
        .unwrap_or("")
        .split(':')
        .next()
        .unwrap_or("");
    if !redirect_allowed(&red, same_host) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"detail":"客户端传来的回调地址不在白名单内，为安全起见本站不会跳转。"})),
        )
            .into_response();
    }
    if mcp_sponsor_only() && !afdian_bound(&st, &id.site_user) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({"detail":"MCP 是爱发电赞助者专享：请先在「设置 → 爱发电赞助」里绑定赞助订单号。"})),
        )
            .into_response();
    }
    let code = random_b64(32);
    OAUTH_CODES.insert(code.clone(),json!({"user":id.site_user,"challenge":s(body.get("code_challenge")),"method":if s(body.get("code_challenge_method")).eq_ignore_ascii_case("s256"){"S256".to_string()}else{"plain".to_string()},"redirect":red,"client_id":s(body.get("client_id")),"exp":now()+600}));
    let sep = if red.contains('?') { "&" } else { "?" };
    let mut target = format!("{red}{sep}code={code}");
    let state = s(body.get("state"));
    if !state.is_empty() {
        target.push_str("&state=");
        target.push_str(&url::form_urlencoded::byte_serialize(state.as_bytes()).collect::<String>())
    }
    let base = public_base(&headers);
    target.push_str("&iss=");
    target.push_str(&url::form_urlencoded::byte_serialize(base.as_bytes()).collect::<String>());
    Json(json!({"redirect":target})).into_response()
}
fn oauth_token_error(status: StatusCode, code: &str, desc: &str) -> Response {
    let mut resp = (status, Json(json!({"error":code,"error_description":desc}))).into_response();
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp.headers_mut()
        .insert(header::PRAGMA, HeaderValue::from_static("no-cache"));
    resp
}
async fn mcp_verify_aura_account(st: &AppState, user: &str, pass: &str) -> bool {
    let u = norm_user(user);
    if u.is_empty() || pass.is_empty() {
        return false;
    }
    let has_user = st
        .store
        .read_doc("site_users.json", |users| site_user(users, &u).is_some());
    if has_user {
        return verify_pw_async(&st.store, &u, pass).await;
    }
    let Ok((raw, captured)) = st.jm.login(&u, pass).await else {
        return false;
    };
    let salt = random_b64(16);
    let sb = general_purpose::STANDARD
        .decode(&salt)
        .unwrap_or_else(|_| salt.as_bytes().to_vec());
    let h = hash_pw_async(pass.to_string(), sb.clone()).await;
    st.store.update("site_users.json", json!({"v":1,"users":{}}), true, |d| {
        let users = site_users_map_mut(d);
        users.insert(
            u.clone(),
            json!({"salt_b64":general_purpose::STANDARD.encode(&sb),"hash_b64":general_purpose::STANDARD.encode(h),"is_admin":false,"created_at":now()}),
        );
    });
    migrate_op_yml_credentials(st, &u);
    cred_set(st, &u, &u, pass);
    st.store.write_cookies(&u, &captured);
    migrate_legacy_cookies(st, &u);
    jm_profile_store(st, &u, &raw);
    true
}
pub async fn oauth_token(
    State(st): State<AppState>,
    axum::extract::ConnectInfo(addr): axum::extract::ConnectInfo<std::net::SocketAddr>,
    req: Request<Body>,
) -> Response {
    let (parts, body) = req.into_parts();
    let ip = parts
        .headers
        .get("x-forwarded-for")
        .and_then(|x| x.to_str().ok())
        .and_then(|x| x.split(',').next())
        .map(str::trim)
        .filter(|x| !x.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| addr.ip().to_string());
    static OAUTH_TOKEN_RATE: once_cell::sync::Lazy<dashmap::DashMap<String, Vec<i64>>> =
        once_cell::sync::Lazy::new(dashmap::DashMap::new);
    if OAUTH_TOKEN_RATE.len() >= 4096 {
        OAUTH_TOKEN_RATE.clear();
    }
    let cutoff = now() - 60;
    let mut hits = OAUTH_TOKEN_RATE
        .entry(format!("oauth-token:{ip}"))
        .or_default();
    hits.retain(|x| *x > cutoff);
    if hits.len() >= 60 {
        let mut resp =
            oauth_token_error(StatusCode::TOO_MANY_REQUESTS, "slow_down", "请求过于频繁");
        resp.headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from_static("60"));
        return resp;
    }
    hits.push(now());
    drop(hits);

    let auth = parts
        .headers
        .get(header::AUTHORIZATION)
        .and_then(|x| x.to_str().ok())
        .map(str::to_string);
    let bytes = axum::body::to_bytes(body, 65536).await.unwrap_or_default();
    let txt = String::from_utf8_lossy(&bytes);
    let mut map: HashMap<String, String> = HashMap::new();
    if txt.trim_start().starts_with('{') {
        if let Ok(v) = serde_json::from_str::<Value>(&txt) {
            for (k, x) in obj(&v) {
                map.insert(k, s(Some(&x)));
            }
        }
    } else {
        for (k, v) in url::form_urlencoded::parse(txt.as_bytes()) {
            map.insert(k.into_owned(), v.into_owned());
        }
    }
    match map.get("grant_type").map(String::as_str).unwrap_or("") {
        "authorization_code" => {
            let code = map.get("code").cloned().unwrap_or_default();
            if code.is_empty() {
                return oauth_token_error(StatusCode::BAD_REQUEST, "invalid_request", "缺少 code");
            }
            let Some((_, rec)) = OAUTH_CODES.remove(&code) else {
                return oauth_token_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_grant",
                    "授权码无效或已被使用",
                );
            };
            if i(rec.get("exp")) < now() {
                return oauth_token_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_grant",
                    "授权码已过期，请重新授权",
                );
            }
            let redirect = map.get("redirect_uri").cloned().unwrap_or_default();
            if !redirect.is_empty() && redirect != s(rec.get("redirect")) {
                return oauth_token_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_grant",
                    "redirect_uri 与授权时不一致",
                );
            }
            let challenge = s(rec.get("challenge"));
            if !challenge.is_empty() {
                let verifier = map.get("code_verifier").cloned().unwrap_or_default();
                let calc = if s(rec.get("method")).eq_ignore_ascii_case("s256") {
                    use sha2::Digest;
                    general_purpose::URL_SAFE_NO_PAD
                        .encode(sha2::Sha256::digest(verifier.as_bytes()))
                } else {
                    verifier
                };
                if calc != challenge {
                    return oauth_token_error(
                        StatusCode::BAD_REQUEST,
                        "invalid_grant",
                        "code_verifier 校验失败",
                    );
                }
            } else if mcp_require_auth() {
                return oauth_token_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_request",
                    "缺少 code_challenge",
                );
            }
            let user = s(rec.get("user"));
            if mcp_sponsor_only() && !afdian_bound(&st, &user) {
                return oauth_token_error(
                    StatusCode::FORBIDDEN,
                    "access_denied",
                    "该账号不是爱发电赞助者：请先在站点「设置」里绑定赞助订单号",
                );
            }
            let token = create_session(&st.store, &user);
            let mut resp = Json(json!({"access_token":token,"token_type":"Bearer","expires_in":604800,"scope":"mcp"})).into_response();
            resp.headers_mut()
                .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            resp.headers_mut()
                .insert(header::PRAGMA, HeaderValue::from_static("no-cache"));
            resp
        }
        "client_credentials" => {
            let mut client_id = String::new();
            let mut secret = String::new();
            if let Some(auth) = auth.as_deref().and_then(|x| x.strip_prefix("Basic ")) {
                if let Ok(raw) = general_purpose::STANDARD.decode(auth) {
                    if let Ok(txt) = String::from_utf8(raw) {
                        if let Some((u, p)) = txt.split_once(':') {
                            client_id = u.to_string();
                            secret = p.to_string();
                        }
                    }
                }
            }
            if client_id.is_empty() {
                client_id = map.get("client_id").cloned().unwrap_or_default();
                secret = map.get("client_secret").cloned().unwrap_or_default();
            }
            if !mcp_verify_aura_account(&st, &client_id, &secret).await {
                return oauth_token_error(
                    StatusCode::UNAUTHORIZED,
                    "invalid_client",
                    "账号或密码不正确",
                );
            }
            let user = norm_user(&client_id);
            if mcp_sponsor_only() && !afdian_bound(&st, &user) {
                return oauth_token_error(
                    StatusCode::FORBIDDEN,
                    "access_denied",
                    "该账号不是爱发电赞助者：请先在站点「设置」里绑定赞助订单号",
                );
            }
            let token = create_session(&st.store, &user);
            let mut resp = Json(json!({"access_token":token,"token_type":"Bearer","expires_in":604800,"scope":"mcp"})).into_response();
            resp.headers_mut()
                .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            resp.headers_mut()
                .insert(header::PRAGMA, HeaderValue::from_static("no-cache"));
            resp
        }
        _ => oauth_token_error(
            StatusCode::BAD_REQUEST,
            "unsupported_grant_type",
            "仅支持 authorization_code 与 client_credentials",
        ),
    }
}

fn jm_profile_store(st: &AppState, identity: &str, raw: &Value) {
    let mut uid = s(raw.get("uid").or(raw.get("user_id")).or(raw.get("id")));
    if uid.is_empty() {
        for k in ["user", "userinfo", "profile", "member"] {
            if let Some(sub) = raw.get(k) {
                uid = s(sub.get("uid").or(sub.get("user_id")).or(sub.get("id")));
                if !uid.is_empty() {
                    break;
                }
            }
        }
    }
    st.store
        .update("jm.json", json!({"v":1,"users":{}}), true, |d| {
            if !d.is_object() {
                *d = json!({"v":1,"users":{}})
            }
            let root = d.as_object_mut().unwrap();
            if !root.contains_key("users") {
                root.insert("users".into(), json!({}));
            }
            let users = root.get_mut("users").unwrap().as_object_mut().unwrap();
            if !users.contains_key(identity) {
                users.insert(identity.into(), json!({}));
            }
            let b = users.get_mut(identity).unwrap().as_object_mut().unwrap();
            b.insert("profile".into(), raw.clone());
            if !uid.is_empty() {
                b.insert("user_id".into(), json!(uid));
            }
        });
}
fn jm_legacy_identity(st: &AppState, identity: &str) -> String {
    if identity.contains("#jm#") || identity.starts_with("g:") {
        return String::new();
    }
    let active = cred_active(st, identity);
    if active.is_empty() {
        String::new()
    } else {
        format!("{identity}#jm#{active}")
    }
}
fn jm_store_field(st: &AppState, identity: &str, field: &str) -> Value {
    let doc = st.store.doc("jm.json");
    if let Some(v) = doc.pointer(&format!("/users/{identity}/{field}")) {
        return v.clone();
    }
    let legacy = jm_legacy_identity(st, identity);
    if !legacy.is_empty() {
        if let Some(v) = doc.pointer(&format!("/users/{legacy}/{field}")) {
            return v.clone();
        }
    }
    Value::Null
}

fn jm_user_id(st: &AppState, identity: &str) -> String {
    s(Some(&jm_store_field(st, identity, "user_id")))
}
fn jm_profile_raw(st: &AppState, identity: &str) -> Value {
    let v = jm_store_field(st, identity, "profile");
    if v.is_object() {
        v
    } else {
        json!({})
    }
}
fn find_daily_id(v: &Value) -> String {
    for k in ["daily_id", "id"] {
        let x = s(v.get(k));
        if !x.is_empty() {
            return x;
        }
    }
    for k in ["list", "daily_list", "data"] {
        if let Some(first) = arr(v.get(k)).first() {
            for kk in ["daily_id", "id"] {
                let x = s(first.get(kk));
                if !x.is_empty() {
                    return x;
                }
            }
        }
    }
    String::new()
}

static BIKA_REG_TASKS: once_cell::sync::Lazy<dashmap::DashMap<String, Value>> =
    once_cell::sync::Lazy::new(|| dashmap::DashMap::new());
fn bika_birthday() -> String {
    use chrono::Datelike;
    let d = chrono::Utc::now().date_naive();
    let year = d.year() - 20;
    chrono::NaiveDate::from_ymd_opt(year, d.month(), d.day())
        .or_else(|| chrono::NaiveDate::from_ymd_opt(year, 2, 28))
        .map(|x| x.format("%Y-%m-%d").to_string())
        .unwrap_or_else(|| "2000-01-01".into())
}
fn rand_alnum(n: usize) -> String {
    const A: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    let mut b = vec![0u8; n];
    rand::rng().fill_bytes(&mut b);
    b.iter()
        .map(|x| A[(*x as usize) % A.len()] as char)
        .collect()
}
fn bika_reg_fields() -> (String, String, String, Value) {
    let base = rand_alnum(7);
    let day = chrono::Utc::now().format("%Y%m%d").to_string();
    let email = format!("{base}{day}u");
    let password = format!("{base}{day}p");
    let name = format!("web{base}{day}");
    let body = json!({"name":name,"email":email,"password":password,"question1":rand_alnum(6),"answer1":rand_alnum(9),"question2":rand_alnum(6),"answer2":rand_alnum(9),"question3":rand_alnum(7),"answer3":rand_alnum(8),"birthday":bika_birthday(),"gender":"bot"});
    (email, name, password, body)
}
fn bika_reg_update(id: &str, f: impl FnOnce(&mut serde_json::Map<String, Value>)) {
    if let Some(mut x) = BIKA_REG_TASKS.get_mut(id) {
        if let Some(m) = x.as_object_mut() {
            f(m);
            m.insert("updated".into(), json!(now()));
        }
    }
}
async fn bika_register_run(st: AppState, id: String, owner: String) {
    let mut last = "哔咔注册失败（上游可能限流），请稍后重试".to_string();
    for attempt in 1..=4 {
        if attempt > 1 {
            bika_reg_update(&id, |m| {
                m.insert("step".into(), json!("上游限流，正在重试…"));
                m.insert("attempt".into(), json!(attempt));
            });
            tokio::time::sleep(std::time::Duration::from_millis(1500 * attempt as u64)).await;
        }
        let (email, name, password, body) = bika_reg_fields();
        bika_reg_update(&id, |m| {
            m.insert("step".into(), json!("正在创建哔咔账号…"));
            m.insert("attempt".into(), json!(attempt));
        });
        if let Err(e) = st
            .bika
            .request(
                reqwest::Method::POST,
                "/auth/register",
                vec![],
                Some(body),
                "",
            )
            .await
        {
            last = e;
            continue;
        }
        bika_reg_update(&id, |m| {
            m.insert("step".into(), json!("正在登录新账号…"));
        });
        let Ok(token) = st.bika.sign_in(&email, &password).await else {
            continue;
        };
        bika_reg_update(&id, |m| {
            m.insert("step".into(), json!("正在绑定到当前账号…"));
        });
        bika_cred_set(&st, &owner, &email, &password, &token);
        bika_reg_update(&id, |m| {
            m.insert("state".into(), json!("done"));
            m.insert("step".into(), json!("已完成绑定"));
            m.insert("account".into(), json!(email));
            m.insert("name".into(), json!(name));
        });
        return;
    }
    bika_reg_update(&id, |m| {
        m.insert("state".into(), json!("error"));
        m.insert("step".into(), json!(""));
        m.insert("error".into(), json!(last));
    });
}
pub async fn v2_register(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path(src): Path<String>,
    body: Option<Json<Value>>,
) -> Json<Value> {
    if src != "bika" {
        return fail(1002, "JM register not supported in app API");
    }
    if id.site_user.is_empty() {
        return fail(1014, "请先登录站点账号");
    }
    for x in BIKA_REG_TASKS.iter() {
        if s(x.get("owner")) == id.site_user && s(x.get("state")) == "running" {
            let mut v = x.clone();
            if let Some(m) = v.as_object_mut() {
                m.remove("owner");
                m.remove("updated");
            }
            return env(v);
        }
    }
    bika_migrate_legacy(&st, &id.site_user);
    let (existing, _, _) = bika_cred_login(&st, &id.site_user);
    if !existing.is_empty() {
        return env(json!({"state":"done","step":"已完成绑定","account":existing}));
    }
    let tid = rand_alnum(16);
    let task = json!({"task_id":tid,"state":"running","step":"正在创建哔咔账号…","attempt":1,"max_attempts":4,"owner":id.site_user,"updated":now()});
    BIKA_REG_TASKS.insert(tid.clone(), task.clone());
    let st2 = st.clone();
    let owner = id.site_user.clone();
    tokio::spawn(async move { bika_register_run(st2, tid.clone(), owner).await });
    let mut v = task;
    if let Some(m) = v.as_object_mut() {
        m.remove("owner");
        m.remove("updated");
    }
    env(v)
}
pub async fn v2_register_status(
    State(_): State<AppState>,
    Extension(id): Extension<Identity>,
    Path((src, tid)): Path<(String, String)>,
) -> Json<Value> {
    if src != "bika" {
        return fail(1002, "Not supported source");
    }
    if id.site_user.is_empty() {
        return fail(1014, "请先登录站点账号");
    }
    let Some(x) = BIKA_REG_TASKS.get(&tid) else {
        return fail(1002, "注册任务不存在或已过期");
    };
    if s(x.get("owner")) != id.site_user {
        return fail(1002, "注册任务不存在或已过期");
    }
    let mut v = x.clone();
    if let Some(m) = v.as_object_mut() {
        m.remove("owner");
        m.remove("updated");
    }
    env(v)
}
pub async fn v2_profile_update(State(_): State<AppState>, Path(_src): Path<String>) -> Json<Value> {
    fail(1002, "Not supported")
}

pub async fn v2_password(State(_): State<AppState>, Path(_src): Path<String>) -> Json<Value> {
    fail(1002, "Not supported")
}
pub async fn v2_avatar(State(_): State<AppState>, Path(_src): Path<String>) -> Json<Value> {
    fail(1002, "Not supported")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn favorite_adaptation_normalizes_folders_and_content() {
        let raw = json!({
            "content":[{"id":"123","name":"T","author":["A"],"category":{"title":"C"}}],
            "folder_list":[{"FID":"9","name":"N"}],
            "total":"21","count":"20"
        });
        let v = adapt_favorites(&raw);
        assert_eq!(v["content"][0]["album_id"], "123");
        assert_eq!(v["content"][0]["image"], cover_url("123"));
        assert_eq!(v["folders"][0]["id"], "9");
        assert_eq!(v["pages"], 2);
    }
    #[test]
    fn novel_favorite_adaptation_normalizes_folders() {
        let raw = json!({
            "list":[{"novel_id":"55","title":"N"}],
            "folder_list":[{"id":"7","name":"F"}],
            "total":1,
            "count":20
        });
        let v = adapt_novel_favorites(&raw);
        assert_eq!(v["content"][0]["novel_id"], "55");
        assert_eq!(v["content"][0]["image"], novel_cover_url("55"));
        assert_eq!(v["folders"][0]["name"], "F");
    }
}
