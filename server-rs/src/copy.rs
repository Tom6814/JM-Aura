use crate::util::{arr, i, s, tags};
use futures::future::join_all;
use moka::future::Cache;
use rand::Rng;
use base64::{engine::general_purpose, Engine as _};
use reqwest::{Client, Method};
use serde_json::{json, Value};
use sha2::Digest;
use std::{sync::Arc, time::Duration};

const DEFAULT_BASES: &[&str] = &[
    "https://api.copy3000.com/api/v3",
    "https://api.copy2000.online/api/v3",
    "https://api.mangacopy.com/api/v3",
    "https://api.2025copy.com/api/v3",
];
const PAGE_SIZE: i64 = 18;
const UA: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36";
const APP_UA: &str = "Mozilla/5.0 (Linux; Android 13) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/114.0.5735.196 Mobile Safari/537.36 iDOKit/1.0.0 RSSX/1.0.0";

static COPY_AUTH_CURL_LOCK: once_cell::sync::Lazy<tokio::sync::Mutex<()>> =
    once_cell::sync::Lazy::new(|| tokio::sync::Mutex::new(()));

static FAV_QUERY_CACHE: once_cell::sync::Lazy<moka::sync::Cache<String, Option<i64>>> =
    once_cell::sync::Lazy::new(|| {
        moka::sync::Cache::builder()
            .max_capacity(10000)
            .time_to_live(Duration::from_secs(60))
            .build()
    });

fn fav_query_key(token: &str, comic: &str) -> String {
    let token_hash = hex::encode(sha2::Sha256::digest(token.as_bytes()));
    format!("{token_hash}:{comic}")
}

#[derive(Clone)]
pub struct Copy {
    http: Client,
    bases: Arc<Vec<String>>,
    fail: Arc<dashmap::DashMap<String, i64>>,
    search_cache: Cache<String, Arc<CopyEntry>>,
    detail_cache: Cache<String, Arc<CopyEntry>>,
    chapter_cache: Cache<String, Arc<CopyEntry>>,
}
struct CopyEntry {
    size: usize,
    value: Value,
}

fn cache(cap: u64, ttl: u64) -> Cache<String, Arc<CopyEntry>> {
    Cache::builder()
        .max_capacity(cap)
        .time_to_live(Duration::from_secs(ttl))
        .weigher(|k: &String, v: &Arc<CopyEntry>| -> u32 {
            (k.len() + v.size).min(u32::MAX as usize) as u32
        })
        .build()
}
fn now() -> i64 {
    crate::util::now()
}
fn canon_query(q: &[(String, String)]) -> String {
    let mut x = q.to_vec();
    x.sort();
    url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(x)
        .finish()
}
fn proxy_url(raw: &str) -> Value {
    if raw.is_empty() {
        Value::Null
    } else {
        json!(format!(
            "/api/image-proxy.jpg?url={}",
            url::form_urlencoded::byte_serialize(raw.as_bytes()).collect::<String>()
        ))
    }
}
fn theme_name(v: Option<&Value>) -> String {
    arr(v)
        .first()
        .map(|x| s(x.get("name")))
        .unwrap_or_default()
}

pub(crate) fn anti_piracy(msg: &str) -> bool {
    let x = msg.to_lowercase();
    x.contains("破解")
        || x.contains("正版")
        || x.contains("请到官网")
        || x.contains("請到官網")
        || x.contains("download")
        || x.contains("更新最新app")
}

