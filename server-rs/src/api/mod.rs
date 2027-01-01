mod afdian;
mod auth;
mod bika_api;
mod catalog;
mod client;
mod community;
mod downloads;
mod filter;
mod library;
mod mcp;
mod media;
mod oauth;

pub use afdian::*;
pub use auth::*;
pub use bika_api::*;
pub use catalog::*;
pub use client::*;
pub use community::*;
pub use downloads::*;
pub use filter::*;
pub use library::*;
pub use mcp::*;
pub use media::*;
pub use oauth::*;

use crate::{
    bika::Bika,
    img::Img,
    jm::{Jm, IMAGE_DOMAINS},
    state::{
        create_session, create_session_scoped, delete_session, hash_pw_async, norm_user,
        random_b64, session_user, site_user, verify_pw_async, Store,
    },
    util::*,
};
use axum::{
    body::Body,
    extract::{Path, Query, State},
    http::{header, HeaderMap, HeaderName, HeaderValue, Request, StatusCode},
    middleware,
    response::{IntoResponse, Response},
    Extension, Json,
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
    pub copy: crate::copy::Copy,
    pub img: Img,
    pub dl: crate::download::Dl,
    pub online: Arc<dashmap::DashMap<String, i64>>,
    pub stats: Arc<crate::stats::Stats>,
}
#[derive(Clone)]
pub struct Identity {
    pub user: String,
    pub site_user: String,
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
fn encoding_quality(h: &HeaderMap, coding: &str) -> f32 {
    let mut wildcard = 0.0;
    for value in h.get_all(header::ACCEPT_ENCODING) {
        for item in value.to_str().unwrap_or("").split(',') {
            let mut fields = item.split(';').map(str::trim);
            let name = fields.next().unwrap_or("");
            let q = fields
                .find_map(|field| {
                    let (key, value) = field.split_once('=')?;
                    key.trim()
                        .eq_ignore_ascii_case("q")
                        .then(|| value.trim().parse::<f32>().unwrap_or(0.0))
                })
                .unwrap_or(1.0);
            if name.eq_ignore_ascii_case(coding) {
                return q;
            }
            if name == "*" {
                wildcard = q;
            }
        }
    }
    wildcard
}
pub(crate) fn packed_lookup(key: &str, h: &HeaderMap) -> Option<Response> {
    let accepts_gzip = encoding_quality(h, "gzip") > 0.0;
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
    let accepts_gzip = encoding_quality(h, "gzip") > 0.0;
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
fn identity_cookies(h: &HeaderMap) -> (Option<&str>, Option<&str>) {
    let (mut session, mut guest) = (None, None);
    for v in h.get_all(header::COOKIE) {
        if let Ok(s) = v.to_str() {
            for p in s.split(';') {
                match p.trim().split_once('=') {
                    Some(("jm_aura_sid", value)) => session = Some(value),
                    Some(("jm_aura_gid", value)) => guest = Some(value),
                    _ => {}
                }
            }
        }
    }
    (session, guest)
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
    let (session, guest) = identity_cookies(req.headers());
    let mut site = String::new();
    if let Some(sid) = session {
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
                site = session_user(&st.store, tok);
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
        if let Some(g) = guest.filter(|x| x.len() >= 8 && x.len() < 100) {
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
        let should_update = st.online.get(&user).map(|v| t - *v >= 15).unwrap_or(true);
        if should_update {
            st.online.insert(user.clone(), t);
        }
    }
    let id = Identity {
        user,
        site_user: site,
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
        "ico" => "image/x-icon",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "woff2" => "font/woff2",
        "json" => "application/json",
        _ => "application/octet-stream",
    }
}
pub async fn spa(State(_): State<AppState>, req: Request<Body>) -> Response {
    let raw_path = req.uri().path();
    if raw_path == "/api" || raw_path.starts_with("/api/") || raw_path.starts_with("/.well-known/")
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
    let file = WEBDIST.get_file(&p).or_else(|| {
        if p.contains('.') || p.starts_with("assets/") {
            return None;
        }
        p = "index.html".into();
        WEBDIST.get_file(&p)
    });
    let Some(mut f) = file else {
        return (StatusCode::NOT_FOUND, "not found").into_response();
    };
    let isindex = p == "index.html";
    let mut enc = "";
    let mut choices = [
        (encoding_quality(req.headers(), "br"), "br", "br"),
        (encoding_quality(req.headers(), "gzip"), "gzip", "gz"),
    ];
    if choices[1].0 > choices[0].0 {
        choices.swap(0, 1);
    }
    for (q, coding, suffix) in choices {
        if q > 0.0 {
            if let Some(compressed) = WEBDIST.get_file(format!("{p}.{suffix}")) {
                enc = coding;
                f = compressed;
                break;
            }
        }
    }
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
        } else if p == "service-worker.js" {
            "no-cache"
        } else {
            "public, max-age=3600"
        }),
    );
    if !enc.is_empty() {
        h.insert(header::CONTENT_ENCODING, HeaderValue::from_static(enc));
    }
    h.insert(header::VARY, HeaderValue::from_static("Accept-Encoding"));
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

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn identity_cookies_keep_last_match_across_headers() {
        let mut h = HeaderMap::new();
        assert_eq!(identity_cookies(&h), (None, None));
        h.append(
            header::COOKIE,
            HeaderValue::from_static("other=ignored; jm_aura_sid=old"),
        );
        h.append(
            header::COOKIE,
            HeaderValue::from_static("jm_aura_gid=visitor01; jm_aura_sid=new="),
        );
        assert_eq!(identity_cookies(&h), (Some("new="), Some("visitor01")));
    }
    #[test]
    fn oauth_codes_are_one_time_and_per_store() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let issuer = Store::with_dir(dir.clone());
        let code = issuer.issue_oauth_code(json!({"user":"test"}));
        assert!(Store::with_dir(dir).take_oauth_code(&code).is_none());
        assert_eq!(issuer.take_oauth_code(&code), Some(json!({"user":"test"})));
        assert!(issuer.take_oauth_code(&code).is_none());
    }

    #[test]
    fn encoding_preferences_respect_explicit_exclusions() {
        let mut h = HeaderMap::new();
        h.insert(
            header::ACCEPT_ENCODING,
            HeaderValue::from_static("br;q=0, GZip;q=0.8, *;q=0.2"),
        );
        assert_eq!(encoding_quality(&h, "br"), 0.0);
        assert_eq!(encoding_quality(&h, "gzip"), 0.8);
    }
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
