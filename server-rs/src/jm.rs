use crate::util::md5hex;
use aes::cipher::{generic_array::GenericArray, BlockDecrypt, KeyInit};
use aes::Aes256;
use base64::{engine::general_purpose, Engine as _};
use bytes::Bytes;
use dashmap::DashMap;
use moka::future::Cache;
use reqwest::{header, Client, Method};
use serde_json::Value;
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::sync::Mutex;

pub const USER_AGENT:&str="Mozilla/5.0 (Linux; Android 9; V1938CT Build/PQ3A.190705.11211812; wv) AppleWebKit/537.36 (KHTML, like Gecko) Version/4.0 Chrome/91.0.4472.114 Safari/537.36";
pub const API_DOMAINS: &[&str] = &[
    "www.cdnhjk.net",
    "www.cdngwc.cc",
    "www.cdngwc.net",
    "www.cdngwc.club",
];
pub const IMAGE_DOMAINS: &[&str] = &[
    "cdn-msp.jmapiproxy1.cc",
    "cdn-msp.jmapiproxy2.cc",
    "cdn-msp2.jmapiproxy2.cc",
    "cdn-msp3.jmapiproxy2.cc",
    "cdn-msp.jmapinodeudzn.net",
    "cdn-msp3.jmapinodeudzn.net",
];

#[derive(Clone)]
pub struct Jm {
    inner: Arc<JmInner>,
}
struct JmInner {
    http: Client,
    cache: Cache<String, Arc<CacheEntry>>,
    flights: DashMap<String, Arc<Mutex<()>>>,
    stats: DashMap<String, (u64, u32)>,
}
#[derive(Clone)]
struct CacheEntry {
    data: Bytes,
    fresh_until: i64,
    stale_until: i64,
}
pub type JmResult<T> = Result<T, String>;
static JM_HIT: AtomicU64 = AtomicU64::new(0);
static JM_SWR: AtomicU64 = AtomicU64::new(0);
static JM_MISS: AtomicU64 = AtomicU64::new(0);
static JM_COALESCED: AtomicU64 = AtomicU64::new(0);

fn ts() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}
fn decrypt_b64(data_b64: &str, ts: i64) -> Result<Vec<u8>, String> {
    let mut raw = general_purpose::STANDARD
        .decode(data_b64)
        .map_err(|e| e.to_string())?;
    if raw.is_empty() || raw.len() % 16 != 0 {
        return Err("invalid ciphertext length".into());
    }
    let key = md5hex(&(ts.to_string() + "185Hcomic3PAPP7R"));
    let cipher = Aes256::new_from_slice(key.as_bytes()).map_err(|e| e.to_string())?;
    for b in raw.chunks_exact_mut(16) {
        cipher.decrypt_block(GenericArray::from_mut_slice(b))
    }
    let pad = *raw.last().unwrap() as usize;
    if pad == 0
        || pad > 16
        || pad > raw.len()
        || raw[raw.len() - pad..].iter().any(|&x| x as usize != pad)
    {
        return Err("bad padding".into());
    }
    raw.truncate(raw.len() - pad);
    Ok(raw)
}
fn ttl(path: &str) -> (i64, i64) {
    let d = match path {
        "/categories" | "/categories/filter" => 86400,
        "/chapter" | "/novelchapters" => 7200,
        "/album" | "/comic" | "/novel" => 1800,
        "/promote" | "/promoted" | "/blogs" | "/blog" => 1800,
        "/novels" => 900,
        "/leaderboard" | "/leaderboard2" | "/daily" | "/week" | "/week/filter" => 600,
        "/search" | "/search_novels" => 60,
        "/latest" => 30,
        _ => 0,
    };
    if d == 0 {
        (0, 0)
    } else {
        (d, d * 4)
    }
}
fn canon_query(q: &[(String, String)]) -> String {
    let mut x = q.to_vec();
    x.sort();
    url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(x)
        .finish()
}
fn cookie_fp(cookies: &HashMap<String, String>) -> String {
    if cookies.is_empty() {
        String::new()
    } else {
        let mut k: Vec<_> = cookies.iter().collect();
        k.sort();
        blake3::hash(
            k.iter()
                .map(|(a, b)| format!("{a}={b};"))
                .collect::<String>()
                .as_bytes(),
        )
        .to_hex()[..16]
            .to_string()
    }
}
fn cookie_header(cookies: &HashMap<String, String>) -> String {
    cookies
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("; ")
}