async fn copy_request_json(
    http: &Client,
    method: Method,
    url: &str,
    query: &[(String, String)],
    form: Option<&[(String, String)]>,
    token: Option<&str>,
    app_fallback: bool,
) -> Result<Value, String> {
    let mut req = http
        .request(method, url)
        .query(query)
        .timeout(Duration::from_secs(8));
    if app_fallback {
        req = req
            .header("Accept", "application/json")
            .header("version", "2025.05.09")
            .header("Origin", "https://2025copy.com")
            .header("region", "0")
            .header("webp", "0")
            .header("platform", "1")
            .header("x-requested-with", "com.manga2020.app")
            .header("User-Agent", APP_UA);
    } else {
        req = req
            .header("Accept", "application/json")
            .header("Accept-Language", "en-US,en;q=0.9,zh-TW;q=0.8,zh;q=0.7")
            .header("version", "2025.05.09")
            .header("sec-fetch-dest", "document")
            .header("sec-fetch-mode", "navigate")
            .header("sec-fetch-site", "same-origin")
            .header("sec-fetch-user", "?1")
            .header("upgrade-insecure-requests", "1")
            .header("Origin", "https://2025copy.com")
            .header("region", "0")
            .header("webp", "0")
            .header("platform", "1")
            .header("User-Agent", UA);
    }
    if let Some(token) = token.filter(|x| !x.is_empty()) {
        req = req.header("authorization", format!("Token {token}"));
    }
    if let Some(form) = form {
        req = req
            .header(
                "Content-Type",
                "application/x-www-form-urlencoded;charset=utf-8",
            )
            .body(url::form_urlencoded::Serializer::new(String::new())
                .extend_pairs(form.iter().cloned())
                .finish());
    }
    let resp = req.send().await.map_err(|e| e.to_string())?;
    let status = resp.status();
    let body = resp.bytes().await.map_err(|e| e.to_string())?;
    if !status.is_success() {
        if let Ok(v) = serde_json::from_slice::<Value>(&body) {
            let detail = s(v.get("detail").or(v.get("message")));
            if !detail.is_empty() {
                return Err(format!("HTTP {status}: {detail}"));
            }
        }
        return Err(format!("HTTP {status}"));
    }
    serde_json::from_slice(&body).map_err(|e| e.to_string())
}

async fn copy_auth_request_json(
    path_base: &str,
    path: &str,
    form: &[(String, String)],
) -> Result<Value, String> {
    // 上游账号接口同时检查 TLS/HTTP 指纹；reqwest 即使切到 native-tls 也会被误判。
    // 注册/登录/重新登录都很低频，因此用与手工验证完全一致的 curl/OpenSSL 客户端。
    // 密码只通过 stdin 传递，不出现在进程命令行里。
    let url = format!("{}/{}", path_base.trim_end_matches('/'), path.trim_start_matches('/'));
    let body = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(form.iter().cloned())
        .finish();
    // 串行化低频 curl 子进程，避免异常流量一次性制造大量进程/连接。
    let _curl_guard = COPY_AUTH_CURL_LOCK.lock().await;
    let mut child = tokio::process::Command::new("curl")
        .arg("-sS")
        .arg("--max-time")
        .arg("10")
        .arg("-X")
        .arg("POST")
        .arg("-H")
        .arg("User-Agent: COPY/3.0.0")
        .arg("-H")
        .arg("Accept: application/json")
        .arg("-H")
        .arg("version: 2025.08.15")
        .arg("-H")
        .arg("platform: 1")
        .arg("-H")
        .arg("webp: 1")
        .arg("-H")
        .arg("region: 1")
        .arg("-H")
        .arg("Content-Type: application/x-www-form-urlencoded;charset=utf-8")
        .arg("--data-binary")
        .arg("@-")
        .arg(&url)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("copy curl unavailable: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        use tokio::io::AsyncWriteExt;
        let _ = stdin.write_all(body.as_bytes()).await;
    }
    let out = child
        .wait_with_output()
        .await
        .map_err(|e| format!("copy curl failed: {e}"))?;
    if !out.status.success() {
        let detail = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if detail.is_empty() {
            "copy curl request failed".into()
        } else {
            format!("copy curl request failed: {detail}")
        });
    }
    serde_json::from_slice(&out.stdout).map_err(|e| e.to_string())
}

impl Copy {
    pub fn new() -> Self {
        let bases = std::env::var("COPY_API_BASES")
            .ok()
            .map(|x| {
                x.split(',')
                    .map(|x| x.trim().trim_end_matches('/').to_string())
                    .filter(|x| !x.is_empty())
                    .collect::<Vec<_>>()
            })
            .filter(|x| !x.is_empty())
            .unwrap_or_else(|| DEFAULT_BASES.iter().map(|x| x.to_string()).collect());
        Copy {
            http: Client::builder().use_rustls_tls()
                .user_agent(UA)
                .pool_max_idle_per_host(24)
                .pool_idle_timeout(Duration::from_secs(90))
                .tcp_keepalive(Duration::from_secs(30))
                .timeout(Duration::from_secs(10))
                .build()
                .unwrap(),
            bases: Arc::new(bases),
            fail: Arc::new(dashmap::DashMap::new()),
            search_cache: cache(12 * 1024 * 1024, 60),
            detail_cache: cache(24 * 1024 * 1024, 900),
            // 章节图片列表基本不可变；24h 足够长，重启后重新拉取成本也可控。
            chapter_cache: cache(24 * 1024 * 1024, 86400),
        }
    }

