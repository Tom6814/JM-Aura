use crate::{api::AppState, jm::IMAGE_DOMAINS, util::*};
use bytes::Bytes;
use dashmap::DashMap;
use futures::StreamExt;
use serde_json::{json, Value};
use std::{
    ffi::CString,
    fs,
    io::Write,
    path::PathBuf,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
};
use tokio::sync::Semaphore;
use zip::{write::SimpleFileOptions, CompressionMethod, ZipWriter};

static DL_SEQ: AtomicU64 = AtomicU64::new(1);
#[derive(Clone)]
pub struct Dl {
    pub tasks: Arc<DashMap<String, Value>>,
    pub sem: Arc<Semaphore>,
    pub dir: Arc<PathBuf>,
}
fn collect_files(dir: &PathBuf, out: &mut Vec<(PathBuf, u64, u64)>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let p = e.path();
        if p.is_dir() {
            collect_files(&p, out);
        } else if let Ok(meta) = e.metadata() {
            let age = meta
                .modified()
                .ok()
                .and_then(|x| x.elapsed().ok())
                .map(|x| x.as_secs())
                .unwrap_or(0);
            out.push((p, meta.len(), age));
        }
    }
}
#[cfg(unix)]
fn fs_total_bytes(dir: &PathBuf) -> Option<u128> {
    use std::os::unix::ffi::OsStrExt;
    let c = CString::new(dir.as_os_str().as_bytes()).ok()?;
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } == 0 {
        Some(st.f_blocks as u128 * st.f_frsize as u128)
    } else {
        None
    }
}
#[cfg(not(unix))]
fn fs_total_bytes(_: &PathBuf) -> Option<u128> {
    None
}
fn dl_size_limit(dir: &PathBuf) -> u64 {
    if let Some(x) = std::env::var("JM_AURA_DL_MAX_BYTES")
        .ok()
        .and_then(|x| x.parse::<u64>().ok())
    {
        return x;
    }
    let pct = std::env::var("JM_AURA_DL_MAX_PERCENT")
        .ok()
        .and_then(|x| x.parse::<u64>().ok())
        .unwrap_or(30)
        .clamp(1, 90) as u128;
    fs_total_bytes(dir)
        .map(|x| (x * pct / 100).min(u64::MAX as u128) as u64)
        .unwrap_or(9 * 1024 * 1024 * 1024)
}
pub fn cleanup_download_dir(dir: &PathBuf) -> (usize, u64) {
    let mut files = vec![];
    collect_files(dir, &mut files);
    let limit = dl_size_limit(dir);
    let mut total = files.iter().map(|x| x.1).sum::<u64>();
    if total <= limit {
        return (0, 0);
    }
    files.sort_by_key(|x| x.2);
    files.reverse(); // oldest first: larger age first
    let mut removed = 0usize;
    let mut freed = 0u64;
    for (p, size, age) in files {
        if total <= limit {
            break;
        }
        if age < 180 {
            continue;
        }
        if fs::remove_file(&p).is_ok() {
            total = total.saturating_sub(size);
            freed += size;
            removed += 1;
        }
    }
    (removed, freed)
}

