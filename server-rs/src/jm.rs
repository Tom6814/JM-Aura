use crate::util::md5hex;
use aes::cipher::{generic_array::GenericArray, BlockDecrypt, KeyInit};
use aes::Aes256;
use base64::{engine::general_purpose, Engine as _};
use bytes::Bytes;
use dashmap::{DashMap, DashSet};
use futures::stream::{FuturesUnordered, StreamExt};
use moka::future::Cache;
use reqwest::{header, Client, Method};
use serde_json::Value;
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, RwLock,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::sync::OnceCell;

pub const USER_AGENT:&str="Mozilla/5.0 (Linux; Android 9; V1938CT Build/PQ3A.190705.11211812; wv) AppleWebKit/537.36 (KHTML, like Gecko) Version/4.0 Chrome/91.0.4472.114 Safari/537.36";
pub const API_DOMAINS: &[&str] = &[
    "www.cdnhjk.net",
    "www.cdngwc.cc",
    "www.cdngwc.net",
    "www.cdngwc.club",
];
pub const DOMAIN_SERVER_LIST: &[&str] = &[
    "https://rup4a04-c01.tos-ap-southeast-1.bytepluses.com/newsvr-2025.txt",
    "https://rup4a04-c02.tos-cn-hongkong.bytepluses.com/newsvr-2025.txt",
    "https://rup4a04-c03.tos-cn-beijing.bytepluses.com.cn/newsvr-2025.txt",
];
const DOMAIN_SERVER_SECRET: &str = "diosfjckwpqpdfjkvnqQjsik";
const BUSINESS_ERR: &str = "jm-upstream-business:";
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
    flights: DashMap<String, Arc<Flight>>,
    swr_inflight: DashSet<String>,
    stats: DashMap<String, (u64, u32)>,
    api_domains: RwLock<Vec<String>>,
}
struct SwrGuard(Arc<JmInner>, String);
impl Drop for SwrGuard {
    fn drop(&mut self) {
        self.0.swr_inflight.remove(&self.1);
    }
}
type Flight = OnceCell<Result<Bytes, String>>;
struct FlightGuard(Arc<JmInner>, String, Arc<Flight>);
impl Drop for FlightGuard {
    fn drop(&mut self) {
        self.0.flights.remove_if(&self.1, |_, cell| {
            Arc::ptr_eq(cell, &self.2) && (cell.initialized() || Arc::strong_count(cell) == 2)
        });
    }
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
fn decrypt_aes_ecb_pkcs7(mut raw: Vec<u8>, key: &str) -> Result<Vec<u8>, String> {
    if raw.is_empty() || raw.len() % 16 != 0 {
        return Err("invalid ciphertext length".into());
    }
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
fn decrypt_b64(data_b64: &str, ts: i64) -> Result<Vec<u8>, String> {
    let raw = general_purpose::STANDARD
        .decode(data_b64)
        .map_err(|e| e.to_string())?;
    let key = md5hex(&(ts.to_string() + "185Hcomic3PAPP7R"));
    decrypt_aes_ecb_pkcs7(raw, &key)
}
fn decode_domain_server_text(text: &str) -> Result<Vec<String>, String> {
    let cleaned: String = text
        .trim()
        .chars()
        .skip_while(|c| (*c as u32) > 127)
        .collect();
    let raw = general_purpose::STANDARD
        .decode(cleaned)
        .map_err(|e| e.to_string())?;
    let key = md5hex(DOMAIN_SERVER_SECRET);
    let plain = decrypt_aes_ecb_pkcs7(raw, &key)?;
    let v: Value = serde_json::from_slice(&plain).map_err(|e| e.to_string())?;
    let out = v
        .get("Server")
        .and_then(|x| x.as_array())
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|x| {
            crate::util::s(Some(x))
                .trim()
                .trim_start_matches("https://")
                .trim_start_matches("http://")
                .to_string()
        })
        .filter(|x| !x.is_empty())
        .collect::<Vec<_>>();
    if out.is_empty() {
        Err("empty domain server list".into())
    } else {
        Ok(out)
    }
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
                swr_inflight: DashSet::new(),
                stats: DashMap::new(),
                api_domains: RwLock::new(API_DOMAINS.iter().map(|x| x.to_string()).collect()),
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
            return Err(format!(
                "{BUSINESS_ERR}{}",
                v.get("errorMsg")
                    .and_then(|x| x.as_str())
                    .unwrap_or("upstream error")
            ));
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
    fn note_fail(&self, domain: &str) {
        let mut e = self
            .inner
            .stats
            .entry(domain.to_string())
            .or_insert((9999, 0));
        e.0 = 9999;
        e.1 = (e.1 + 1).min(8);
    }
    fn domain_score(&self, domain: &str) -> u64 {
        let Some((latency, failures)) = self.inner.stats.get(domain).map(|x| *x) else {
            return 700;
        };
        let base = if latency == 0 { 700 } else { latency };
        base + failures as u64 * 2000
    }
    fn ordered_api_domains(&self) -> Vec<String> {
        let mut out = self
            .inner
            .api_domains
            .read()
            .map(|x| x.clone())
            .unwrap_or_else(|_| API_DOMAINS.iter().map(|x| x.to_string()).collect());
        out.sort_by_key(|x| self.domain_score(x));
        out
    }
    fn reset_api_domains(&self) {
        if let Ok(mut x) = self.inner.api_domains.write() {
            *x = API_DOMAINS.iter().map(|x| x.to_string()).collect();
        }
    }
    async fn refresh_domains_from_tos(&self) -> Option<Vec<String>> {
        for u in DOMAIN_SERVER_LIST {
            let Ok(resp) = self
                .inner
                .http
                .get(*u)
                .timeout(Duration::from_secs(5))
                .send()
                .await
            else {
                continue;
            };
            if !resp.status().is_success() {
                continue;
            }
            let Ok(text) = resp.text().await else {
                continue;
            };
            let Ok(domains) = decode_domain_server_text(&text) else {
                continue;
            };
            if let Ok(mut cur) = self.inner.api_domains.write() {
                *cur = domains.clone();
            }
            return Some(domains);
        }
        None
    }
    async fn race_domains(
        &self,
        domains: Vec<String>,
        method: Method,
        path: &str,
        query: &[(String, String)],
        form: &[(String, String)],
        cookies: &HashMap<String, String>,
    ) -> Result<(Bytes, reqwest::header::HeaderMap), String> {
        let mut futs = FuturesUnordered::new();
        for d in domains {
            let me = self.clone();
            let (m, p, q, f, c) = (
                method.clone(),
                path.to_string(),
                query.to_vec(),
                form.to_vec(),
                cookies.clone(),
            );
            futs.push(async move {
                let r = me.one(&d, m, &p, &q, &f, &c).await;
                (d, r)
            });
        }
        let mut last = "raced domains failed".to_string();
        while let Some((d, r)) = futs.next().await {
            match r {
                Ok(x) => return Ok(x),
                Err(e) => {
                    if e.starts_with(BUSINESS_ERR) {
                        return Err(e);
                    }
                    self.note_fail(&d);
                    last = format!("{d}: {e}");
                }
            }
        }
        Err(last)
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
        let mut domains = self.ordered_api_domains();
        for round in 0..2 {
            if domains.is_empty() {
                break;
            }
            let first = domains[0].clone();
            match self
                .one(&first, method.clone(), path, query, form, cookies)
                .await
            {
                Ok(x) => return Ok(x),
                Err(e) => {
                    if e.starts_with(BUSINESS_ERR) {
                        return Err(e.trim_start_matches(BUSINESS_ERR).to_string());
                    }
                    self.note_fail(&first);
                    last = format!("{first}: {e}");
                }
            }
            let rest = domains.iter().skip(1).take(2).cloned().collect::<Vec<_>>();
            if !rest.is_empty() {
                match self
                    .race_domains(rest, method.clone(), path, query, form, cookies)
                    .await
                {
                    Ok(x) => return Ok(x),
                    Err(e) => {
                        if e.starts_with(BUSINESS_ERR) {
                            return Err(e.trim_start_matches(BUSINESS_ERR).to_string());
                        }
                        last = e;
                    }
                }
            }
            if round == 0 {
                if let Some(refreshed) = self.refresh_domains_from_tos().await {
                    domains = refreshed;
                    domains.sort_by_key(|x| self.domain_score(x));
                } else {
                    break;
                }
            }
        }
        self.reset_api_domains();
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
                    if self.inner.swr_inflight.insert(key.clone()) {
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
                            let _swr_guard = SwrGuard(me.inner.clone(), k.clone());
                            let _ = me.fill(&k, m, &p, q, f, c, fresh, stale).await;
                        });
                    }
                    JM_SWR.fetch_add(1, Ordering::Relaxed);
                    return Ok(e.data.clone());
                }
            }
        }
        if fresh == 0 {
            JM_MISS.fetch_add(1, Ordering::Relaxed);
            return self
                .fill(&key, method, path, query, form, cookies, 0, 0)
                .await;
        }
        let cell = self.inner.flights.entry(key.clone()).or_default().clone();
        let guard = FlightGuard(self.inner.clone(), key.clone(), cell);
        let mut fetched = false;
        let result = guard
            .2
            .get_or_init(|| async {
                if let Some(e) = self.inner.cache.get(&key).await {
                    if e.fresh_until > ts() {
                        return Ok(e.data.clone());
                    }
                }
                fetched = true;
                JM_MISS.fetch_add(1, Ordering::Relaxed);
                self.fill(&key, method, path, query, form, cookies, fresh, stale)
                    .await
            })
            .await;
        if !fetched {
            JM_COALESCED.fetch_add(1, Ordering::Relaxed);
        }
        result.clone()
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
        let (data, _) = self.upstream(method, path, &query, &form, &cookies).await?;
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
        for d in self.ordered_api_domains() {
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

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn decodes_tos_domain_server_payload() {
        let text = "X+bnzYIcwF6C7Rd3T7njPFBvkT4H81EH0c3oUaI+VfY/xrJrbyXX15mkjAS40zqWOl/veJpMfpo30gU8Jw+GyZdefWqj1sPEggG0hWo9ZzphaCAD4gcjiQ64Sj8jSDXMUG+RPgfzUQfRzehRoj5V9j/GsmtvJdfXmaSMBLjTOpY6X+94mkx+mjfSBTwnD4bJl159aqPWw8SCAbSFaj1nOuFOOHvn5SpItImdhUqqPcROFSZZNmyYxKo/7jsWXih4cqQkFJ51CCQ2d2n0c5HmQbnHiWVbocBIrFlJXESb3baxEzIPMTjF/wUMn+yhaGhE28TZfAuel4Qh4D2fOFNEmI2Yw2TzqLIMBOWgjTz2HFsOW/ZBhCU1QTr+X1OryKDED/He2x+gdMJUSjMJsBkG5LmvK1n4lt0S8mAe05jAmT0w9QWEIlXFwvO5gPn8jcJs";
        let domains = decode_domain_server_text(text).unwrap();
        assert_eq!(
            domains,
            vec![
                "www.cdnutc.club",
                "www.cdnutc.cc",
                "www.cdngwc.net",
                "www.cdngwc.club"
            ]
        );
    }
}
