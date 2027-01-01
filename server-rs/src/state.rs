use crate::util::now;
use base64::{engine::general_purpose, Engine as _};
use dashmap::DashMap;
use moka::sync::Cache as SyncCache;
use parking_lot::RwLock;
use rand::RngCore;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc,
    },
    time::Duration,
};

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

pub fn data_dir() -> PathBuf {
    if let Some(v) = std::env::var("JM_AURA_DATA_DIR")
        .ok()
        .filter(|x| !x.trim().is_empty())
    {
        return PathBuf::from(v);
    }
    // 与旧 Go 版一致：传统部署常把运行态放在 backend/config。
    // 迁移时不能因为二进制工作目录不同而误建一套空白 config。
    if Path::new("backend/config").is_dir() {
        return PathBuf::from("backend/config");
    }
    PathBuf::from("config")
}

#[derive(Clone)]
pub struct Store {
    inner: Arc<Inner>,
}
struct Inner {
    dir: PathBuf,
    docs: DashMap<String, Value>,
    dirty: DashMap<String, ()>,
    write_mu: RwLock<()>,
    sessions: DashMap<String, (String, i64)>,
    sessions_loaded: AtomicBool,
    cookies_cache: SyncCache<String, Arc<HashMap<String, String>>>,
    oauth_codes: SyncCache<String, Value>,
}

fn atomic_write_bytes(p: &Path, b: &[u8]) {
    if let Some(d) = p.parent() {
        let _ = fs::create_dir_all(d);
    }
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let file_name = p.file_name().and_then(|x| x.to_str()).unwrap_or("data");
    let tmp = p.with_file_name(format!(".{file_name}.tmp.{pid}.{seq}"));
    if fs::write(&tmp, b).is_ok() {
        if fs::rename(&tmp, p).is_err() {
            let _ = fs::remove_file(&tmp);
        }
    } else {
        let _ = fs::remove_file(&tmp);
    }
}