impl Dl {
    pub fn new() -> Self {
        let dir = std::env::var("JM_AURA_DL_DIR")
            .ok()
            .filter(|x| !x.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| crate::state::data_dir().join("downloads").join("tasks"));
        let _ = fs::create_dir_all(&dir);
        let conc = std::env::var("JM_AURA_DL_CONCURRENCY")
            .ok()
            .and_then(|x| x.parse::<usize>().ok())
            .unwrap_or(1)
            .clamp(1, 4);
        Dl {
            tasks: Arc::new(DashMap::new()),
            sem: Arc::new(Semaphore::new(conc)),
            dir: Arc::new(dir),
        }
    }
    pub fn restore(&self, st: &crate::state::Store) {
        let mut stale_completed = vec![];
        let mut interrupted = vec![];
        for (k, v) in st
            .doc("download_tasks.json")
            .as_object()
            .cloned()
            .unwrap_or_default()
        {
            let mut x = v;
            if matches!(
                x.get("status").and_then(|v| v.as_str()),
                Some("running") | Some("downloading") | Some("zipping")
            ) {
                x.as_object_mut()
                    .unwrap()
                    .insert("status".into(), json!("failed"));
                x.as_object_mut()
                    .unwrap()
                    .insert("message".into(), json!("服务重启，任务中断"));
                interrupted.push(k.clone());
            }
            // 迁移或磁盘清理后，completed 但 zip 已不存在的记录只会给用户一个
            // 必然失败的下载按钮。启动时剪掉这些悬空记录；真正的 zip 与任务不动。
            if x.get("status").and_then(|v| v.as_str()) == Some("completed")
                && x.get("zip_path")
                    .and_then(|v| v.as_str())
                    .map(|p| !p.is_empty() && !std::path::Path::new(p).exists())
                    .unwrap_or(false)
            {
                stale_completed.push(k);
                continue;
            }
            self.tasks.insert(k, x);
        }
        if !stale_completed.is_empty() || !interrupted.is_empty() {
            st.update("download_tasks.json", json!({}), true, |doc| {
                if let Some(obj) = doc.as_object_mut() {
                    for k in &stale_completed {
                        obj.remove(k);
                    }
                    for k in &interrupted {
                        if let Some(task) = obj.get_mut(k).and_then(|x| x.as_object_mut()) {
                            task.insert("status".into(), json!("failed"));
                            task.insert("message".into(), json!("服务重启，任务中断"));
                        }
                    }
                }
            });
        }
    }
    pub fn spawn_cleanup(&self) {
        let dir = (*self.dir).clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(std::time::Duration::from_secs(480));
            loop {
                tick.tick().await;
                let d = dir.clone();
                let _ = tokio::task::spawn_blocking(move || cleanup_download_dir(&d)).await;
            }
        });
    }
    pub fn queued_count(&self, owner: &str) -> usize {
        self.tasks
            .iter()
            .filter(|x| {
                x.get("owner").and_then(|v| v.as_str()) == Some(owner)
                    && x.get("status").and_then(|v| v.as_str()) == Some("queued")
            })
            .count()
    }
    pub fn insert(&self, id: String, mut t: Value) {
        if t.get("queue_seq").is_none() {
            t.as_object_mut().unwrap().insert(
                "queue_seq".into(),
                json!(DL_SEQ.fetch_add(1, Ordering::Relaxed)),
            );
        }
        self.tasks.insert(id, t);
    }
    pub fn snapshot(&self, id: &str, owner: &str) -> Option<Value> {
        let x = self.tasks.get(id)?;
        if x.get("owner").and_then(|v| v.as_str()) != Some(owner) {
            return None;
        }
        let mut out = x.clone();
        let seq = i(x.get("queue_seq"));
        drop(x);
        if out.get("status").and_then(|v| v.as_str()) == Some("queued") {
            let ahead = self
                .tasks
                .iter()
                .filter(|y| {
                    y.key() != id
                        && y.get("status").and_then(|v| v.as_str()) == Some("queued")
                        && i(y.get("queue_seq")) < seq
                })
                .count();
            if let Some(m) = out.as_object_mut() {
                m.insert("queue_position".into(), json!(ahead + 1));
                m.insert("queued_ahead".into(), json!(ahead));
            }
        }
        Some(out)
    }
    pub fn update(&self, id: &str, f: impl FnOnce(&mut serde_json::Map<String, Value>)) {
        if let Some(mut x) = self.tasks.get_mut(id) {
            if let Some(m) = x.as_object_mut() {
                f(m);
                m.insert("updated_at".into(), json!(now()));
            }
        }
    }
    pub fn persist(&self, st: &crate::state::Store) {
        let mut obj = serde_json::Map::new();
        for x in self.tasks.iter() {
            obj.insert(x.key().clone(), x.clone());
        }
        st.update("download_tasks.json", json!({}), false, |d| {
            *d = Value::Object(obj.clone())
        });
    }
    pub fn cancel(&self, id: &str) -> bool {
        let mut ok = false;
        self.update(id, |m| {
            if matches!(
                m.get("status").and_then(|v| v.as_str()),
                Some("queued") | Some("running") | Some("downloading") | Some("zipping")
            ) {
                m.insert("status".into(), json!("cancelled"));
                m.insert("message".into(), json!("已取消"));
                ok = true
            }
        });
        ok
    }
}
fn safe(s: &str) -> String {
    let x: String = s
        .chars()
        .map(|c| if "<>:\"/\\|?*".contains(c) { '_' } else { c })
        .take(80)
        .collect();
    if x.trim().is_empty() {
        "untitled".into()
    } else {
        x.trim().into()
    }
}
fn publ(t: &Value, src: &str) -> Value {
    let mut x = t.clone();
    if let Some(m) = x.as_object_mut() {
        m.remove("owner");
        m.remove("identity");
        m.remove("zip_path");
        m.remove("queue_seq");
        if m.get("status").and_then(|v| v.as_str()) == Some("completed") {
            let id = s(m.get("task_id"));
            m.insert(
                "download_url".into(),
                json!(format!("/api/v2/{src}/download/tasks/{id}/download")),
            );
        }
    }
    x
}
pub fn public(t: &Value, src: &str) -> Value {
    publ(t, src)
}
async fn fetch_download_image(st: &AppState, url: &str) -> Result<Arc<(Bytes, String)>, String> {
    let mut last = "image fetch failed".to_string();
    let is_jm = url::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(crate::api::is_allowed_jm_image_domain))
        .unwrap_or(false);
    // JM 图床已经在一次尝试内轮询多个域名；哔咔/其它直链没有备用域名，
    // 生产上偶发 3 秒超时会让上千页的大任务直接失败，所以对这类直链做短退避重试。
    let attempts = if is_jm { 1 } else { 3 };
    for attempt in 0..attempts {
        let timeout = if attempt == 0 { 3 } else { 6 };
        match st.img.fetch_fast(url, timeout).await {
            Ok(x) => return Ok(x),
            Err(firsterr) => {
                last = firsterr;
                if is_jm {
                    for host in IMAGE_DOMAINS.iter().skip(1) {
                        let alt = url.replacen(IMAGE_DOMAINS[0], host, 1);
                        if alt == url {
                            break;
                        }
                        match st.img.fetch_fast(&alt, 3).await {
                            Ok(x) => return Ok(x),
                            Err(e) => last = e,
                        }
                    }
                }
            }
        }
        if attempt + 1 < attempts {
            tokio::time::sleep(std::time::Duration::from_millis(150 * (attempt as u64 + 1))).await;
        }
    }
    Err(last)
}

