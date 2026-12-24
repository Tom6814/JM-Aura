use crate::util::{arr, i, s, tags};
use futures::future::join_all;
use moka::future::Cache;
use rand::Rng;
use reqwest::Client;
use serde_json::{json, Value};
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

fn anti_piracy(msg: &str) -> bool {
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
    url: &str,
    query: &[(String, String)],
    app_fallback: bool,
) -> Result<Value, String> {
    let mut req = http.get(url).query(query).timeout(Duration::from_secs(8));
    if app_fallback {
        req = req
            .header("Accept", "application/json")
            .header("version", "2025.05.09")
            .header("Origin", "https://2025copy.com")
            .header("region", "0")
            .header("webp", "0")
            .header("platform", "1")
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
    let resp = req.send().await.map_err(|e| e.to_string())?;
    let status = resp.status();
    let body = resp.bytes().await.map_err(|e| e.to_string())?;
    if !status.is_success() {
        return Err(format!("HTTP {status}"));
    }
    serde_json::from_slice(&body).map_err(|e| e.to_string())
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
            http: Client::builder()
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

    async fn fetch_results(&self, path: &str, query: Vec<(String, String)>) -> Result<Value, String> {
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
            let mut v = match copy_request_json(&self.http, &url, &query, false).await {
                Ok(x) => x,
                Err(e) => {
                    last = e;
                    self.fail.insert(base.clone(), now() + 120);
                    continue;
                }
            };
            if i(v.get("code")) != 200 {
                let msg = s(v.get("message"));
                if anti_piracy(&msg) {
                    match copy_request_json(&self.http, &url, &query, true).await {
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