    async fn cached(
        &self,
        cache: &Cache<String, Arc<CopyEntry>>,
        key: String,
        fut: impl std::future::Future<Output = Result<Value, String>> + Send,
    ) -> Result<Value, String> {
        cache
            .try_get_with(key, async move {
                let value = fut.await?;
                let size = serde_json::to_vec(&value).map(|x| x.len()).unwrap_or(4096) + 256;
                Ok::<Arc<CopyEntry>, String>(Arc::new(CopyEntry { size, value }))
            })
            .await
            .map(|x| x.value.clone())
            .map_err(|e| (*e).clone())
    }

    async fn fetch_results_ex(
        &self,
        method: Method,
        path: &str,
        query: Vec<(String, String)>,
        form: Option<Vec<(String, String)>>,
        token: Option<&str>,
    ) -> Result<Value, String> {
        let t = now();
        let mut bases = self.bases.as_ref().clone();
        bases.sort_by_key(|b| {
            self.fail
                .get(b)
                .map(|x| *x.value() > t)
                .unwrap_or(false)
        });
        let mut last = "no copy api route".to_string();
        for base in bases {
            let url = format!("{}/{}", base.trim_end_matches('/'), path.trim_start_matches('/'));
            let mut v = match copy_request_json(
                &self.http,
                method.clone(),
                &url,
                &query,
                form.as_deref(),
                token,
                false,
            )
            .await
            {
                Ok(x) => x,
                Err(e) => {
                    // 401/403 是账号态问题，不是镜像故障；继续轮四个镜像只会放大请求并误伤熔断。
                    if token.is_some() && (e.starts_with("HTTP 401") || e.starts_with("HTTP 403")) {
                        return Err(e);
                    }
                    last = e;
                    self.fail.insert(base.clone(), now() + 120);
                    continue;
                }
            };
            if i(v.get("code")) != 200 {
                let msg = s(v.get("message"));
                if anti_piracy(&msg) {
                    match copy_request_json(
                        &self.http,
                        method.clone(),
                        &url,
                        &query,
                        form.as_deref(),
                        token,
                        true,
                    )
                    .await
                    {
                        Ok(x) => v = x,
                        Err(e) => {
                            last = e;
                            self.fail.insert(base.clone(), now() + 120);
                            continue;
                        }
                    }
                }
            }
            if i(v.get("code")) != 200 {
                last = s(v.get("message"));
                if last.is_empty() {
                    last = "copy upstream business error".into()
                }
                // 业务错误通常与当前出口 IP/账号状态有关；不要在四个镜像间放大重试。
                return Err(last);
            }
            self.fail.remove(&base);
            return Ok(v.get("results").cloned().unwrap_or(json!({})));
        }
        Err(last)
    }

    async fn fetch_results(&self, path: &str, query: Vec<(String, String)>) -> Result<Value, String> {
        self.fetch_results_ex(Method::GET, path, query, None, None).await
    }

    async fn api(
        &self,
        cache: &Cache<String, Arc<CopyEntry>>,
        path: &str,
        query: Vec<(String, String)>,
    ) -> Result<Value, String> {
        let key = format!("{}?{}", path, canon_query(&query));
        self.cached(cache, key, self.fetch_results(path, query)).await
    }

    pub async fn search(&self, qstr: &str, page: i64) -> Result<Vec<Value>, String> {
        let page = page.max(1);
        let v = self
            .api(
                &self.search_cache,
                "/search/comic",
                vec![
                    ("limit".into(), PAGE_SIZE.to_string()),
                    ("offset".into(), ((page - 1) * PAGE_SIZE).to_string()),
                    ("q".into(), qstr.to_string()),
                    ("q_type".into(), String::new()),
                    ("platform".into(), "1".into()),
                ],
            )
            .await?;
        Ok(arr(v.get("list")).iter().filter_map(copy_summary).collect())
    }