pub async fn run_comic_task(st: AppState, task_id: String) {
    let _permit = st.dl.sem.clone().acquire_owned().await.unwrap();
    let Some(t) = st.dl.tasks.get(&task_id).map(|x| x.clone()) else {
        return;
    };
    if t.get("status").and_then(|v| v.as_str()) != Some("queued") {
        return;
    }
    let src = s(t.get("source"));
    let title = s(t.get("album_title"));
    let identity = s(t.get("identity"));
    let lossless = t.get("lossless").and_then(|v| v.as_bool()).unwrap_or(false);
    let chapters = arr(t.get("chapters"));
    st.dl.update(&task_id, |m| {
        m.insert("status".into(), json!("downloading"));
        m.insert("stage".into(), json!("preparing"));
        m.insert("message".into(), json!("正在展开章节"));
    });
    st.dl.persist(&st.store);
    let mut total = 0usize;
    let mut infos = vec![];
    let ck = st.store.read_cookies(&identity);
    for ch in chapters.iter() {
        if st.dl.tasks.get(&task_id).and_then(|x| {
            x.get("status")
                .and_then(|v| v.as_str())
                .map(|x| x.to_string())
        }) != Some("downloading".into())
        {
            return;
        }
        let cid = s(ch.get("id"));
        if src == "copy" {
            if let Ok(d) = st.copy.chapter_detail(&cid).await {
                let names = arr(d.get("images"))
                    .iter()
                    .enumerate()
                    .filter_map(|(idx, x)| {
                        let url = s(x.get("url"));
                        if url.is_empty() {
                            return None;
                        }
                        let mut nm = s(x.get("name"));
                        if nm.is_empty() {
                            nm = format!("{:04}.jpg", idx + 1)
                        }
                        Some((nm, url))
                    })
                    .collect::<Vec<_>>();
                total += names.len();
                infos.push((ch.clone(), names, 0i64, String::new()));
            }
        } else if src == "bika" {
            let key = cid.clone();
            let Some((comic, ords)) = key.rsplit_once(':') else {
                continue;
            };
            let Ok(order) = ords.parse::<i64>() else {
                continue;
            };
            let tok = if let Some(u) = identity.strip_prefix("site:") {
                crate::api::bika_migrate_legacy(&st, u);
                let bid = crate::api::Identity {
                    user: u.to_string(),
                    site_user: u.to_string(),
                };
                crate::api::bika_token(&st, &bid).await
            } else {
                String::new()
            };
            let mut names = vec![];
            for page in 1..=50 {
                if let Ok(d) = crate::api::bika_pages_cached(&st, &tok, comic, order, page).await {
                    for x in arr(d.pointer("/pages/docs")) {
                        let media = x.get("media").cloned().unwrap_or(json!({}));
                        let raw = crate::api::bika_img(
                            &s(media.get("fileServer")),
                            &s(media.get("path")),
                            false,
                        );
                        let mut nm = s(media.get("originalName"));
                        if nm.is_empty() {
                            nm = format!("{:04}.jpg", names.len() + 1)
                        }
                        if !raw.is_empty() {
                            names.push((nm, raw))
                        }
                    }
                    if page >= i(d.pointer("/pages/pages")) {
                        break;
                    }
                }
            }
            total += names.len();
            infos.push((ch.clone(), names, 0i64, String::new()));
        } else if let Ok(b) = st
            .jm
            .get(
                "/chapter",
                vec![
                    ("comicName".into(), "".into()),
                    ("skip".into(), "".into()),
                    ("id".into(), cid.clone()),
                ],
                ck.clone(),
                true,
            )
            .await
        {
            let v: Value = serde_json::from_slice(&b).unwrap_or(json!({}));
            let sid = i(v.get("scramble_id")).max(220980);
            let eps = cid.parse::<i64>().unwrap_or(0);
            let names = arr(v.get("images"))
                .iter()
                .map(|x| {
                    let z = s(Some(x));
                    let n = z.rsplit('/').next().unwrap_or(&z).to_string();
                    let url = format!("https://{}/media/photos/{cid}/{n}", IMAGE_DOMAINS[0]);
                    (n, url)
                })
                .collect::<Vec<_>>();
            total += names.len();
            infos.push((ch.clone(), names, eps, sid.to_string()));
        }
    }
    st.dl.update(&task_id, |m| {
        m.insert("total_images".into(), json!(total));
        m.insert("stage".into(), json!("downloading"));
        m.insert("message".into(), json!("正在下载图片"));
    });
    st.dl.persist(&st.store);
    let zname = format!("{}-{}.zip", safe(&title), &task_id[..8]);
    let zpath = st.dl.dir.join(&zname);
    let file = match fs::File::create(&zpath) {
        Ok(f) => f,
        Err(e) => {
            st.dl.update(&task_id, |m| {
                m.insert("status".into(), json!("failed"));
                m.insert("message".into(), json!(e.to_string()));
            });
            return;
        }
    };
    let mut zip = ZipWriter::new(file);
    let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    let mut done = 0usize;
    let mut zfiles = 0usize;
    for (ch, names, eps, sids) in infos {
        let ctitle = safe(&s(ch.get("title")));
        let sid = sids.parse::<i64>().unwrap_or(0);
        let mut stream =
            futures::stream::iter(names.into_iter().enumerate().map(|(idx, (name, url))| {
                let st = st.clone();
                let lossless = lossless;
                async move {
                    let raw = fetch_download_image(&st, &url).await?;
                    let mut out = raw.0.clone();
                    let mut ext = name.rsplit('.').next().unwrap_or("jpg").to_string();
                    let num = crate::img::segnum(eps, sid, name.split('.').next().unwrap_or(&name));
                    if eps > 0 && num > 1 && !name.to_lowercase().ends_with(".gif") {
                        let key = format!(
                            "dl:{}:{}:{}:{}",
                            if lossless { "png" } else { "jpg" },
                            sid,
                            url,
                            eps
                        );
                        if let Ok(v) = st
                            .img
                            .transform(key, &raw.0, move |b| {
                                crate::img::descramble(
                                    b,
                                    num,
                                    lossless,
                                    if lossless { 100 } else { 75 },
                                )
                            })
                            .await
                        {
                            out = v.0.clone();
                            ext = if lossless {
                                "png".into()
                            } else if v.1 == "image/png" {
                                "png".into()
                            } else {
                                "jpg".into()
                            }
                        }
                    }
                    Ok::<(usize, String, Bytes), String>((idx, ext, out))
                }
            }))
            .buffered(4);
        while let Some(r) = stream.next().await {
            if st.dl.tasks.get(&task_id).and_then(|x| {
                x.get("status")
                    .and_then(|v| v.as_str())
                    .map(|x| x.to_string())
            }) == Some("cancelled".into())
            {
                drop(zip);
                let _ = fs::remove_file(&zpath);
                st.dl.persist(&st.store);
                return;
            }
            match r {
                Ok((idx, ext, data)) => {
                    let fname = format!("{ctitle}/{:04}.{ext}", idx + 1);
                    if tokio::task::block_in_place(|| {
                        if zip.start_file(fname, opts).is_ok() {
                            zip.write_all(&data).is_ok()
                        } else {
                            false
                        }
                    }) {
                        zfiles += 1
                    }
                    done += 1;
                    let pc = if total > 0 {
                        (done * 95 / total) as i64
                    } else {
                        0
                    };
                    st.dl.update(&task_id, |m| {
                        m.insert("downloaded_images".into(), json!(done));
                        m.insert("zipped_files".into(), json!(zfiles));
                        m.insert("total_zip_files".into(), json!(total));
                        m.insert("percent".into(), json!(pc));
                        m.insert("message".into(), json!(format!("已下载 {done}/{total}")));
                    });
                    if done % 10 == 0 {
                        st.dl.persist(&st.store)
                    }
                }
                Err(e) => {
                    st.dl.update(&task_id, |m| {
                        m.insert("status".into(), json!("failed"));
                        m.insert("message".into(), json!(format!("图片下载失败: {e}")));
                    });
                    st.dl.persist(&st.store);
                    return;
                }
            }
        }
    }
    let ok = tokio::task::block_in_place(|| zip.finish().is_ok());
    st.dl.update(&task_id, |m| {
        m.insert("zipped_files".into(), json!(zfiles));
        if ok {
            m.insert("status".into(), json!("completed"));
            m.insert("stage".into(), json!("done"));
            m.insert("percent".into(), json!(100));
            m.insert("message".into(), json!("完成"));
            m.insert("zip_path".into(), json!(zpath.to_string_lossy()));
        } else {
            m.insert("status".into(), json!("failed"));
            m.insert("message".into(), json!("ZIP 写入失败"));
        }
    });
    st.dl.persist(&st.store);
}