impl Jm {
    pub fn new() -> Self {
        let http = Client::builder()
            .user_agent(USER_AGENT)
            .pool_max_idle_per_host(64)
            .pool_idle_timeout(Duration::from_secs(90))
            .tcp_keepalive(Duration::from_secs(30))
            .timeout(Duration::from_secs(15))
            .build()
            .unwrap();
        Jm {
            inner: Arc::new(JmInner {
                http,
                cache: Cache::builder()
                    .max_capacity(96 * 1024 * 1024)
                    .weigher(|k: &String, v: &Arc<CacheEntry>| -> u32 {
                        (k.len() + v.data.len() + 96).min(u32::MAX as usize) as u32
                    })
                    .build(),
                flights: DashMap::new(),
                stats: DashMap::new(),
            }),
        }
    }
    pub async fn warmup(&self) {
        for d in API_DOMAINS.iter().chain(IMAGE_DOMAINS) {
            let u = format!("https://{d}/");
            let c = self.inner.http.clone();
            tokio::spawn(async move {
                let _ = c.get(u).timeout(Duration::from_secs(5)).send().await;
            });
        }
    }
    async fn one(
        &self,
        domain: &str,
        method: Method,
        path: &str,
        query: &[(String, String)],
        form: &[(String, String)],
        cookies: &HashMap<String, String>,
    ) -> Result<(Bytes, reqwest::header::HeaderMap), String> {
        let begin = Instant::now();
        let t = ts();
        let token = md5hex(&(t.to_string() + "185Hcomic3PAPP7R"));
        let tokenparam = format!("{t},2.0.30");
        let mut url = format!("https://{domain}{path}");
        let qs = canon_query(query);
        if !qs.is_empty() {
            url.push('?');
            url.push_str(&qs)
        }
        let mut rb = self
            .inner
            .http
            .request(method, &url)
            .header("token", token)
            .header("tokenparam", tokenparam)
            .header(header::ACCEPT, "application/json");
        if !cookies.is_empty() {
            rb = rb.header(header::COOKIE, cookie_header(cookies))
        }
        if !form.is_empty() {
            rb = rb.form(
                &form
                    .iter()
                    .map(|(a, b)| (a.as_str(), b.as_str()))
                    .collect::<Vec<_>>(),
            )
        }
        let resp = rb
            .timeout(Duration::from_secs(8))
            .send()
            .await
            .map_err(|e| e.to_string())?;
        let status = resp.status();
        let headers = resp.headers().clone();
        let body = resp.bytes().await.map_err(|e| e.to_string())?;
        if !status.is_success() {
            return Err(format!("HTTP {status}"));
        }
        let v: Value = serde_json::from_slice(&body).map_err(|e| e.to_string())?;
        let code = v.get("code").and_then(|x| x.as_i64()).unwrap_or(0);
        if code != 200 {
            return Err(v
                .get("errorMsg")
                .and_then(|x| x.as_str())
                .unwrap_or("upstream error")
                .to_string());
        }
        let data = v.get("data").cloned().unwrap_or(Value::Null);
        let out = if let Some(enc) = data.as_str() {
            Bytes::from(decrypt_b64(enc, t)?)
        } else {
            Bytes::from(serde_json::to_vec(&data).map_err(|e| e.to_string())?)
        };
        self.inner
            .stats
            .insert(domain.to_string(), (begin.elapsed().as_millis() as u64, 0));
        Ok((out, headers))
    }
    async fn upstream(
        &self,
        method: Method,
        path: &str,
        query: &[(String, String)],
        form: &[(String, String)],
        cookies: &HashMap<String, String>,
    ) -> Result<(Bytes, reqwest::header::HeaderMap), String> {
        let mut last = String::from("all domains failed");
        for d in API_DOMAINS {
            match self
                .one(d, method.clone(), path, query, form, cookies)
                .await
            {
                Ok(x) => return Ok(x),
                Err(e) => {
                    last = format!("{d}: {e}");
                    self.inner.stats.insert(d.to_string(), (9999, 1));
                }
            }
        }
        Err(last)
    }
    pub async fn call(
        &self,
        method: Method,
        path: &str,
        query: Vec<(String, String)>,
        form: Vec<(String, String)>,
        cookies: HashMap<String, String>,
        shared: bool,
    ) -> Result<Bytes, String> {
        let (fresh, stale) = if method == Method::GET {
            ttl(path)
        } else {
            (0, 0)
        };
        let now = ts();
        let fp = if shared {
            String::new()
        } else {
            cookie_fp(&cookies)
        };
        let key = format!("{} {}?{}#{fp}", method.as_str(), path, canon_query(&query));
        if fresh > 0 {
            if let Some(e) = self.inner.cache.get(&key).await {
                if e.fresh_until > now {
                    JM_HIT.fetch_add(1, Ordering::Relaxed);
                    return Ok(e.data.clone());
                }
                if e.stale_until > now {
                    let me = self.clone();
                    let (m, p, q, f, c, k) = (
                        method.clone(),
                        path.to_string(),
                        query.clone(),
                        form.clone(),
                        cookies.clone(),
                        key.clone(),
                    );
                    tokio::spawn(async move {
                        let _ = me.fill(&k, m, &p, q, f, c, fresh, stale).await;
                    });
                    JM_SWR.fetch_add(1, Ordering::Relaxed);
                    return Ok(e.data.clone());
                }
            }
        }
        let lock = self
            .inner
            .flights
            .entry(key.clone())
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone();
        let _g = lock.lock().await;
        if fresh > 0 {
            if let Some(e) = self.inner.cache.get(&key).await {
                if e.fresh_until > now {
                    JM_COALESCED.fetch_add(1, Ordering::Relaxed);
                    return Ok(e.data.clone());
                }
            }
        }
        JM_MISS.fetch_add(1, Ordering::Relaxed);
        self.fill(&key, method, path, query, form, cookies, fresh, stale)
            .await
    }
    async fn fill(
        &self,
        key: &str,
        method: Method,
        path: &str,
        query: Vec<(String, String)>,
        form: Vec<(String, String)>,
        cookies: HashMap<String, String>,
        fresh: i64,
        stale: i64,
    ) -> Result<Bytes, String> {
        let r = self.upstream(method, path, &query, &form, &cookies).await;
        self.inner.flights.remove(key);
        let (data, _) = r?;
        if fresh > 0 {
            let now = ts();
            self.inner
                .cache
                .insert(
                    key.to_string(),
                    Arc::new(CacheEntry {
                        data: data.clone(),
                        fresh_until: now + fresh,
                        stale_until: now + stale,
                    }),
                )
                .await
        }
        Ok(data)
    }