    pub async fn comics(&self, theme: &str, ordering: &str, page: i64, limit: i64) -> Result<Vec<Value>, String> {
        let page = page.max(1);
        let limit = limit.clamp(1, 50);
        let mut q = vec![
            ("limit".into(), limit.to_string()),
            ("offset".into(), ((page - 1) * limit).to_string()),
            ("ordering".into(), ordering.to_string()),
            ("free_type".into(), "1".into()),
            ("platform".into(), "1".into()),
        ];
        if !theme.is_empty() && theme != "0" {
            q.push(("theme".into(), theme.to_string()));
        }
        let v = self.api(&self.search_cache, "/comics", q).await?;
        Ok(arr(v.get("list")).iter().filter_map(copy_summary).collect())
    }

    pub async fn ranks(&self, date_type: &str, page: i64) -> Result<Vec<Value>, String> {
        let page = page.max(1);
        let v = self
            .api(
                &self.search_cache,
                "/ranks",
                vec![
                    ("type".into(), "1".into()),
                    ("date_type".into(), date_type.to_string()),
                    ("limit".into(), PAGE_SIZE.to_string()),
                    ("offset".into(), ((page - 1) * PAGE_SIZE).to_string()),
                    ("audience_type".into(), "male".into()),
                    ("platform".into(), "3".into()),
                ],
            )
            .await?;
        let mut out = vec![];
        for row in arr(v.get("list")) {
            let comic = row.get("comic").cloned().unwrap_or(Value::Null);
            let item = if !s(comic.get("path_word")).is_empty() {
                comic
            } else {
                row.get("book").cloned().unwrap_or(Value::Null)
            };
            if let Some(x) = copy_summary(&item) {
                out.push(x)
            }
        }
        Ok(out)
    }

    pub async fn random(&self) -> Result<Vec<Value>, String> {
        // 热门前几千部里随机取一页：一次上游请求，避免为了 total 再额外打一发。
        let offset = {
            let mut rng = rand::rng();
            rng.random_range(0..2400) * PAGE_SIZE
        };
        let v = self
            .api(
                &self.search_cache,
                "/comics",
                vec![
                    ("limit".into(), "10".into()),
                    ("offset".into(), offset.to_string()),
                    ("ordering".into(), "-popular".into()),
                    ("free_type".into(), "1".into()),
                    ("platform".into(), "1".into()),
                ],
            )
            .await?;
        Ok(arr(v.get("list")).iter().filter_map(copy_summary).collect())
    }

    async fn detail_raw(&self, comic: &str) -> Result<Value, String> {
        self.api(
            &self.detail_cache,
            &format!("/comic2/{comic}"),
            vec![("platform".into(), "1".into())],
        )
        .await
    }

    async fn group_chapters(&self, comic: &str, group: &str) -> Result<Value, String> {
        self.api(
            &self.detail_cache,
            &format!("/comic/{comic}/group/{group}/chapters"),
            vec![("limit".into(), "500".into()), ("offset".into(), "0".into())],
        )
        .await
    }

    pub async fn comic_detail(&self, comic: &str) -> Result<Value, String> {
        let raw = self.detail_raw(comic).await?;
        let c = raw.get("comic").cloned().unwrap_or(raw.clone());
        let mut groups = vec![];
        let gv = raw.get("groups").cloned().or(c.get("groups").cloned()).unwrap_or(Value::Null);
        match gv {
            Value::Array(xs) => {
                for x in xs {
                    groups.push((s(x.get("name")), s(x.get("path_word"))))
                }
            }
            Value::Object(m) => {
                for (_, x) in m {
                    groups.push((s(x.get("name")), s(x.get("path_word"))))
                }
            }
            _ => {}
        }
        groups.retain(|(_, p)| !p.is_empty());
        let futs = groups.iter().map(|(_, gp)| {
            let me = self.clone();
            let comic = comic.to_string();
            let gp = gp.clone();
            async move { me.group_chapters(&comic, &gp).await }
        });
        let results = join_all(futs).await;
        let mut chapters = vec![];
        let mut seen = std::collections::HashSet::new();
        for ((gname, _), res) in groups.iter().zip(results) {
            let Ok(v) = res else { continue };
            for ch in arr(v.get("list")) {
                let uuid = s(ch.get("uuid"));
                if uuid.is_empty() || !seen.insert(uuid.clone()) {
                    continue;
                }
                let order = chapters.len() as i64;
                let mut title = s(ch.get("name"));
                if title.is_empty() {
                    title = format!("第 {} 话", order + 1)
                }
                if !gname.is_empty() && !matches!(gname.as_str(), "default" | "默认" | "默認") {
                    title = format!("{gname} · {title}")
                }
                chapters.push(json!({"id":format!("{comic}:{uuid}"),"title":title,"order":order}));
            }
        }
        if chapters.is_empty() {
            return Err("拷贝漫画章节列表暂时取不到".into());
        }
        let author = arr(c.get("author"))
            .iter()
            .map(|x| s(x.get("name")))
            .filter(|x| !x.is_empty())
            .collect::<Vec<_>>()
            .join(", ");
        let status = s(c.pointer("/status/display"));
        let reclass = s(c.pointer("/reclass/display"));
        let category = if !reclass.is_empty() { reclass } else { status };
        Ok(json!({
            "source":"copy",
            "comic_id":comic,
            "title":s(c.get("name")),
            "author":author,
            "cover_url":s(c.get("cover")),
            "description":s(c.get("brief")),
            "tags":tags(c.get("theme")),
            "category":category,
            "is_favorite":false,
            "chapters":chapters,
        }))
    }

