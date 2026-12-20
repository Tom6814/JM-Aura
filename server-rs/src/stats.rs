use crate::{state::Store, util::now};
use dashmap::DashMap;
use serde_json::{json, Value};
use std::{
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

const STATS_FILE: &str = "stats_counters.json";
const LAT_BUCKETS: [u64; 12] = [1, 2, 5, 10, 20, 50, 100, 200, 500, 1000, 2000, 5000];
const MAX_WORK_KEYS: usize = 5_000;
const MAX_SEARCH_KEYS: usize = 1_000;

#[derive(Clone, Copy)]
pub enum WorkEvent {
    Detail,
    Read,
    Download,
}

#[derive(Default)]
struct Count3 {
    detail: AtomicU64,
    read: AtomicU64,
    download: AtomicU64,
}
impl Count3 {
    fn add(&self, kind: WorkEvent) {
        match kind {
            WorkEvent::Detail => self.detail.fetch_add(1, Ordering::Relaxed),
            WorkEvent::Read => self.read.fetch_add(1, Ordering::Relaxed),
            WorkEvent::Download => self.download.fetch_add(1, Ordering::Relaxed),
        };
    }
    fn vals(&self) -> (u64, u64, u64) {
        (
            self.detail.load(Ordering::Relaxed),
            self.read.load(Ordering::Relaxed),
            self.download.load(Ordering::Relaxed),
        )
    }
}

struct WorkStat {
    title: parking_lot::RwLock<String>,
    total: Count3,
    hours: DashMap<i64, Count3>,
    last_seen: AtomicU64,
}
impl WorkStat {
    fn new(title: &str) -> Self {
        Self {
            title: parking_lot::RwLock::new(title.chars().take(120).collect()),
            total: Count3::default(),
            hours: DashMap::new(),
            last_seen: AtomicU64::new(now() as u64),
        }
    }
}

#[derive(Default)]
struct GroupStat {
    total: AtomicU64,
    errors: AtomicU64,
    latency_ms: AtomicU64,
}

#[derive(Default)]
struct CpuSample {
    at: f64,
    cpu: f64,
}

pub struct Stats {
    collect: bool,
    started_at: i64,
    total_requests: AtomicU64,
    total_errors: AtomicU64,
    latency_sum_ms: AtomicU64,
    latency_buckets: [AtomicU64; 13],
    request_seconds: DashMap<i64, AtomicU64>,
    groups: DashMap<&'static str, GroupStat>,
    works: DashMap<String, WorkStat>,
    searches: DashMap<String, AtomicU64>,
    cpu: Mutex<CpuSample>,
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

fn au(v: u64) -> AtomicU64 {
    AtomicU64::new(v)
}

impl Stats {
    pub fn new(store: &Store) -> Arc<Self> {
        let st = Arc::new(Self {
            collect: dashboard_enabled(),
            started_at: now(),
            total_requests: AtomicU64::new(0),
            total_errors: AtomicU64::new(0),
            latency_sum_ms: AtomicU64::new(0),
            latency_buckets: std::array::from_fn(|_| AtomicU64::new(0)),
            request_seconds: DashMap::new(),
            groups: DashMap::new(),
            works: DashMap::new(),
            searches: DashMap::new(),
            cpu: Mutex::new(CpuSample::default()),
        });
        st.load(store);
        st
    }

    fn load(&self, store: &Store) {
        let v = store.doc(STATS_FILE);
        self.total_requests.store(
            v.get("total_requests")
                .and_then(|x| x.as_u64())
                .unwrap_or(0),
            Ordering::Relaxed,
        );
        self.total_errors.store(
            v.get("total_errors").and_then(|x| x.as_u64()).unwrap_or(0),
            Ordering::Relaxed,
        );
        self.latency_sum_ms.store(
            v.get("latency_sum_ms")
                .and_then(|x| x.as_u64())
                .unwrap_or(0),
            Ordering::Relaxed,
        );
        if let Some(a) = v.get("latency_buckets").and_then(|x| x.as_array()) {
            for (i, x) in a.iter().take(13).enumerate() {
                self.latency_buckets[i].store(x.as_u64().unwrap_or(0), Ordering::Relaxed);
            }
        }
        if let Some(m) = v.get("works").and_then(|x| x.as_object()) {
            for (key, x) in m.iter().take(MAX_WORK_KEYS) {
                let ws = WorkStat::new(x.get("title").and_then(|y| y.as_str()).unwrap_or(""));
                ws.total.detail.store(
                    x.get("detail").and_then(|y| y.as_u64()).unwrap_or(0),
                    Ordering::Relaxed,
                );
                ws.total.read.store(
                    x.get("read").and_then(|y| y.as_u64()).unwrap_or(0),
                    Ordering::Relaxed,
                );
                ws.total.download.store(
                    x.get("download").and_then(|y| y.as_u64()).unwrap_or(0),
                    Ordering::Relaxed,
                );
                ws.last_seen.store(
                    x.get("last_seen").and_then(|y| y.as_u64()).unwrap_or(0),
                    Ordering::Relaxed,
                );
                if let Some(hours) = x.get("hours").and_then(|y| y.as_object()) {
                    for (hk, hv) in hours {
                        if let Ok(h) = hk.parse::<i64>() {
                            let c = Count3::default();
                            c.detail.store(
                                hv.get("detail").and_then(|y| y.as_u64()).unwrap_or(0),
                                Ordering::Relaxed,
                            );
                            c.read.store(
                                hv.get("read").and_then(|y| y.as_u64()).unwrap_or(0),
                                Ordering::Relaxed,
                            );
                            c.download.store(
                                hv.get("download").and_then(|y| y.as_u64()).unwrap_or(0),
                                Ordering::Relaxed,
                            );
                            ws.hours.insert(h, c);
                        }
                    }
                }
                self.works.insert(key.clone(), ws);
            }
        }
        if let Some(m) = v.get("searches").and_then(|x| x.as_object()) {
            for (q, n) in m.iter().take(MAX_SEARCH_KEYS) {
                self.searches.insert(q.clone(), au(n.as_u64().unwrap_or(0)));
            }
        }
    }

    pub fn spawn_persist(self: &Arc<Self>, store: Store) {
        if !self.collect {
            return;
        }
        let me = self.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(60)).await;
                let snap = me.persisted_json();
                store.update(STATS_FILE, json!({"v":1}), true, |d| *d = snap);
            }
        });
    }

    fn persisted_json(&self) -> Value {
        let mut works = serde_json::Map::new();
        for e in self.works.iter() {
            let (d, r, x) = e.total.vals();
            let mut hours = serde_json::Map::new();
            for h in e.hours.iter() {
                let (hd, hr, hx) = h.vals();
                hours.insert(
                    h.key().to_string(),
                    json!({"detail":hd,"read":hr,"download":hx}),
                );
            }
            works.insert(
                e.key().clone(),
                json!({
                    "title": e.title.read().clone(),
                    "detail": d,
                    "read": r,
                    "download": x,
                    "last_seen": e.last_seen.load(Ordering::Relaxed),
                    "hours": hours,
                }),
            );
        }
        let mut searches = serde_json::Map::new();
        for e in self.searches.iter() {
            searches.insert(e.key().clone(), json!(e.value().load(Ordering::Relaxed)));
        }
        json!({
            "v": 1,
            "saved_at": now(),
            "total_requests": self.total_requests.load(Ordering::Relaxed),
            "total_errors": self.total_errors.load(Ordering::Relaxed),
            "latency_sum_ms": self.latency_sum_ms.load(Ordering::Relaxed),
            "latency_buckets": self.latency_buckets.iter().map(|x| x.load(Ordering::Relaxed)).collect::<Vec<_>>(),
            "works": works,
            "searches": searches,
        })
    }

    pub fn record_request(&self, path: &str, status: u16, elapsed: Duration) {
        if !self.collect {
            return;
        }
        let ms = elapsed.as_millis().min(u128::from(u64::MAX)) as u64;
        self.total_requests.fetch_add(1, Ordering::Relaxed);
        if status >= 500 {
            self.total_errors.fetch_add(1, Ordering::Relaxed);
        }
        self.latency_sum_ms.fetch_add(ms, Ordering::Relaxed);
        let idx = LAT_BUCKETS.iter().position(|x| ms <= *x).unwrap_or(12);
        self.latency_buckets[idx].fetch_add(1, Ordering::Relaxed);
        let sec = now();
        if let Some(x) = self.request_seconds.get(&sec) {
            x.value().fetch_add(1, Ordering::Relaxed);
        } else {
            self.request_seconds.insert(sec, au(1));
        }
        let group = path_group(path);
        if self.groups.get(&group).is_none() {
            self.groups.insert(group, GroupStat::default());
        }
        if let Some(g) = self.groups.get(&group) {
            g.total.fetch_add(1, Ordering::Relaxed);
            if status >= 500 {
                g.errors.fetch_add(1, Ordering::Relaxed);
            }
            g.latency_ms.fetch_add(ms, Ordering::Relaxed);
        }
        if sec % 16 == 0 {
            self.request_seconds.retain(|k, _| *k >= sec - 180);
        }
    }

    pub fn record_search(&self, source: &str, keyword: &str) {
        if !self.collect {
            return;
        }
        let q = keyword
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(64)
            .collect::<String>();
        if q.is_empty() {
            return;
        }
        let key = format!("{source}:{q}");
        if let Some(x) = self.searches.get(&key) {
            x.value().fetch_add(1, Ordering::Relaxed);
        } else {
            if self.searches.len() >= MAX_SEARCH_KEYS {
                self.searches.clear();
            }
            self.searches.insert(key, au(1));
        }
    }

    pub fn title_work(&self, source: &str, id: &str, title: &str) {
        if title.trim().is_empty() || id.trim().is_empty() {
            return;
        }
        let source = if source == "bika" { "bika" } else { "jm" };
        let key = format!("{source}:{id}");
        if let Some(ws) = self.works.get(&key) {
            *ws.title.write() = title.chars().take(120).collect();
        }
    }

    pub fn record_work(&self, source: &str, id: &str, kind: WorkEvent, title: &str) {
        if !self.collect {
            return;
        }
        let id = id.trim();
        if id.is_empty() || id.len() > 96 {
            return;
        }
        let source = if source == "bika" { "bika" } else { "jm" };
        let key = format!("{source}:{id}");
        if self.works.get(&key).is_none() {
            if self.works.len() >= MAX_WORK_KEYS {
                let cutoff = now() - 7 * 86400;
                self.works
                    .retain(|_, v| v.last_seen.load(Ordering::Relaxed) as i64 >= cutoff);
            }
            if self.works.len() < MAX_WORK_KEYS {
                self.works.insert(key.clone(), WorkStat::new(title));
            }
        }
        let Some(ws) = self.works.get(&key) else {
            return;
        };
        if !title.trim().is_empty() {
            let short = title.chars().take(120).collect::<String>();
            if *ws.title.read() != short {
                *ws.title.write() = short;
            }
        }
        ws.total.add(kind);
        ws.last_seen.store(now() as u64, Ordering::Relaxed);
        let hour = now() / 3600;
        if ws.hours.get(&hour).is_none() {
            ws.hours.insert(hour, Count3::default());
            let cutoff = hour - 26;
            ws.hours.retain(|h, _| *h >= cutoff);
        }
        if let Some(c) = ws.hours.get(&hour) {
            c.add(kind);
        };
    }

    fn request_count_since(&self, cutoff: i64) -> u64 {
        self.request_seconds
            .iter()
            .filter(|e| *e.key() >= cutoff)
            .map(|e| e.value().load(Ordering::Relaxed))
            .sum()
    }

    fn cpu_rss(&self) -> (u64, f64) {
        let rss = std::fs::read_to_string("/proc/self/status")
            .ok()
            .and_then(|x| {
                x.lines()
                    .find(|l| l.starts_with("VmRSS:"))
                    .and_then(|l| l.split_whitespace().nth(1)?.parse::<u64>().ok())
            })
            .unwrap_or(0)
            * 1024;
        let cpu = (|| {
            let stat = std::fs::read_to_string("/proc/self/stat").ok()?;
            let tail = stat.rsplit_once(") ")?.1;
            let f = tail.split_whitespace().collect::<Vec<_>>();
            let utime = f.get(11)?.parse::<u64>().ok()?;
            let stime = f.get(12)?.parse::<u64>().ok()?;
            let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) }.max(1) as f64;
            let cpu = (utime + stime) as f64 / ticks;
            let uptime = std::fs::read_to_string("/proc/uptime")
                .ok()?
                .split_whitespace()
                .next()?
                .parse::<f64>()
                .ok()?;
            let mut g = self.cpu.lock().unwrap_or_else(|e| e.into_inner());
            let pct = if g.at > 0.0 && uptime > g.at {
                ((cpu - g.cpu).max(0.0) / (uptime - g.at).max(0.001)) * 100.0
            } else {
                0.0
            };
            *g = CpuSample { at: uptime, cpu };
            Some(pct)
        })()
        .unwrap_or(0.0);
        (rss, cpu)
    }

    pub fn snapshot(&self, online: &DashMap<String, i64>, cache: Value, downloads: usize) -> Value {
        let t = now();
        let mut active_2m = 0u64;
        let mut active_5m = 0u64;
        let mut active_30m = 0u64;
        let mut guests = 0u64;
        let mut logged = 0u64;
        let mut logged_accounts = std::collections::HashSet::new();
        for e in online.iter() {
            let ts = *e.value();
            if ts >= t - 120 {
                active_2m += 1;
            }
            if ts >= t - 300 {
                active_5m += 1;
            }
            if ts >= t - 1800 {
                active_30m += 1;
                if e.key().starts_with("g:") {
                    guests += 1;
                } else {
                    logged += 1;
                    logged_accounts.insert(e.key().clone());
                }
            }
        }
        let total = self.total_requests.load(Ordering::Relaxed).max(1);
        let mut cum = 0u64;
        let mut p95 = 0u64;
        for (i, b) in self.latency_buckets.iter().enumerate() {
            cum += b.load(Ordering::Relaxed);
            if cum * 100 >= total * 95 {
                p95 = LAT_BUCKETS.get(i).copied().unwrap_or(5000);
                break;
            }
        }
        let mut groups = self
            .groups
            .iter()
            .map(|e| {
                let n = e.total.load(Ordering::Relaxed);
                json!({
                    "group": e.key(),
                    "requests": n,
                    "errors": e.errors.load(Ordering::Relaxed),
                    "avg_ms": if n>0 { e.latency_ms.load(Ordering::Relaxed)/n } else {0},
                })
            })
            .collect::<Vec<_>>();
        groups.sort_by_key(|x| -(x.get("requests").and_then(|v| v.as_u64()).unwrap_or(0) as i64));

        let hour = t / 3600;
        let mut works = self
            .works
            .iter()
            .map(|e| {
                let (detail, read, download) = e.total.vals();
                let mut d24 = 0u64;
                let mut r24 = 0u64;
                let mut x24 = 0u64;
                for h in e.hours.iter() {
                    if *h.key() >= hour - 23 {
                        let (d, r, x) = h.vals();
                        d24 += d;
                        r24 += r;
                        x24 += x;
                    }
                }
                json!({
                    "key": e.key(),
                    "source": e.key().split(':').next().unwrap_or(""),
                    "id": e.key().split_once(':').map(|x| x.1).unwrap_or(""),
                    "title": e.title.read().clone(),
                    "detail_total": detail,
                    "read_total": read,
                    "download_total": download,
                    "detail_24h": d24,
                    "read_24h": r24,
                    "download_24h": x24,
                    "total_24h": d24 + r24 + x24,
                    "last_seen": e.last_seen.load(Ordering::Relaxed),
                })
            })
            .collect::<Vec<_>>();
        works.sort_by_key(|x| -(x.get("total_24h").and_then(|v| v.as_u64()).unwrap_or(0) as i64));
        works.truncate(30);
        let mut searches = self
            .searches
            .iter()
            .map(|e| json!({"key":e.key(),"count":e.value().load(Ordering::Relaxed)}))
            .collect::<Vec<_>>();
        searches.sort_by_key(|x| -(x.get("count").and_then(|v| v.as_u64()).unwrap_or(0) as i64));
        searches.truncate(30);
        let (rss, cpu) = self.cpu_rss();
        json!({
            "generated_at": t,
            "started_at": self.started_at,
            "online": {
                "active_2m": active_2m,
                "active_5m": active_5m,
                "active_30m": active_30m,
                "guest_sessions_30m": guests,
                "logged_sessions_30m": logged,
                "logged_accounts_30m": logged_accounts.len(),
            },
            "requests": {
                "total": self.total_requests.load(Ordering::Relaxed),
                "errors": self.total_errors.load(Ordering::Relaxed),
                "rps_10s": self.request_count_since(t-10) as f64 / 10.0,
                "rps_60s": self.request_count_since(t-60) as f64 / 60.0,
                "avg_ms": self.latency_sum_ms.load(Ordering::Relaxed)/total,
                "p95_ms": p95,
                "groups": groups,
            },
            "process": {"rss_bytes":rss,"cpu_percent":cpu,"downloads":downloads},
            "cache": cache,
            "top_works": works,
            "top_searches": searches,
        })
    }
}

fn path_group(path: &str) -> &'static str {
    if path.starts_with("/api/chapter_image") {
        "chapter_image"
    } else if path.starts_with("/api/image-proxy") || path.starts_with("/img/proxy") {
        "image_proxy"
    } else if path.starts_with("/api/v2/") {
        if path.contains("/search") {
            "api_search"
        } else if path.contains("/comic/") {
            "api_comic"
        } else if path.contains("/chapter/") {
            "api_chapter"
        } else if path.contains("/download/") {
            "api_download"
        } else {
            "api_v2_other"
        }
    } else if path.starts_with("/api/sliverwhale") {
        "admin_api"
    } else if path.starts_with("/api/") {
        "api_other"
    } else if path.starts_with("/assets/") || path.contains('.') {
        "static"
    } else {
        "spa"
    }
}