    pub async fn chapter_view_template(
        &self,
        chapter_id: &str,
        cookies: &HashMap<String, String>,
    ) -> Result<Bytes, String> {
        let q = vec![
            ("id", chapter_id),
            ("mode", "vertical"),
            ("page", "0"),
            ("app_img_shunt", "NaN"),
            ("express", "off"),
        ];
        let qs = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(q)
            .finish();
        let mut last = "chapter_view_template failed".to_string();
        for d in API_DOMAINS {
            let t = ts();
            let token = md5hex(&(t.to_string() + "18comicAPPContent"));
            let tokenparam = format!("{t},2.0.30");
            let url = format!("https://{d}/chapter_view_template?{qs}&v={t}");
            let mut rb = self
                .inner
                .http
                .get(&url)
                .header("token", token)
                .header("tokenparam", tokenparam)
                .header(header::USER_AGENT, USER_AGENT);
            if !cookies.is_empty() {
                rb = rb.header(header::COOKIE, cookie_header(cookies))
            }
            match rb.timeout(Duration::from_secs(6)).send().await {
                Ok(r) if r.status().is_success() => {
                    return r.bytes().await.map_err(|e| e.to_string())
                }
                Ok(r) => last = format!("{d}: HTTP {}", r.status()),
                Err(e) => last = format!("{d}: {e}"),
            }
        }
        Err(last)
    }
    pub fn cache_stats(&self) -> serde_json::Value {
        serde_json::json!({"entries":self.inner.cache.entry_count(),"bytes":self.inner.cache.weighted_size(),"hits":JM_HIT.load(Ordering::Relaxed),"swr_hits":JM_SWR.load(Ordering::Relaxed),"singleflight_hits":JM_COALESCED.load(Ordering::Relaxed),"upstream_misses":JM_MISS.load(Ordering::Relaxed)})
    }
    pub async fn get(
        &self,
        path: &str,
        query: Vec<(String, String)>,
        cookies: HashMap<String, String>,
        shared: bool,
    ) -> Result<Bytes, String> {
        self.call(Method::GET, path, query, vec![], cookies, shared)
            .await
    }
    pub async fn post(
        &self,
        path: &str,
        form: Vec<(String, String)>,
        cookies: HashMap<String, String>,
    ) -> Result<Bytes, String> {
        self.call(Method::POST, path, vec![], form, cookies, false)
            .await
    }
    pub async fn login(
        &self,
        u: &str,
        p: &str,
    ) -> Result<(Value, HashMap<String, String>), String> {
        let (data, h) = self
            .upstream(
                Method::POST,
                "/login",
                &[],
                &[("username".into(), u.into()), ("password".into(), p.into())],
                &HashMap::new(),
            )
            .await?;
        let mut cookies = HashMap::new();
        for v in h.get_all(header::SET_COOKIE) {
            if let Ok(x) = v.to_str() {
                if let Some((a, b)) = x.split(';').next().and_then(|z| z.split_once('=')) {
                    cookies.insert(a.into(), b.into());
                }
            }
        }
        let v: Value = serde_json::from_slice(&data).map_err(|e| e.to_string())?;
        if let Some(s) = v.get("s").and_then(|x| x.as_str()) {
            cookies.insert("AVS".into(), s.into());
        }
        Ok((v, cookies))
    }
}
