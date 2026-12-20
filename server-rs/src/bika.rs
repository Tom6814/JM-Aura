use crate::util::md5hex;
use bytes::Bytes;
use hmac::{Hmac, Mac};
use moka::future::Cache;
use rand::RngCore;
use reqwest::{Client, Method};
use serde_json::{json, Value};
use sha2::Sha256;
use std::{
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const API_KEY: &str = "C69BAF41DA5ABD1FFEDC6D2FEA56B";
const SECRET: &str = "~d}$Q7$eIni=V)9\\RK/P.RM4;9[7|@/CA}b~OW!3?EV`:<>M7pddUBL5n|0/*Cn";
const BASES: &[&str] = &[
    "https://picaapi.picacomic.com/",
    "https://picaapi.go2778.com/",
];
type HmacSha256 = Hmac<Sha256>;
#[derive(Clone)]
pub struct Bika {
    http: Arc<Client>,
    bases: Arc<Vec<String>>,
    // Axum clones AppState for every route; share Moka's channel handles too.
    cache: Arc<Cache<String, Value>>,
}
fn ts() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}
fn nonce() -> String {
    let mut b = [0u8; 16];
    rand::rng().fill_bytes(&mut b);
    hex::encode(b)
}
fn sig(path: &str, t: i64, n: &str, m: &str) -> String {
    let raw = format!("{path}{t}{n}{m}{API_KEY}").to_lowercase();
    let mut mac = HmacSha256::new_from_slice(SECRET.as_bytes()).unwrap();
    mac.update(raw.as_bytes());
    hex::encode(mac.finalize().into_bytes())
}
fn s_json(v: Option<&Value>) -> String {
    v.and_then(|x| x.as_str()).unwrap_or("").to_string()
}

pub fn pack_token(token: &str, email: &str, password: &str) -> String {
    if token.is_empty() || email.is_empty() || password.is_empty() {
        return token.to_string();
    }
    format!(
        "bk1_{}",
        hex::encode(json!([token, email, password]).to_string())
    )
}
fn unpack_token(token: &str) -> (String, String, String) {
    if let Some(raw) = token.strip_prefix("bk1_") {
        if let Ok(bytes) = hex::decode(raw) {
            if let Ok(v) = serde_json::from_slice::<Value>(&bytes) {
                if let Some(a) = v.as_array() {
                    if a.len() == 3 {
                        return (
                            a[0].as_str().unwrap_or("").to_string(),
                            a[1].as_str().unwrap_or("").to_string(),
                            a[2].as_str().unwrap_or("").to_string(),
                        );
                    }
                }
            }
        }
    }
    (token.to_string(), String::new(), String::new())
}

fn cache_scope(method: &Method, path: &str) -> Option<bool> {
    if *method != Method::GET {
        return None;
    }
    let p = path.trim_start_matches('/');
    if p == "categories" || p == "keywords" {
        return Some(true); // public catalog, shared across users
    }
    if p == "comics" || p == "comics/leaderboard" || p == "comics/search" {
        // Mutable detail and comment state must be fetched again after writes.
        return Some(false);
    }
    None
}

