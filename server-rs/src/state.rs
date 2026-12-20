use crate::util::now;
use base64::{engine::general_purpose, Engine as _};
use dashmap::DashMap;
use parking_lot::RwLock;
use rand::RngCore;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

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
}
impl Store {
    pub fn new() -> Self {
        let dir = data_dir();
        let st = Store {
            inner: Arc::new(Inner {
                dir,
                docs: DashMap::new(),
                dirty: DashMap::new(),
                write_mu: RwLock::new(()),
            }),
        };
        let c = st.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(2)).await;
                c.flush_dirty()
            }
        });
        st
    }
    pub fn path(&self, rel: &str) -> PathBuf {
        let p = Path::new(rel);
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            self.inner.dir.join(rel)
        }
    }
    fn load_file(&self, file: &str) -> Value {
        if let Some(v) = self.inner.docs.get(file) {
            return v.clone();
        }
        let v = fs::read_to_string(self.path(file))
            .ok()
            .and_then(|b| serde_json::from_str(&b).ok())
            .unwrap_or_else(|| json!({}));
        self.inner.docs.insert(file.to_string(), v.clone());
        v
    }
    pub fn doc(&self, file: &str) -> Value {
        self.load_file(file)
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
            self.write_file(file)
        } else {
            self.inner.dirty.insert(file.to_string(), ());
        }
        r
    }
    fn write_file(&self, file: &str) {
        if let Some(v) = self.inner.docs.get(file) {
            let p = self.path(file);
            if let Some(d) = p.parent() {
                let _ = fs::create_dir_all(d);
            }
            if let Ok(b) = serde_json::to_vec(&*v) {
                let tmp = p.with_extension("tmp");
                if fs::write(&tmp, b).is_ok() {
                    let _ = fs::rename(&tmp, &p);
                }
            }
        }
    }
    pub fn flush_dirty(&self) {
        let keys: Vec<String> = self.inner.dirty.iter().map(|x| x.key().clone()).collect();
        for k in keys {
            self.inner.dirty.remove(&k);
            self.write_file(&k)
        }
    }
    pub fn read_cookies(&self, user: &str) -> HashMap<String, String> {
        if user.starts_with("g:") || user == "anon" {
            return HashMap::new();
        }
        let p = self.path(&format!("cookies/{}.json", safe_user(user)));
        if let Ok(x) = fs::read_to_string(&p) {
            return serde_json::from_str(&x).unwrap_or_default();
        }
        if !user.contains("#jm#") {
            let creds = self.doc("credentials.json");
            let active = creds
                .pointer(&format!("/users/{user}/active"))
                .and_then(|x| x.as_str())
                .unwrap_or("");
            if !active.is_empty() {
                let legacy = format!("{user}#jm#{active}");
                let lp = self.path(&format!("cookies/{}.json", safe_user(&legacy)));
                if let Ok(x) = fs::read_to_string(lp) {
                    return serde_json::from_str(&x).unwrap_or_default();
                }
            }
        }
        HashMap::new()
    }
    pub fn write_cookies(&self, user: &str, cookies: &HashMap<String, String>) {
        if user.starts_with("g:") || user == "anon" {
            return;
        }
        let p = self.path(&format!("cookies/{}.json", safe_user(user)));
        if let Some(d) = p.parent() {
            let _ = fs::create_dir_all(d);
        }
        if let Ok(b) = serde_json::to_vec_pretty(cookies) {
            let tmp = p.with_extension("tmp");
            if fs::write(&tmp, b).is_ok() {
                let _ = fs::rename(&tmp, &p);
            }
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
pub fn site_user<'a>(users: &'a Value, u: &str) -> Option<&'a Value> {
    users
        .get("users")
        .and_then(|x| x.get(u))
        .or_else(|| users.get(u))
}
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
    hash_pw(pw, &salt) == want
}
pub fn create_session(st: &Store, u: &str) -> String {
    let sid = random_b64(32);
    let exp = now() + 7 * 86400;
    st.update("site_sessions.json", json!({}), true, |d| {
        d.as_object_mut()
            .unwrap()
            .insert(sid.clone(), json!({"u":u,"exp":exp}));
    });
    sid
}
pub fn session_user(st: &Store, sid: &str) -> String {
    let exp = now();
    let mut user = String::new();
    let mut expired = false;
    if let Some(r) = st.doc("site_sessions.json").get(sid) {
        if r.get("exp").and_then(|x| x.as_i64()).unwrap_or(0) > exp {
            user = r
                .get("u")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string()
        } else {
            expired = true
        }
    }
    if expired {
        st.update("site_sessions.json", json!({}), true, |d| {
            d.as_object_mut().unwrap().remove(sid);
        });
    }
    user
}