pub async fn run_novel_task(st: AppState, task_id: String) {
    let _permit = st.dl.sem.clone().acquire_owned().await.unwrap();
    let Some(t) = st.dl.tasks.get(&task_id).map(|x| x.clone()) else {
        return;
    };
    if t.get("status").and_then(|v| v.as_str()) != Some("queued") {
        return;
    }
    let title = s(t.get("novel_title"));
    let author = s(t.get("author"));
    let lang: String = if s(t.get("lang")) == "cn" {
        "cn".into()
    } else {
        "tw".into()
    };
    let format: String = if s(t.get("format")) == "epub" {
        "epub".into()
    } else {
        "txt".into()
    };
    let chapters = arr(t.get("chapters"));
    let total = chapters.len();
    let identity = s(t.get("identity"));
    let ck = st.store.read_cookies(&identity);
    st.dl.update(&task_id, |m| {
        m.insert("status".into(), json!("downloading"));
        m.insert("stage".into(), json!("downloading"));
        m.insert("total_chapters".into(), json!(total));
        m.insert("message".into(), json!("正在下载章节"));
    });
    st.dl.persist(&st.store);
    let mut texts = vec![];
    let mut done = 0usize;
    let mut failed = 0usize;
    for ch in chapters {
        if st.dl.tasks.get(&task_id).and_then(|x| {
            x.get("status")
                .and_then(|v| v.as_str())
                .map(|x| x.to_string())
        }) == Some("cancelled".into())
        {
            st.dl.persist(&st.store);
            return;
        }
        let cid = s(ch.get("id"));
        let ct = s(ch.get("title"));
        match st
            .jm
            .get(
                "/novelchapters",
                vec![("ncid".into(), cid.clone()), ("lang".into(), lang.clone())],
                ck.clone(),
                true,
            )
            .await
        {
            Ok(b) => {
                let v: Value = serde_json::from_slice(&b).unwrap_or(json!({}));
                let mut c = s(v.get("content"));
                if c.is_empty() {
                    failed += 1
                } else {
                    c = c.replace("\r\n", "\n");
                    texts.push((if ct.is_empty() { s(v.get("title")) } else { ct }, c));
                    done += 1
                }
            }
            Err(_) => failed += 1,
        }
        let pc = if total > 0 {
            ((done + failed) * 90 / total) as i64
        } else {
            0
        };
        st.dl.update(&task_id, |m| {
            m.insert("downloaded_chapters".into(), json!(done));
            m.insert("failed_chapters".into(), json!(failed));
            m.insert("percent".into(), json!(pc));
            m.insert(
                "message".into(),
                json!(format!("已下载 {}/{} 章", done + failed, total)),
            );
        });
        if (done + failed) % 5 == 0 {
            st.dl.persist(&st.store)
        }
    }
    if st.dl.tasks.get(&task_id).and_then(|x| {
        x.get("status")
            .and_then(|v| v.as_str())
            .map(|x| x.to_string())
    }) == Some("cancelled".into())
    {
        st.dl.persist(&st.store);
        return;
    }
    if texts.is_empty() {
        st.dl.update(&task_id, |m| {
            m.insert("status".into(), json!("failed"));
            m.insert("message".into(), json!("没有可导出内容"));
        });
        st.dl.persist(&st.store);
        return;
    }
    st.dl.update(&task_id, |m| {
        m.insert("stage".into(), json!("packing"));
        m.insert("message".into(), json!("正在打包"));
    });
    let zname = format!("{}-{}.{}", safe(&title), &task_id[..8], format);
    let zpath = st.dl.dir.join(&zname);
    let zpath_bg = zpath.clone();
    let format_bg = format.clone();
    let title_bg = title.clone();
    let author_bg = author.clone();
    let task_id_bg = task_id.clone();
    let ok = tokio::task::spawn_blocking(move || -> Result<(), String> {
        let mut f = fs::File::create(&zpath_bg).map_err(|e| e.to_string())?;
        if format_bg == "txt" {
            let mut out = format!("{title_bg}\n作者：{author_bg}\n\n");
            for (ct, c) in &texts {
                out.push_str(&format!("\n\n===== {ct} =====\n\n{c}"))
            }
            f.write_all(out.as_bytes()).map_err(|e| e.to_string())?;
        } else {
            let mut zip = ZipWriter::new(f);
            let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
            zip.start_file("mimetype", opts)
                .map_err(|e| e.to_string())?;
            zip.write_all(b"application/epub+zip")
                .map_err(|e| e.to_string())?;
            zip.start_file("META-INF/container.xml", opts)
                .map_err(|e| e.to_string())?;
            zip.write_all(br#"<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#).map_err(|e|e.to_string())?;
            let esc = |x: &str| {
                x.replace('&', "&amp;")
                    .replace('<', "&lt;")
                    .replace('>', "&gt;")
                    .replace('"', "&quot;")
            };
            let mut manifest = String::new();
            let mut spine = String::new();
            for (idx, _) in texts.iter().enumerate() {
                manifest.push_str(&format!(
                    "<item id=\"c{}\" href=\"c{}.xhtml\" media-type=\"application/xhtml+xml\"/>",
                    idx + 1,
                    idx + 1
                ));
                spine.push_str(&format!("<itemref idref=\"c{}\"/>", idx + 1))
            }
            zip.start_file("OEBPS/content.opf", opts)
                .map_err(|e| e.to_string())?;
            zip.write_all(format!(r#"<?xml version="1.0" encoding="utf-8"?><package xmlns="http://www.idpf.org/2007/opf" unique-identifier="id" version="3.0"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:identifier id="id">{}</dc:identifier><dc:title>{}</dc:title><dc:creator>{}</dc:creator><dc:language>zh</dc:language></metadata><manifest>{}</manifest><spine>{}</spine></package>"#,task_id_bg,esc(&title_bg),esc(&author_bg),manifest,spine).as_bytes()).map_err(|e|e.to_string())?;
            for (idx, (ct, c)) in texts.iter().enumerate() {
                zip.start_file(format!("OEBPS/c{}.xhtml", idx + 1), opts)
                    .map_err(|e| e.to_string())?;
                let paras = c
                    .split('\n')
                    .map(|p| format!("<p>{}</p>", esc(p)))
                    .collect::<String>();
                zip.write_all(format!(r#"<?xml version="1.0" encoding="utf-8"?><html xmlns="http://www.w3.org/1999/xhtml"><head><title>{}</title></head><body><h1>{}</h1>{}</body></html>"#,esc(ct),esc(ct),paras).as_bytes()).map_err(|e|e.to_string())?
            }
            zip.finish().map_err(|e| e.to_string())?;
        }
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())
    .and_then(|r| r);
    st.dl.update(&task_id, |m| {
        if ok.is_ok() {
            m.insert("status".into(), json!("completed"));
            m.insert("stage".into(), json!("done"));
            m.insert("percent".into(), json!(100));
            m.insert("message".into(), json!("完成"));
            m.insert("zip_path".into(), json!(zpath.to_string_lossy()));
        } else {
            m.insert("status".into(), json!("failed"));
            m.insert(
                "message".into(),
                json!(ok.err().unwrap_or_else(|| "导出失败".into())),
            );
        }
    });
    st.dl.persist(&st.store);
}
