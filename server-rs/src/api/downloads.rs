use super::*;

fn dl_max_queued() -> usize {
    std::env::var("JM_AURA_DL_MAX_QUEUED")
        .ok()
        .and_then(|x| x.parse().ok())
        .unwrap_or(10)
        .clamp(1, 100)
}
pub async fn dl_create(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path(src): Path<String>,
    Json(body): Json<Value>,
) -> Json<Value> {
    if id.site_user.is_empty() {
        return fail(1014, "Not authenticated");
    }
    let comic = s(body.get("comic_id"));
    if comic.is_empty() {
        return fail(1002, "Missing comic_id");
    }
    let max_queued = dl_max_queued();
    if st.dl.queued_count(&id.site_user) >= max_queued {
        return fail(
            1006,
            &format!("排队中的下载任务已达上限（{max_queued} 个），请等待现有任务完成后再试"),
        );
    }
    let mut chapters = arr(body.get("chapters"))
        .iter()
        .map(|x| json!({"id":s(x.get("id")),"title":s(x.get("title"))}))
        .filter(|x| !s(x.get("id")).is_empty())
        .collect::<Vec<_>>();
    let mut title = s(body.get("comic_title"));
    if body
        .get("include_all")
        .and_then(|x| x.as_bool())
        .unwrap_or(false)
        || chapters.is_empty()
    {
        if src == "copy" {
            if let Ok(d) = st.copy.comic_detail(&comic).await {
                chapters = arr(d.get("chapters"))
                    .iter()
                    .map(|x| json!({"id":s(x.get("id")),"title":s(x.get("title"))}))
                    .collect();
                if title.is_empty() {
                    title = s(d.get("title"))
                }
            }
        } else if src == "bika" {
            let detail = bika_comic_detail(&st, &id, &comic).await.0;
            let d = detail.get("data").cloned().unwrap_or(json!({}));
            chapters = arr(d.get("chapters"))
                .iter()
                .map(|x| json!({"id":s(x.get("id")),"title":s(x.get("title"))}))
                .collect();
            if title.is_empty() {
                title = s(d.get("title"))
            }
        } else if let Ok(v) = jm_data(
            &st,
            &id,
            "/album",
            vec![
                ("comicName".into(), "".into()),
                ("id".into(), comic.clone()),
            ],
            true,
        )
        .await
        {
            let series = arr(v.get("series"));
            if series.is_empty() {
                chapters = vec![json!({"id":comic,"title":"第 1 话"})]
            } else {
                chapters=series.iter().enumerate().map(|(idx,e)|json!({"id":s(e.get("id")),"title":if s(e.get("name")).is_empty(){format!("第 {} 话",idx+1)}else{s(e.get("name"))}})).filter(|x|!s(x.get("id")).is_empty()).collect()
            }
            if title.is_empty() {
                title = s(v.get("name"))
            }
        }
    }
    if title.is_empty() {
        title = comic.clone()
    }
    if chapters.is_empty() {
        return fail(1002, "没有可下载章节");
    }
    let tid = uuid::Uuid::new_v4().to_string();
    let identity = if src == "bika" {
        format!("site:{}", id.site_user)
    } else if src == "copy" {
        String::new()
    } else {
        id.user.clone()
    };
    let lossless = body
        .get("lossless")
        .and_then(|x| x.as_bool())
        .unwrap_or(false);
    if lossless && !afdian_bound(&st, &id.site_user) {
        return fail(
            1002,
            "无损下载为爱发电赞助者专享，请在「设置」中绑定赞助订单号",
        );
    }
    st.stats.record_work(
        &src,
        "comic",
        &comic,
        crate::stats::WorkEvent::Download,
        &title,
    );
    let task = json!({"task_id":tid,"album_id":comic,"album_title":title,"status":"queued","stage":"queued","message":"排队中","total_images":0,"downloaded_images":0,"total_zip_files":0,"zipped_files":0,"percent":0,"chapters":chapters,"source":src,"owner":id.site_user,"identity":identity,"lossless":lossless,"created_at":now()});
    st.dl.insert(tid.clone(), task.clone());
    st.dl.persist(&st.store);
    let st2 = st.clone();
    let tid2 = tid.clone();
    tokio::spawn(async move { crate::download::run_comic_task(st2, tid2).await });
    env(crate::download::public(&task, &src))
}
pub async fn dl_get(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path((src, tid)): Path<(String, String)>,
) -> Json<Value> {
    if id.site_user.is_empty() {
        return fail(1014, "Not authenticated");
    }
    match st.dl.snapshot(&tid, &id.site_user) {
        Some(t) => env(crate::download::public(&t, &src)),
        None => fail(1002, "Task not found"),
    }
}
pub async fn dl_cancel(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path((src, tid)): Path<(String, String)>,
) -> Json<Value> {
    let _ = src;
    if id.site_user.is_empty() {
        return fail(1014, "Not authenticated");
    }
    if st.dl.snapshot(&tid, &id.site_user).is_none() {
        return fail(1002, "Task not found");
    }
    if st.dl.cancel(&tid) {
        st.dl.persist(&st.store);
        env(json!({"status":"cancelled"}))
    } else {
        fail(1002, "Task not found or cannot be cancelled")
    }
}
pub async fn dl_file(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path((_src, tid)): Path<(String, String)>,
) -> Response {
    if id.site_user.is_empty() {
        return (
            StatusCode::UNAUTHORIZED,
            Json(errst(1014, "Not authenticated")),
        )
            .into_response();
    }
    let Some(t) = st.dl.snapshot(&tid, &id.site_user) else {
        return (StatusCode::NOT_FOUND, "Zip not available").into_response();
    };
    if s(t.get("status")) != "completed" {
        return (StatusCode::NOT_FOUND, "Zip not available").into_response();
    }
    let zp = s(t.get("zip_path"));
    let f = match tokio::fs::File::open(&zp).await {
        Ok(f) => f,
        Err(_) => return (StatusCode::NOT_FOUND, "File not found").into_response(),
    };
    let len = f.metadata().await.map(|x| x.len()).unwrap_or(0);
    let stream = tokio_util::io::ReaderStream::new(f);
    let mut r = Response::new(Body::from_stream(stream));
    let ext = std::path::Path::new(&zp)
        .extension()
        .and_then(|x| x.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let content_type = match ext.as_str() {
        "txt" => "text/plain; charset=utf-8",
        "epub" => "application/epub+zip",
        "zip" => "application/zip",
        _ => "application/octet-stream",
    };
    r.headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    r.headers_mut().insert(
        header::CONTENT_LENGTH,
        HeaderValue::from_str(&len.to_string()).unwrap(),
    );
    if let Some(name) = std::path::Path::new(&zp)
        .file_name()
        .and_then(|x| x.to_str())
    {
        let cd = content_disposition_attachment(name);
        if let Ok(v) = HeaderValue::from_str(&cd) {
            r.headers_mut().insert(header::CONTENT_DISPOSITION, v);
        }
    }
    r
}
pub fn content_disposition_attachment(name: &str) -> String {
    let ascii_fallback: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let fallback = if ascii_fallback.trim_matches('_').is_empty() {
        "download".to_string()
    } else {
        ascii_fallback
    };
    let mut encoded = String::with_capacity(name.len() * 3);
    for &b in name.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            encoded.push(b as char);
        } else {
            encoded.push_str(&format!("%{b:02X}"));
        }
    }
    format!("attachment; filename=\"{fallback}\"; filename*=UTF-8''{encoded}")
}
pub async fn cache_stats(State(st): State<AppState>) -> Json<Value> {
    env(
        json!({"upstream_api":st.jm.cache_stats(),"packed_responses":json_resp_cache_stats(),"images":st.img.stats(),"downloads":{"tasks":st.dl.tasks.len()}}),
    )
}
pub async fn cache_cleanup(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    if id.site_user.is_empty() {
        return (
            StatusCode::UNAUTHORIZED,
            Json(errst(1014, "Not authenticated")),
        )
            .into_response();
    }
    let is_admin = st.store.read_doc("site_users.json", |users| {
        site_user(users, &id.site_user)
            .and_then(|x| x.get("is_admin"))
            .and_then(|x| x.as_bool())
            .unwrap_or(false)
    });
    let min_keep = if is_admin { 0 } else { 1 };
    let keep = qi(&q, "keep_days", 7).max(min_keep);
    let cutoff = now().saturating_sub(keep.saturating_mul(86400));
    let dir = (*st.dl.dir).clone();
    let removed = tokio::task::spawn_blocking(move || {
        let mut removed = 0;
        if let Ok(rd) = std::fs::read_dir(&dir) {
            for e in rd.flatten() {
                if let Ok(md) = e.metadata() {
                    if md
                        .modified()
                        .ok()
                        .and_then(|x| x.duration_since(std::time::UNIX_EPOCH).ok())
                        .map(|x| x.as_secs() as i64)
                        .unwrap_or(0)
                        < cutoff
                    {
                        if std::fs::remove_file(e.path()).is_ok() {
                            removed += 1
                        }
                    }
                }
            }
        }
        removed
    })
    .await
    .unwrap_or(0);
    env(json!({"removed_dirs":removed,"removed_work":removed,"keep_days":keep})).into_response()
}