    async fn chapter_content(&self, comic: &str, uuid: &str) -> Result<Value, String> {
        let p2 = format!("/comic/{comic}/chapter2/{uuid}");
        let q = vec![("platform".into(), "1".into())];
        match self.api(&self.chapter_cache, &p2, q.clone()).await {
            Ok(v) => Ok(v),
            Err(e) if e.contains("HTTP 404") => {
                let p1 = format!("/comic/{comic}/chapter/{uuid}");
                self.api(&self.chapter_cache, &p1, q).await
            }
            Err(e) => Err(e),
        }
    }

    pub async fn chapter_detail(&self, key: &str) -> Result<Value, String> {
        let Some((comic, uuid)) = key.split_once(':') else {
            return Err("拷贝漫画章节 id 无效".into());
        };
        let raw = self.chapter_content(comic, uuid).await?;
        let ch = raw.get("chapter").cloned().unwrap_or(raw.clone());
        let contents = arr(ch.get("contents"));
        let words = arr(ch.get("words"));
        let mut rows = vec![];
        for (idx, x) in contents.iter().enumerate() {
            rows.push((idx, i(words.get(idx)), s(x.get("url"))));
        }
        rows.retain(|x| !x.2.is_empty());
        if rows.len() == words.len() && rows.iter().all(|x| x.1 != 0 || words.len() == 1) {
            rows.sort_by_key(|x| (x.1, x.0));
        }
        let images = rows
            .iter()
            .enumerate()
            .map(|(idx, (_, _, url))| {
                let ext = url
                    .rsplit('/')
                    .next()
                    .and_then(|x| x.rsplit('.').next())
                    .filter(|x| x.len() <= 5 && x.chars().all(|c| c.is_ascii_alphanumeric()))
                    .unwrap_or("jpg");
                let name = format!("{:04}.{ext}", idx + 1);
                json!({"name":name,"url":url,"fallback_url":proxy_url(url)})
            })
            .collect::<Vec<_>>();
        if images.is_empty() {
            return Err("本章图片暂时取不到".into());
        }
        Ok(json!({
            "source":"copy",
            "chapter_id":key,
            "title":s(ch.get("name")),
            "images":images,
            "raw":{"scramble_id":"0","album_id":comic,"photo_id":key,"title":s(ch.get("name"))},
        }))
    }
    async fn auth_results(
        &self,
        path: &str,
        form: Vec<(String, String)>,
    ) -> Result<Value, String> {
        let t = now();
        let mut bases = self.bases.as_ref().clone();
        bases.sort_by_key(|b| {
            self.fail
                .get(b)
                .map(|x| *x.value() > t)
                .unwrap_or(false)
        });
        let mut last = "no copy api route".to_string();
        for base in bases {
            let v = match copy_auth_request_json(&base, path, &form).await {
                Ok(x) => x,
                Err(e) => {
                    last = e;
                    self.fail.insert(base.clone(), now() + 120);
                    continue;
                }
            };
            if i(v.get("code")) != 200 {
                // 注册/登录业务错误与出口 IP、账号或凭据有关，不应在镜像间放大重试。
                let msg = s(v.get("message"));
                return Err(if msg.is_empty() {
                    "copy upstream auth business error".into()
                } else {
                    msg
                });
            }
            self.fail.remove(&base);
            return Ok(v.get("results").cloned().unwrap_or(json!({})));
        }
        Err(last)
    }