impl Store {
    pub fn new() -> Self {
        Self::with_dir(data_dir())
    }
    pub fn with_dir(dir: PathBuf) -> Self {
        let st = Store {
            inner: Arc::new(Inner {
                dir,
                docs: DashMap::new(),
                dirty: DashMap::new(),
                write_mu: RwLock::new(()),
                sessions: DashMap::new(),
                sessions_loaded: AtomicBool::new(false),
                cookies_cache: SyncCache::builder()
                    .max_capacity(4096)
                    .time_to_idle(Duration::from_secs(1800))
                    .build(),
                oauth_codes: SyncCache::builder()
                    .max_capacity(4096)
                    .time_to_live(Duration::from_secs(600))
                    .build(),
            }),
        };
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let c = st.clone();
            handle.spawn(async move {
                let mut tick = 0u64;
                loop {
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    tick = tick.wrapping_add(1);
                    let c2 = c.clone();
                    let _ = tokio::task::spawn_blocking(move || {
                        c2.flush_dirty();
                        if tick % 30 == 0 {
                            c2.prune_expired_sessions();
                        }
                    })
                    .await;
                }
            });
        }
        st
    }
    pub fn issue_oauth_code(&self, record: Value) -> String {
        let code = random_b64(32);
        self.inner.oauth_codes.insert(code.clone(), record);
        code
    }
    pub fn take_oauth_code(&self, code: &str) -> Option<Value> {
        self.inner.oauth_codes.remove(code)
    }
    pub fn path(&self, rel: &str) -> PathBuf {
        let p = Path::new(rel);
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            self.inner.dir.join(rel)
        }
    }
    fn ensure_loaded(&self, file: &str) {
        if self.inner.docs.contains_key(file) {
            return;
        }
        let v = fs::read_to_string(self.path(file))
            .ok()
            .and_then(|b| serde_json::from_str(&b).ok())
            .unwrap_or_else(|| json!({}));
        self.inner.docs.entry(file.to_string()).or_insert(v);
    }
    fn load_file(&self, file: &str) -> Value {
        self.ensure_loaded(file);
        self.inner
            .docs
            .get(file)
            .map(|v| v.clone())
            .unwrap_or_else(|| json!({}))
    }
    pub fn doc(&self, file: &str) -> Value {
        self.load_file(file)
    }
    pub fn read_doc<R>(&self, file: &str, f: impl FnOnce(&Value) -> R) -> R {
        self.ensure_loaded(file);
        if let Some(v) = self.inner.docs.get(file) {
            f(&v)
        } else {
            let empty = json!({});
            f(&empty)
        }
    }
    pub fn update<R>(
        &self,
        file: &str,
        default: Value,
        flush_now: bool,
        f: impl FnOnce(&mut Value) -> R,
    ) -> R {
        let _g = self.inner.write_mu.write();
        let mut v = self.load_file(file);
        if v.is_null() {
            v = default
        }
        let r = f(&mut v);
        self.inner.docs.insert(file.to_string(), v);
        if flush_now {
            self.write_file_locked(file)
        } else {
            self.inner.dirty.insert(file.to_string(), ());
        }
        r
    }
    fn write_file_locked(&self, file: &str) {
        let payload = self
            .inner
            .docs
            .get(file)
            .and_then(|v| serde_json::to_vec(&*v).ok());
        if let Some(b) = payload {
            let p = self.path(file);
            atomic_write_bytes(&p, &b);
        }
    }
    pub fn flush_dirty(&self) {
        let keys: Vec<String> = self.inner.dirty.iter().map(|x| x.key().clone()).collect();
        if keys.is_empty() {
            return;
        }
        let _g = self.inner.write_mu.read();
        for k in keys {
            if self.inner.dirty.remove(&k).is_some() {
                self.write_file_locked(&k);
            }
        }
    }
    fn ensure_sessions_loaded(&self) {
        if self.inner.sessions_loaded.load(Ordering::Acquire) {
            return;
        }
        let _g = self.inner.write_mu.write();
        if self.inner.sessions_loaded.load(Ordering::Relaxed) {
            return;
        }
        let cutoff = now();
        let doc = self.load_file("site_sessions.json");
        if let Some(obj) = doc.as_object() {
            for (sid, r) in obj {
                let exp = r.get("exp").and_then(|x| x.as_i64()).unwrap_or(0);
                if exp > cutoff {
                    if let Some(u) = r.get("u").and_then(|x| x.as_str()) {
                        if !u.is_empty() {
                            self.inner
                                .sessions
                                .insert(sid.clone(), (u.to_string(), exp));
                        }
                    }
                }
            }
        }
        self.inner.sessions_loaded.store(true, Ordering::Release);
    }
    pub fn prune_expired_sessions(&self) {
        if !self.inner.sessions_loaded.load(Ordering::Acquire) {
            return;
        }
        let cutoff = now();
        self.inner.sessions.retain(|_, (_, exp)| *exp > cutoff);
        let has_expired = self.read_doc("site_sessions.json", |doc| {
            doc.as_object().is_some_and(|m| {
                m.values()
                    .any(|r| r.get("exp").and_then(Value::as_i64).unwrap_or(0) <= cutoff)
            })
        });
        if has_expired {
            self.update("site_sessions.json", json!({}), false, |d| {
                if let Some(m) = d.as_object_mut() {
                    m.retain(|_, r| r.get("exp").and_then(|x| x.as_i64()).unwrap_or(0) > cutoff);
                }
            });
        }
    }
    pub fn read_cookies(&self, user: &str) -> HashMap<String, String> {
        if user.starts_with("g:") || user == "anon" || user.is_empty() {
            return HashMap::new();
        }
        if let Some(cached) = self.inner.cookies_cache.get(user) {
            return (*cached).clone();
        }
        let p = self.path(&format!("cookies/{}.json", safe_user(user)));
        let mut found: Option<HashMap<String, String>> = fs::read_to_string(&p)
            .ok()
            .and_then(|x| serde_json::from_str(&x).ok());
        if found.is_none() && !user.contains("#jm#") {
            let active = self.read_doc("credentials.json", |creds| {
                creds
                    .pointer(&format!("/users/{user}/active"))
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_string()
            });
            if !active.is_empty() {
                let legacy = format!("{user}#jm#{active}");
                let lp = self.path(&format!("cookies/{}.json", safe_user(&legacy)));
                found = fs::read_to_string(lp)
                    .ok()
                    .and_then(|x| serde_json::from_str(&x).ok());
            }
        }
        let map = found.unwrap_or_default();
        self.inner
            .cookies_cache
            .insert(user.to_string(), Arc::new(map.clone()));
        map
    }
    pub fn write_cookies(&self, user: &str, cookies: &HashMap<String, String>) {
        if user.starts_with("g:") || user == "anon" || user.is_empty() {
            return;
        }
        self.inner
            .cookies_cache
            .insert(user.to_string(), Arc::new(cookies.clone()));
        let p = self.path(&format!("cookies/{}.json", safe_user(user)));
        if let Ok(b) = serde_json::to_vec_pretty(cookies) {
            atomic_write_bytes(&p, &b);
        }
    }
}
pub fn safe_user(u: &str) -> String {
    let mut x: String = u
        .trim()
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || "-_.@".contains(c) {
                c
            } else {
                '_'
            }
        })
        .take(80)
        .collect();
    if x.is_empty() {
        x = "anon".into()
    }
    x
}
pub fn norm_user(u: &str) -> String {
    let x = u.trim();
    if x.is_empty()
        || x.len() > 64
        || !x
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_.@".contains(c))
    {
        String::new()
    } else {
        x.to_string()
    }
}
pub fn random_b64(n: usize) -> String {
    let mut b = vec![0u8; n];
    rand::rng().fill_bytes(&mut b);
    general_purpose::URL_SAFE_NO_PAD.encode(b)
}
pub fn hash_pw(pw: &str, salt: &[u8]) -> Vec<u8> {
    let mut out = [0u8; 32];
    pbkdf2::pbkdf2_hmac::<sha2::Sha256>(pw.as_bytes(), salt, 200_000, &mut out);
    out.to_vec()
}
pub async fn hash_pw_async(pw: String, salt: Vec<u8>) -> Vec<u8> {
    tokio::task::spawn_blocking(move || hash_pw(&pw, &salt))
        .await
        .unwrap_or_default()
}
fn ct_bytes_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}
pub fn site_user<'a>(users: &'a Value, u: &str) -> Option<&'a Value> {
    users
        .get("users")
        .and_then(|x| x.get(u))
        .or_else(|| users.get(u))
}
#[allow(dead_code)]
pub fn verify_pw(users: &Value, u: &str, pw: &str) -> bool {
    let Some(info) = site_user(users, u) else {
        return false;
    };
    let (Some(s), Some(h)) = (
        info.get("salt_b64").and_then(|x| x.as_str()),
        info.get("hash_b64").and_then(|x| x.as_str()),
    ) else {
        return false;
    };
    let (Ok(salt), Ok(want)) = (
        general_purpose::STANDARD.decode(s),
        general_purpose::STANDARD.decode(h),
    ) else {
        return false;
    };
    ct_bytes_eq(&hash_pw(pw, &salt), &want)
}
pub async fn verify_pw_async(st: &Store, u: &str, pw: &str) -> bool {
    let pair = st.read_doc("site_users.json", |users| {
        let info = site_user(users, u)?;
        let s = info.get("salt_b64").and_then(|x| x.as_str())?;
        let h = info.get("hash_b64").and_then(|x| x.as_str())?;
        let salt = general_purpose::STANDARD.decode(s).ok()?;
        let want = general_purpose::STANDARD.decode(h).ok()?;
        Some((salt, want))
    });
    let Some((salt, want)) = pair else {
        return false;
    };
    let pw = pw.to_string();
    tokio::task::spawn_blocking(move || ct_bytes_eq(&hash_pw(&pw, &salt), &want))
        .await
        .unwrap_or(false)
}
pub fn create_session(st: &Store, u: &str) -> String {
    create_session_scoped(st, u, "")
}