impl Bika {
    pub fn new() -> Self {
        let bases = std::env::var("BIKA_API_BASES")
            .ok()
            .map(|x| {
                x.split(',')
                    .map(|x| x.trim().trim_end_matches('/').to_string())
                    .filter(|x| !x.is_empty())
                    .collect::<Vec<_>>()
            })
            .filter(|x| !x.is_empty())
            .unwrap_or_else(|| {
                BASES
                    .iter()
                    .map(|x| x.trim_end_matches('/').to_string())
                    .collect()
            });
        Bika {
            http: Arc::new(
                Client::builder()
                    .pool_max_idle_per_host(32)
                    .pool_idle_timeout(Duration::from_secs(90))
                    .tcp_keepalive(Duration::from_secs(30))
                    .timeout(Duration::from_secs(15))
                    .build()
                    .unwrap(),
            ),
            bases: Arc::new(bases),
            cache: Arc::new(
                Cache::builder()
                    .max_capacity(256)
                    .time_to_live(Duration::from_secs(60))
                    .build(),
            ),
        }
    }
    pub async fn request(
        &self,
        method: Method,
        path: &str,
        query: Vec<(String, String)>,
        body: Option<Value>,
        token: &str,
    ) -> Result<Value, String> {
        let norm_path = format!("/{}", path.trim_start_matches('/'));
        if let Some(is_shared) = cache_scope(&method, &norm_path) {
            let mut qsorted = query.clone();
            qsorted.sort();
            let qkey = url::form_urlencoded::Serializer::new(String::new())
                .extend_pairs(qsorted)
                .finish();
            let scope = if is_shared {
                String::new()
            } else {
                md5hex(token)
            };
            let ckey = format!("{norm_path}?{qkey}|{scope}");
            let me = self.clone();
            let tok = token.to_string();
            return self
                .cache
                .try_get_with(ckey, async move {
                    me.request_uncached(method, &norm_path, query, body, &tok)
                        .await
                })
                .await
                .map_err(|e| (*e).clone());
        }
        self.request_uncached(method, &norm_path, query, body, token)
            .await
    }
    async fn request_uncached(
        &self,
        method: Method,
        path: &str,
        query: Vec<(String, String)>,
        body: Option<Value>,
        token: &str,
    ) -> Result<Value, String> {
        let qs = if query.is_empty() {
            String::new()
        } else {
            "?".to_string()
                + &url::form_urlencoded::Serializer::new(String::new())
                    .extend_pairs(query)
                    .finish()
        };
        let sigpath = format!("{}{}", path.trim_start_matches('/'), qs);
        let (mut auth_token, email, password) = unpack_token(token);
        let mut last = "no route".to_string();
        'auth_retry: for attempt in 0..2 {
            for base in self.bases.iter() {
                let t = ts();
                let n = nonce();
                let mut rb = self
                    .http
                    .request(
                        method.clone(),
                        format!("{base}/{}{}", path.trim_start_matches('/'), qs),
                    )
                    .header("api-key", API_KEY)
                    .header("accept", "application/vnd.picacomic.com.v1+json")
                    .header("app-channel", "3")
                    .header("time", t.to_string())
                    .header("nonce", &n)
                    .header("signature", sig(&sigpath, t, &n, method.as_str()))
                    .header("app-version", "2.2.1.3.3.4")
                    .header("app-uuid", "defaultUuid")
                    .header("app-platform", "android")
                    .header("app-build-version", "45")
                    .header("user-agent", "okhttp/3.8.1")
                    .header("image-quality", "original");
                if !auth_token.is_empty() {
                    rb = rb.header("authorization", &auth_token)
                }
                if let Some(b) = body.clone() {
                    // 哔咔上游对 POST Content-Type 很严格；缺省 charset 会被 429。
                    rb = rb
                        .header("content-type", "application/json; charset=UTF-8")
                        .body(serde_json::to_vec(&b).unwrap_or_default())
                }
                match rb.send().await {
                    Err(e) => {
                        last = e.to_string();
                        continue;
                    }
                    Ok(resp) => {
                        let st = resp.status();
                        let raw = resp.bytes().await.map_err(|e| e.to_string())?;
                        if st.as_u16() >= 500 {
                            last = format!("HTTP {st}");
                            continue;
                        }
                        let v: Value = serde_json::from_slice(&raw).map_err(|e| e.to_string())?;
                        let code = v.get("code").and_then(|x| x.as_i64()).unwrap_or(0);
                        if st.as_u16() == 401 || code == 401 {
                            if attempt == 0 && !email.is_empty() && !password.is_empty() {
                                if let Ok(t) = self.sign_in(&email, &password).await {
                                    auth_token = t;
                                    continue 'auth_retry;
                                }
                            }
                            return Err("登录已过期".into());
                        }
                        if code != 0 && code != 200 {
                            return Err(v
                                .get("message")
                                .and_then(|x| x.as_str())
                                .unwrap_or("上游错误")
                                .into());
                        }
                        return Ok(v.get("data").cloned().unwrap_or(json!({})));
                    }
                }
            }
        }
        Err(last)
    }
    pub async fn sign_in(&self, email: &str, pw: &str) -> Result<String, String> {
        let path = "auth/sign-in";
        let mut last = "no route".to_string();
        for base in self.bases.iter() {
            let t = ts();
            let n = nonce();
            let r = self
                .http
                .post(format!("{base}/{path}"))
                .header("api-key", API_KEY)
                .header("accept", "application/vnd.picacomic.com.v1+json")
                .header("app-channel", "3")
                .header("time", t.to_string())
                .header("nonce", &n)
                .header("signature", sig(path, t, &n, "POST"))
                .header("app-version", "2.2.1.3.3.4")
                .header("app-uuid", "defaultUuid")
                .header("app-platform", "android")
                .header("app-build-version", "45")
                .header("user-agent", "okhttp/3.8.1")
                .header("image-quality", "original")
                .header("content-type", "application/json; charset=UTF-8")
                .body(serde_json::to_vec(&json!({"email":email,"password":pw})).unwrap_or_default())
                .send()
                .await;
            match r {
                Err(e) => last = e.to_string(),
                Ok(resp) => {
                    let v: Value = match resp.json().await {
                        Ok(x) => x,
                        Err(e) => {
                            last = e.to_string();
                            continue;
                        }
                    };
                    let token = s_json(v.pointer("/data/token"));
                    if !token.is_empty() {
                        return Ok(token);
                    }
                    last = v
                        .get("message")
                        .and_then(|x| x.as_str())
                        .unwrap_or("登录未返回 token")
                        .to_string();
                }
            }
        }
        Err(last)
    }
    pub async fn bytes(&self, url: &str) -> Result<(Bytes, String), String> {
        let r = self
            .http
            .get(url)
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if !r.status().is_success() {
            return Err(format!("HTTP {}", r.status()));
        }
        let ct = r
            .headers()
            .get("content-type")
            .and_then(|x| x.to_str().ok())
            .unwrap_or("image/jpeg")
            .to_string();
        Ok((r.bytes().await.map_err(|e| e.to_string())?, ct))
    }
}
