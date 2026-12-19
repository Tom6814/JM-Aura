use bytes::Bytes;
use hmac::{Hmac, Mac};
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
impl Bika {
    pub fn new() -> Self {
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
        let path = format!("/{}", path.trim_start_matches('/'));
        let qs = if query.is_empty() {
            String::new()
        } else {
            "?".to_string()
                + &url::form_urlencoded::Serializer::new(String::new())
                    .extend_pairs(query)
                    .finish()
        };
        let sigpath = format!("{}{}", path.trim_start_matches('/'), qs);
        let mut last = "no route".to_string();
        for base in BASES {
            let t = ts();
            let n = nonce();
            let mut rb = self
                .http
                .request(
                    method.clone(),
                    format!("{base}{}{}", path.trim_start_matches('/'), qs),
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
            if !token.is_empty() {
                rb = rb.header("authorization", token)
            }
            if let Some(b) = body.clone() {
                rb = rb.json(&b)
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
        Err(last)
    }
    pub async fn sign_in(&self, email: &str, pw: &str) -> Result<String, String> {
        let d = self
            .request(
                Method::POST,
                "/auth/sign-in",
                vec![],
                Some(json!({"email":email,"password":pw})),
                "",
            )
            .await?;
        let t = d.get("token").and_then(|x| x.as_str()).unwrap_or("");
        if t.is_empty() {
            Err("登录未返回 token".into())
        } else {
            Ok(t.into())
        }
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