pub fn create_session_scoped(st: &Store, u: &str, scope: &str) -> String {
    st.ensure_sessions_loaded();
    let sid = random_b64(32);
    let exp = now() + 7 * 86400;
    st.inner.sessions.insert(sid.clone(), (u.to_string(), exp));
    st.update("site_sessions.json", json!({}), true, |d| {
        if !d.is_object() {
            *d = json!({});
        }
        let mut rec = json!({"u":u,"exp":exp});
        if !scope.is_empty() {
            rec.as_object_mut()
                .unwrap()
                .insert("scope".into(), json!(scope));
        }
        d.as_object_mut().unwrap().insert(sid.clone(), rec);
    });
    sid
}
pub fn delete_session(st: &Store, sid: &str) {
    st.ensure_sessions_loaded();
    st.inner.sessions.remove(sid);
    st.update("site_sessions.json", json!({}), true, |d| {
        if let Some(m) = d.as_object_mut() {
            m.remove(sid);
        }
    });
}
pub fn session_user(st: &Store, sid: &str) -> String {
    st.ensure_sessions_loaded();
    let t = now();
    if let Some(entry) = st.inner.sessions.get(sid) {
        let (u, exp) = entry.value();
        if *exp > t {
            return u.clone();
        }
    } else {
        return String::new();
    }
    st.inner.sessions.remove(sid);
    String::new()
}