    pub async fn register(&self, username: &str, password: &str) -> Result<(), String> {
        // copymanga 公开注册接口：明文密码表单 + source=freeSite。
        // 与登录不同，这里 password 不做加盐 Base64 变换。
        self.auth_results(
            "/register",
            vec![
                ("username".into(), username.to_string()),
                ("password".into(), password.to_string()),
                ("source".into(), "freeSite".into()),
            ],
        )
        .await?;
        Ok(())
    }

    pub async fn login(&self, username: &str, password: &str) -> Result<Value, String> {
        // 新版拷贝登录要求随机四位 salt，并同时提交 source/version/platform；
        // 旧式固定 1729 且缺少字段时会返回 code=200 但 token=null 的伪成功。
        let salt = rand::rng().random_range(1000..=9999).to_string();
        let encoded = general_purpose::STANDARD.encode(format!("{password}-{salt}").as_bytes());
        let form = vec![
            ("username".into(), username.to_string()),
            ("password".into(), encoded),
            ("salt".into(), salt),
            ("source".into(), "freeSite".into()),
            ("version".into(), "2025.05.09".into()),
            ("platform".into(), "1".into()),
        ];
        let v = self.auth_results("/login", form).await?;
        if s(v.get("token")).is_empty() {
            return Err("拷贝漫画登录成功但未返回 token".into());
        }
        Ok(v)
    }

    pub async fn member_info(&self, token: &str) -> Result<Value, String> {
        self.fetch_results_ex(
            Method::GET,
            "/member/info",
            vec![("platform".into(), "1".into())],
            None,
            Some(token),
        )
        .await
    }

    pub async fn comic_uuid(&self, comic: &str) -> Result<String, String> {
        let raw = self.detail_raw(comic).await?;
        let c = raw.get("comic").cloned().unwrap_or(raw);
        let uuid = s(c.get("uuid"));
        if uuid.is_empty() {
            Err("拷贝漫画 uuid 暂时取不到".into())
        } else {
            Ok(uuid)
        }
    }

    pub async fn favorite_collect_id_cached(&self, token: &str, comic: &str) -> Result<Option<i64>, String> {
        let key = fav_query_key(token, comic);
        if let Some(v) = FAV_QUERY_CACHE.get(&key) {
            return Ok(v);
        }
        let v = self.favorite_collect_id(token, comic).await?;
        FAV_QUERY_CACHE.insert(key, v);
        Ok(v)
    }

    pub fn favorite_cache_set(token: &str, comic: &str, collect: Option<i64>) {
        FAV_QUERY_CACHE.insert(fav_query_key(token, comic), collect);
    }

    pub async fn favorite_collect_id(&self, token: &str, comic: &str) -> Result<Option<i64>, String> {
        let v = self
            .fetch_results_ex(
                Method::GET,
                &format!("/comic2/{comic}/query"),
                vec![("platform".into(), "1".into())],
                None,
                Some(token),
            )
            .await?;
        let collect = i(v.get("collect"));
        Ok((collect > 0).then_some(collect))
    }

    pub async fn add_favorite(&self, token: &str, comic: &str) -> Result<(), String> {
        let uuid = self.comic_uuid(comic).await?;
        self.fetch_results_ex(
            Method::POST,
            "/member/collect/comic",
            vec![("platform".into(), "1".into())],
            Some(vec![
                ("comic_id".into(), uuid),
                ("is_collect".into(), "1".into()),
            ]),
            Some(token),
        )
        .await?;
        Ok(())
    }

    pub async fn remove_favorite(&self, token: &str, comic: &str) -> Result<(), String> {
        let Some(collect) = self.favorite_collect_id(token, comic).await? else {
            return Ok(());
        };
        self.fetch_results_ex(
            Method::DELETE,
            "/member/collect/comics",
            vec![("platform".into(), "1".into())],
            Some(vec![("ids".into(), collect.to_string())]),
            Some(token),
        )
        .await?;
        Ok(())
    }