fn novel_public(t: &Value, src: &str) -> Value {
    let mut x = t.clone();
    if let Some(m) = x.as_object_mut() {
        m.remove("owner");
        m.remove("zip_path");
        m.remove("identity");
        if m.get("status").and_then(|v| v.as_str()) == Some("completed") {
            let id = s(m.get("task_id"));
            m.insert(
                "download_url".into(),
                json!(format!("/api/v2/{src}/novel/export/tasks/{id}/download")),
            );
        }
    }
    x
}
pub async fn novel_export_create(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path(src): Path<String>,
    Json(body): Json<Value>,
) -> Json<Value> {
    if id.site_user.is_empty() {
        return fail(1014, "Not authenticated");
    }
    if src != "jm" {
        return fail(1002, "Not supported source");
    }
    let nid = s(body.get("novel_id"));
    if nid.is_empty() {
        return fail(1002, "Missing novel_id");
    }
    if st.dl.queued_count(&id.site_user) >= dl_max_queued() {
        return fail(1006, "排队中的导出任务已达上限");
    }
    let mut chapters = arr(body.get("chapters"))
        .iter()
        .map(|x| json!({"id":s(x.get("id")),"title":s(x.get("title"))}))
        .filter(|x| !s(x.get("id")).is_empty())
        .collect::<Vec<_>>();
    let mut title = s(body.get("novel_title"));
    let mut author = s(body.get("author"));
    if body
        .get("include_all")
        .and_then(|x| x.as_bool())
        .unwrap_or(false)
        || chapters.is_empty()
        || title.is_empty()
    {
        if let Ok(v) = jm_data(&st, &id, "/novel", vec![("nid".into(), nid.clone())], true).await {
            if chapters.is_empty() {
                chapters=arr(v.get("series")).iter().enumerate().map(|(idx,e)|json!({"id":s(e.get("id")),"title":if s(e.get("name")).is_empty(){format!("第 {} 章",idx+1)}else{s(e.get("name"))}})).filter(|x|!s(x.get("id")).is_empty()).collect()
            }
            if title.is_empty() {
                title = s(v.get("name"))
            }
            if author.is_empty() {
                author = crate::util::author(v.get("author"))
            }
        }
    }
    if chapters.is_empty() {
        return fail(1002, "没有可导出章节");
    }
    if title.is_empty() {
        title = nid.clone()
    }
    let tid = uuid::Uuid::new_v4().to_string();
    let lang = if s(body.get("lang")) == "cn" {
        "cn"
    } else {
        "tw"
    };
    let format = if s(body.get("format")) == "epub" {
        "epub"
    } else {
        "txt"
    };
    st.stats.record_work(
        &src,
        "novel",
        &nid,
        crate::stats::WorkEvent::Download,
        &title,
    );
    let task = json!({"task_id":tid,"novel_id":nid,"novel_title":title,"author":author,"lang":lang,"format":format,"status":"queued","stage":"queued","message":"排队中","total_chapters":chapters.len(),"downloaded_chapters":0,"failed_chapters":0,"percent":0,"chapters":chapters,"source":src,"owner":id.site_user,"identity":id.user,"created_at":now()});
    st.dl.insert(tid.clone(), task.clone());
    st.dl.persist(&st.store);
    let st2 = st.clone();
    let tid2 = tid.clone();
    tokio::spawn(async move { crate::download::run_novel_task(st2, tid2).await });
    env(novel_public(&task, &src))
}
pub async fn novel_export_get(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path((src, tid)): Path<(String, String)>,
) -> Json<Value> {
    if id.site_user.is_empty() {
        return fail(1014, "Not authenticated");
    }
    match st.dl.snapshot(&tid, &id.site_user) {
        Some(t) => env(novel_public(&t, &src)),
        None => fail(1002, "Task not found"),
    }
}
pub async fn novel_export_cancel(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path((_src, tid)): Path<(String, String)>,
) -> Json<Value> {
    if id.site_user.is_empty() {
        return fail(1014, "Not authenticated");
    }
    if st.dl.snapshot(&tid, &id.site_user).is_none() {
        return fail(1002, "Task not found");
    }
    if st.dl.cancel(&tid) {
        st.dl.persist(&st.store);
        env(json!({"status":"cancelled"}))
    } else {
        fail(1002, "Task not found or cannot be cancelled")
    }
}
pub async fn novel_export_file(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path((_src, tid)): Path<(String, String)>,
) -> Response {
    dl_file(State(st), Extension(id), Path((_src, tid))).await
}