    pub async fn favorites(&self, token: &str, page: i64) -> Result<Value, String> {
        let page = page.max(1);
        let limit = 21i64;
        let v = self
            .fetch_results_ex(
                Method::GET,
                "/member/collect/comics",
                vec![
                    ("limit".into(), limit.to_string()),
                    ("offset".into(), ((page - 1) * limit).to_string()),
                    ("free_type".into(), "1".into()),
                    ("ordering".into(), "-datetime_updated".into()),
                    ("platform".into(), "1".into()),
                ],
                None,
                Some(token),
            )
            .await?;
        let mut items = vec![];
        for row in arr(v.get("list")) {
            let comic = row.get("comic").cloned().unwrap_or(Value::Null);
            if let Some(mut x) = copy_summary(&comic) {
                if let Some(obj) = x.as_object_mut() {
                    obj.insert("collect_id".into(), row.get("uuid").cloned().unwrap_or(Value::Null));
                }
                items.push(x);
            }
        }
        let total = i(v.get("total"));
        let page_size = i(v.get("limit")).max(limit);
        let pages = if total > 0 {
            ((total + page_size - 1) / page_size).max(1)
        } else {
            page + i64::from(items.len() as i64 >= page_size)
        };
        Ok(json!({"items":items,"folders":[],"pages":pages,"total":total}))
    }

    pub async fn comments(&self, comic: &str, page: i64) -> Result<Value, String> {
        let uuid = self.comic_uuid(comic).await?;
        let page = page.max(1);
        let limit = 10i64;
        let v = self
            .api(
                &self.search_cache,
                "/comments",
                vec![
                    ("comic_id".into(), uuid),
                    ("reply_id".into(), String::new()),
                    ("limit".into(), limit.to_string()),
                    ("offset".into(), ((page - 1) * limit).to_string()),
                    ("platform".into(), "1".into()),
                ],
            )
            .await?;
        let list = arr(v.get("list"))
            .iter()
            .map(|x| {
                let content = s(x.get("comment"))
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ");
                json!({
                    "CID":s(x.get("id")),
                    "nickname":s(x.get("user_name")),
                    "username":s(x.get("user_name")),
                    "avatar":Value::Null,
                    "content":content,
                    "created_at":s(x.get("create_at")),
                    "likes":0,
                    "reply_count":i(x.get("count")),
                    "replys":[],
                })
            })
            .collect::<Vec<_>>();
        Ok(json!({"list":list,"total":i(v.get("total"))}))
    }
}

pub fn copy_summary(item: &Value) -> Option<Value> {
    let m = item.as_object()?;
    let id = s(m.get("path_word"));
    if id.is_empty() {
        return None;
    }
    let popular = i(m.get("popular"));
    Some(json!({
        "source":"copy",
        "comic_id":id,
        "title":s(m.get("name")),
        "author":arr(m.get("author")).iter().map(|x|s(x.get("name"))).filter(|x|!x.is_empty()).collect::<Vec<_>>().join(", "),
        "cover_url":s(m.get("cover")),
        "tags":tags(m.get("theme")),
        "category":theme_name(m.get("theme")),
        "views":popular,
        "likes":popular,
    }))
}

pub fn copy_categories() -> Value {
    let cats = [
        ("aiqing","爱情"),("huanlexiang","欢乐向"),("maoxian","冒险"),("qihuan","奇幻"),
        ("baihe","百合"),("xiaoyuan","校园"),("kehuan","科幻"),("dongfang","东方"),
        ("danmei","耽美"),("shenghuo","生活"),("gedou","格斗"),("qingxiaoshuo","轻小说"),
        ("xuanyi","悬疑"),("mengxi","萌系"),("zhiyu","治愈"),("gaoxiao","搞笑"),
        ("weiniang","伪娘"),("mohuan","魔幻"),("rexue","热血"),("hougong","后宫"),
        ("jingsong","惊悚"),("yishijie","异世界"),("zhanzheng","战争"),("lishi","历史"),
        ("dushi","都市"),("chuanyue","穿越"),("chongsheng","重生"),("kongbu","恐怖"),
        ("shengcun","生存"),("wuxia","武侠"),("xianxia","仙侠"),("wuxiuzheng","无修正"),
    ];
    json!(cats.iter().map(|(id,title)| json!({"id":id,"title":title})).collect::<Vec<_>>())
}
