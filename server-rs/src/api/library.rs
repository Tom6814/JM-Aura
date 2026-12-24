use super::*;

fn aura_file(user: &str) -> String {
    format!("aura/{}.json", crate::state::safe_user(user))
}
pub(super) fn aura_prepare(st: &AppState, user: &str) -> String {
    let file = aura_file(user);
    if !st.store.path(&file).exists() {
        if let Some(v) = st
            .store
            .doc("aura_library.json")
            .pointer(&format!("/users/{user}"))
            .cloned()
            .filter(|x| x.is_object())
        {
            st.store.update(&file, json!({}), true, |d| *d = v);
        }
    }
    file
}
pub(super) fn aura_user_doc(st: &AppState, user: &str) -> Value {
    let file = aura_prepare(st, user);
    st.store.doc(&file)
}
pub(super) fn history_source(src: &str) -> String {
    match src {
        "bika" | "copy" => src.to_string(),
        _ => "jm".to_string(),
    }
}
pub(super) fn canonical_history_key(source: &str, comic: &str) -> String {
    let src = history_source(source);
    let stripped = comic
        .strip_prefix(&format!("{src}:"))
        .unwrap_or(comic)
        .trim();
    format!("{src}:{stripped}")
}
pub(super) fn parse_history_key(key: &str, rec: &Value) -> (String, String) {
    if let Some((src, comic)) = key.split_once(':') {
        if matches!(src, "jm" | "bika" | "copy") && !comic.is_empty() {
            return (src.to_string(), comic.to_string());
        }
    }
    (history_source(&s(rec.get("source"))), key.to_string())
}
pub(super) fn merged_history_rows(h: serde_json::Map<String, Value>) -> Vec<(String, String, Value)> {
    let mut merged: HashMap<(String, String), Value> = HashMap::new();
    for (key, rec) in h {
        let (source, comic) = parse_history_key(&key, &rec);
        if comic.is_empty() {
            continue;
        }
        let k = (source, comic);
        let replace = merged
            .get(&k)
            .map(|old| i(rec.get("timestamp")) >= i(old.get("timestamp")))
            .unwrap_or(true);
        if replace {
            merged.insert(k, rec);
        }
    }
    let mut xs = merged
        .into_iter()
        .map(|((source, comic), rec)| (source, comic, rec))
        .collect::<Vec<_>>();
    xs.sort_by_key(|(_, _, r)| -i(r.get("timestamp")));
    xs
}
pub async fn aura_history_get(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Query(q): Query<HashMap<String, String>>,
) -> Json<Value> {
    if id.site_user.is_empty() {
        return fail(1014, "Not authenticated");
    }
    let limit = qi(&q, "limit", 50).clamp(1, 500) as usize;
    let d = aura_user_doc(&st, &id.site_user);
    let h = d
        .get("history")
        .and_then(|x| x.as_object())
        .cloned()
        .unwrap_or_default();
    let mut xs = merged_history_rows(h);
    xs.truncate(limit);
    let out=xs.into_iter().map(|(source,aid,r)|json!({"album_id":aid,"album_title":s(r.get("album_title")),"photo_id":s(r.get("photo_id")),"title":s(r.get("title")),"page_index":i(r.get("page_index")).max(0),"timestamp":i(r.get("timestamp")),"type":if s(r.get("type")).is_empty(){"comic".into()}else{s(r.get("type"))},"scroll_pct":f(r.get("scroll_pct")).clamp(0.0,1.0),"source":source,"lang":s(r.get("lang"))})).collect::<Vec<_>>();
    env(json!(out))
}
pub async fn aura_history_post(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Json(body): Json<Value>,
) -> Json<Value> {
    if id.site_user.is_empty() {
        return fail(1014, "Not authenticated");
    }
    let aid = s(body.get("album_id"));
    if aid.is_empty() {
        return fail(1002, "Missing album_id");
    }
    let afile = aura_prepare(&st, &id.site_user);
    st.store.update(&afile, json!({}), false, |d| {
        let b = d.as_object_mut().unwrap();
        if !b.contains_key("history") {
            b.insert("history".into(), json!({}));
        }
        let h = b.get_mut("history").unwrap().as_object_mut().unwrap();
        let preliminary_key = canonical_history_key(&s(body.get("source")), &aid);
        let legacy_key = if s(body.get("source")).is_empty() || s(body.get("source")) == "jm" {
            aid.clone()
        } else {
            String::new()
        };
        let mut rec = h
            .get(&preliminary_key)
            .cloned()
            .or_else(|| h.get(&legacy_key).cloned())
            .unwrap_or(json!({}));
        let m = rec.as_object_mut().unwrap();
        for (srckey, dst) in [
            ("album_title", "album_title"),
            ("photo_id", "photo_id"),
            ("title", "title"),
            ("type", "type"),
            ("source", "source"),
            ("lang", "lang"),
        ] {
            if let Some(x) = body
                .get(srckey)
                .and_then(|x| x.as_str())
                .filter(|x| !x.trim().is_empty())
            {
                m.insert(dst.into(), json!(x.trim()));
            }
        }
        if let Some(x) = body.get("page_index") {
            m.insert("page_index".into(), json!(i(Some(x)).max(0)));
        }
        if let Some(x) = body.get("scroll_pct") {
            m.insert("scroll_pct".into(), json!(f(Some(x)).clamp(0.0, 1.0)));
        }
        let mut ts = i(body.get("timestamp"));
        if ts <= 0 {
            ts = now() * 1000
        }
        m.insert("timestamp".into(), json!(ts));
        let key = canonical_history_key(&s(rec.get("source")), &aid);
        h.insert(key, rec);
    });
    env(json!({"status":"success"}))
}
pub async fn reader_settings_get(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
) -> Json<Value> {
    if id.site_user.is_empty() {
        return fail(1014, "Not authenticated");
    }
    let v = aura_user_doc(&st, &id.site_user)
        .get("reader_settings")
        .cloned()
        .unwrap_or(Value::Null);
    env(if v.is_null() { Value::Null } else { v })
}
pub async fn reader_settings_put(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Json(body): Json<Value>,
) -> Json<Value> {
    if id.site_user.is_empty() {
        return fail(1014, "Not authenticated");
    }
    let afile = aura_prepare(&st, &id.site_user);
    st.store.update(&afile, json!({}), false, |d| {
        let b = d.as_object_mut().unwrap();
        let old = b.get("reader_settings").cloned().unwrap_or(json!({}));
        let mut m = old.as_object().cloned().unwrap_or_default();
        let mut changed = false;
        for (k, lo, hi) in [
            ("width", 20, 100),
            ("gap", 0, 50),
            ("initial", 1, 12),
            ("batch", 1, 6),
            ("keep_pages", 1, 4),
        ] {
            if let Some(x) = body.get(k) {
                m.insert(k.into(), json!(i(Some(x)).clamp(lo, hi)));
                changed = true;
            }
        }
        if changed {
            let ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as i64;
            m.insert("updated_at".into(), json!(ms));
            b.insert("reader_settings".into(), Value::Object(m));
        }
    });
    let v = aura_user_doc(&st, &id.site_user)
        .get("reader_settings")
        .cloned()
        .unwrap_or(Value::Null);
    env(v)
}

pub(super) fn novel_list_out(v: &Value) -> Vec<Value> {
    list_content(v).iter().filter_map(novel_summary).collect()
}
pub async fn v2_novels(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path(src): Path<String>,
    Query(q): Query<HashMap<String, String>>,
    h: HeaderMap,
) -> Response {
    if src != "jm" {
        return fail(1002, "Not supported source").into_response();
    }
    let page = qv(&q, "page", "1");
    let order = qv(&q, "o", "mr");
    let packed_key = format!("novels:{page}:{order}");
    if let Some(r) = packed_lookup(&packed_key, &h) {
        return r;
    }
    match jm_data(
        &st,
        &id,
        "/novels",
        vec![("page".into(), page.clone()), ("o".into(), order.clone())],
        true,
    )
    .await
    {
        Ok(v) => packed_json(
            packed_key,
            30,
            &h,
            json!({"list":novel_list_out(&v),"total":i(v.get("total"))}),
        ),
        Err(e) => fail(1002, &e).into_response(),
    }
}
pub async fn v2_novel_search(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path(src): Path<String>,
    Query(q): Query<HashMap<String, String>>,
    h: HeaderMap,
) -> Response {
    if src != "jm" {
        return fail(1002, "Not supported source").into_response();
    }
    let kw = qv(&q, "q", "");
    let page = qv(&q, "page", "1");
    st.stats.record_search("jm:novel", &kw);
    let order = qv(&q, "o", "mr");
    let packed_key = format!("novelsearch:{kw}:{page}:{order}");
    if let Some(r) = packed_lookup(&packed_key, &h) {
        return r;
    }
    match jm_data(
        &st,
        &id,
        "/search_novels",
        vec![
            ("search_query".into(), kw.clone()),
            ("page".into(), page.clone()),
            ("o".into(), order.clone()),
        ],
        true,
    )
    .await
    {
        Ok(v) => packed_json(
            packed_key,
            30,
            &h,
            json!({"list":novel_list_out(&v),"total":i(v.get("total")),"redirect_aid":s(v.get("redirect_aid"))}),
        ),
        Err(e) => fail(1002, &e).into_response(),
    }
}
pub async fn v2_novel(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path((src, nid)): Path<(String, String)>,
) -> Json<Value> {
    if src != "jm" {
        return fail(1002, "Not supported source");
    }
    st.stats
        .record_work(&src, "novel", &nid, crate::stats::WorkEvent::Detail, "");
    match jm_data(&st, &id, "/novel", vec![("nid".into(), nid.clone())], true).await {
        Ok(v) => {
            let mut chapters = vec![];
            for (idx, ep) in arr(v.get("series")).iter().enumerate() {
                let cid = s(ep.get("id"));
                if cid.is_empty() {
                    continue;
                }
                let mut title = s(ep.get("name"));
                if title.is_empty() {
                    title = format!("第 {} 章", idx + 1)
                }
                chapters.push(json!({"id":cid,"title":title,"order":idx}))
            }
            {
                st.stats.title_work(&src, "novel", &nid, &s(v.get("name")));
                let detail = json!({"source":"jm","novel_id":nid,"title":s(v.get("name")),"author":author(v.get("author")),"cover_url":novel_cover_url(&nid),"description":s(v.get("description")),"tags":tags(v.get("tags")),"category":null,"is_favorite":v.get("is_favorite").cloned().unwrap_or(Value::Null),"chapters":chapters,"raw":v});
                env(mark_detail(&st, &id, &src, detail).await)
            }
        }
        Err(e) => fail(1002, &e),
    }
}
pub async fn v2_novel_chapter(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path((src, cid)): Path<(String, String)>,
    Query(q): Query<HashMap<String, String>>,
) -> Json<Value> {
    if src != "jm" {
        return fail(1002, "Not supported source");
    }
    match jm_data(
        &st,
        &id,
        "/novelchapters",
        vec![
            ("ncid".into(), cid.clone()),
            ("lang".into(), qv(&q, "lang", "tw")),
        ],
        true,
    )
    .await
    {
        Ok(v) => {
            let nid = s(v.get("nid"));
            if !nid.is_empty() {
                st.stats
                    .record_work(&src, "novel", &nid, crate::stats::WorkEvent::Read, "");
            }
            env(
                json!({"source":"jm","chapter_id":if s(v.get("id")).is_empty(){cid}else{s(v.get("id"))},"title":if s(v.get("name")).is_empty(){s(v.get("title"))}else{s(v.get("name"))},"content":s(v.get("content")),"raw":v}),
            )
        }
        Err(e) => fail(1002, &e),
    }
}

pub(super) async fn jm_post_data(
    st: &AppState,
    id: &Identity,
    path: &str,
    form: Vec<(String, String)>,
) -> Result<Value, String> {
    let ck = st.store.read_cookies(&id.user);
    let b = match st.jm.post(path, form.clone(), ck).await {
        Ok(x) => x,
        Err(e) => {
            if e.contains("HTTP 401") && jm_relogin_saved(st, id).await {
                let ck = st.store.read_cookies(&id.user);
                st.jm.post(path, form, ck).await?
            } else {
                return Err(e);
            }
        }
    };
    parsev(&b)
}
pub(super) fn adapt_favorites(v: &Value) -> Value {
    if !v.is_object() {
        return json!({"content":[],"total":0,"pages":1,"folders":[]});
    }
    let content_src = if truthy(v.get("content").unwrap_or(&Value::Null)) {
        arr(v.get("content"))
    } else {
        arr(v.get("list"))
    };
    let mut content = vec![];
    for item in content_src {
        let Some(m) = item.as_object() else {
            continue;
        };
        let aid = s(m.get("id").or(m.get("album_id")));
        if aid.is_empty() {
            continue;
        }
        let mut image = s(m.get("image"));
        if image.is_empty() {
            image = cover_url(&aid);
        }
        let mut category = cat_title(m.get("category"));
        if category.is_empty() {
            category = "Favorite".into();
        }
        content.push(json!({"album_id":aid,"title":s(m.get("name").or(m.get("title"))),"author":author(m.get("author")),"image":image,"category":category}));
    }
    let folder_src = if truthy(v.get("folder_list").unwrap_or(&Value::Null)) {
        arr(v.get("folder_list"))
    } else {
        arr(v.get("folders"))
    };
    let folders = folder_src
        .iter()
        .filter_map(|f| {
            let m = f.as_object()?;
            let mut id = s(m.get("FID").or(m.get("id")));
            if id.is_empty() {
                id = "0".into();
            }
            Some(json!({"id":id,"name":s(m.get("name"))}))
        })
        .collect::<Vec<_>>();
    let total = if truthy(v.get("total").unwrap_or(&Value::Null)) {
        i(v.get("total"))
    } else {
        0
    };
    let mut page_size = content.len() as i64;
    if truthy(v.get("count").unwrap_or(&Value::Null)) {
        page_size = i(v.get("count"));
    }
    let pages_raw = if truthy(v.get("page_count").unwrap_or(&Value::Null)) {
        i(v.get("page_count"))
    } else {
        i(v.get("pages"))
    };
    let pages = if pages_raw > 0 {
        pages_raw
    } else if total > 0 && page_size > 0 {
        (total + page_size - 1) / page_size
    } else {
        1
    };
    json!({"content":content,"total":total,"pages":pages,"folders":folders})
}
fn jm_favorite_ids(st: &AppState, identity: &str) -> Vec<String> {
    let mut out = arr(Some(&jm_store_field(st, identity, "favorite_ids")))
        .iter()
        .map(|x| s(Some(x)))
        .filter(|x| !x.is_empty())
        .collect::<Vec<_>>();
    if let Some(m) = st
        .store
        .doc("jm_favorites.json")
        .get(identity)
        .and_then(|x| x.as_object())
    {
        out.extend(m.keys().cloned());
    }
    out.sort();
    out.dedup();
    out
}
fn write_jm_favorite_ids(st: &AppState, identity: &str, ids: Vec<String>) {
    st.store
        .update("jm.json", json!({"v":1,"users":{}}), false, |d| {
            if !d.is_object() {
                *d = json!({"v":1,"users":{}});
            }
            let root = d.as_object_mut().unwrap();
            root.insert("v".into(), json!(1));
            if !root.contains_key("users") {
                root.insert("users".into(), json!({}));
            }
            let users = root.get_mut("users").unwrap().as_object_mut().unwrap();
            if !users.contains_key(identity) {
                users.insert(identity.into(), json!({}));
            }
            let b = users.get_mut(identity).unwrap().as_object_mut().unwrap();
            b.insert("favorite_ids".into(), json!(ids));
        });
}
fn add_jm_favorite_ids(st: &AppState, identity: &str, add: &[String]) {
    if add.is_empty() {
        return;
    }
    let mut ids = jm_favorite_ids(st, identity);
    for x in add {
        if !x.is_empty() && !ids.contains(x) {
            ids.push(x.clone());
        }
    }
    ids.sort();
    ids.dedup();
    write_jm_favorite_ids(st, identity, ids);
}
pub async fn v2_favorites(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path(src): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Json<Value> {
    let page = qv(&q, "page", "1");
    if src == "copy" {
        let tok = copy_user_token(&st, &id).await;
        if tok.is_empty() {
            return fail(1002, "请先登录拷贝漫画账号");
        }
        let mut out = st.copy.favorites(&tok, qi(&q, "page", 1)).await;
        if let Err(e) = &out {
            if copy_auth_expired(e) {
                let fresh = copy_relogin(&st, &id).await;
                if !fresh.is_empty() {
                    out = st.copy.favorites(&fresh, qi(&q, "page", 1)).await;
                }
            }
        }
        return match out {
            Ok(v) => env(v),
            Err(e) => fail(1002, &e),
        };
    }
    if src == "bika" {
        let tok = bika_user_token(&st, &id).await;
        if tok.is_empty() {
            return fail(1002, "请先登录哔咔账号");
        }
        match st
            .bika
            .request(
                reqwest::Method::GET,
                "/users/favourite",
                vec![("s".into(), "dd".into()), ("page".into(), page)],
                None,
                &tok,
            )
            .await
        {
            Ok(d) => {
                let docs = d
                    .pointer("/comics/docs")
                    .and_then(|x| x.as_array())
                    .cloned()
                    .unwrap_or_default();
                return env(
                    json!({"items":docs.iter().filter_map(bika_sum_fav).collect::<Vec<_>>(),"folders":[],"pages":d.pointer("/comics/pages").cloned().unwrap_or(json!(1))}),
                );
            }
            Err(e) => return fail(1002, &e),
        }
    }
    match jm_data(
        &st,
        &id,
        "/favorite",
        vec![
            ("page".into(), page),
            ("folder_id".into(), qv(&q, "folder_id", "0")),
            ("o".into(), "mr".into()),
        ],
        false,
    )
    .await
    {
        Ok(v) => {
            let v = adapt_favorites(&v);
            let ids = arr(v.get("content"))
                .iter()
                .map(|x| s(x.get("album_id")))
                .filter(|x| !x.is_empty())
                .collect::<Vec<_>>();
            add_jm_favorite_ids(&st, &id.user, &ids);
            let items = v2list(&v, false);
            env(
                json!({"items":items,"folders":v.get("folders").cloned().unwrap_or(json!([])),"pages":v.get("pages").cloned().unwrap_or(json!(1))}),
            )
        }
        Err(e) => fail(1002, &e),
    }
}
pub async fn legacy_favorites(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Query(q): Query<HashMap<String, String>>,
) -> Json<Value> {
    match jm_data(
        &st,
        &id,
        "/favorite",
        vec![
            ("page".into(), qv(&q, "page", "1")),
            ("folder_id".into(), qv(&q, "folder_id", "0")),
            ("o".into(), "mr".into()),
        ],
        false,
    )
    .await
    {
        Ok(v) => {
            let v = adapt_favorites(&v);
            let ids = arr(v.get("content"))
                .iter()
                .map(|x| s(x.get("album_id")))
                .filter(|x| !x.is_empty())
                .collect::<Vec<_>>();
            add_jm_favorite_ids(&st, &id.user, &ids);
            env(v)
        }
        Err(e) => fail(1002, &e),
    }
}
fn fav_state(raw: &Value, desired: Option<bool>, cur: bool) -> bool {
    if let Some(x) = raw
        .get("type")
        .or(raw.get("action"))
        .or(raw.get("op"))
        .and_then(|x| x.as_str())
    {
        match x.to_lowercase().as_str() {
            "add" | "added" | "favorite" | "fav" | "on" | "1" | "true" => return true,
            "del" | "delete" | "removed" | "remove" | "unfavorite" | "off" | "0" | "false" => {
                return false
            }
            _ => {}
        }
    }
    if let Some(b) = raw.get("is_favorite").and_then(|x| x.as_bool()) {
        return b;
    }
    desired.unwrap_or(!cur)
}
pub(super) fn local_fav(st: &AppState, user: &str, cid: &str) -> bool {
    !cid.is_empty() && jm_favorite_ids(st, user).iter().any(|x| x == cid)
}
fn set_local_fav(st: &AppState, user: &str, cid: &str, on: bool) {
    st.store.update("jm_favorites.json", json!({}), false, |d| {
        let root = d.as_object_mut().unwrap();
        if !root.contains_key(user) {
            root.insert(user.into(), json!({}));
        }
        let m = root.get_mut(user).unwrap().as_object_mut().unwrap();
        if on {
            m.insert(cid.into(), json!({"at":now()}));
        } else {
            m.remove(cid);
        }
    });
    let mut ids = jm_favorite_ids(st, user);
    if on {
        if !ids.iter().any(|x| x == cid) {
            ids.push(cid.to_string());
        }
    } else {
        ids.retain(|x| x != cid);
    }
    ids.sort();
    ids.dedup();
    write_jm_favorite_ids(st, user, ids);
}
pub async fn v2_favorite_state(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path((src, cid)): Path<(String, String)>,
) -> Json<Value> {
    if src != "copy" {
        return fail(1002, "该源不支持独立收藏状态查询");
    }
    let tok = copy_user_token(&st, &id).await;
    if tok.is_empty() {
        return env(json!({"logged_in":false,"is_favorite":false}));
    }
    let mut state = st.copy.favorite_collect_id_cached(&tok, &cid).await;
    if let Err(e) = &state {
        if copy_auth_expired(e) {
            let fresh = copy_relogin(&st, &id).await;
            if !fresh.is_empty() {
                state = st.copy.favorite_collect_id_cached(&fresh, &cid).await;
            }
        }
    }
    match state {
        Ok(v) => env(json!({"logged_in":true,"is_favorite":v.is_some()})),
        Err(e) => fail(1002, &e),
    }
}

async fn copy_toggle_once(
    st: &AppState,
    tok: &str,
    cid: &str,
    desired: Option<bool>,
) -> Result<(bool, bool), String> {
    let cur = st
        .copy
        .favorite_collect_id(tok, cid)
        .await?
        .is_some();
    let target = desired.unwrap_or(!cur);
    if target == cur {
        return Ok((cur, true));
    }
    if target {
        st.copy.add_favorite(tok, cid).await?;
    } else {
        st.copy.remove_favorite(tok, cid).await?;
    }
    crate::copy::Copy::favorite_cache_set(tok, cid, target.then_some(1));
    Ok((target, false))
}

pub async fn v2_toggle_favorite(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path((src, cid)): Path<(String, String)>,
    body: Option<Json<Value>>,
) -> Json<Value> {
    let desired = body.and_then(|x| x.get("desired_state").and_then(|v| v.as_bool()));
    if src == "copy" {
        let tok = copy_user_token(&st, &id).await;
        if tok.is_empty() {
            return fail(1002, "请先登录拷贝漫画账号");
        }
        let mut out = copy_toggle_once(&st, &tok, &cid, desired).await;
        if let Err(e) = &out {
            if copy_auth_expired(e) {
                let fresh = copy_relogin(&st, &id).await;
                if !fresh.is_empty() {
                    out = copy_toggle_once(&st, &fresh, &cid, desired).await;
                }
            }
        }
        return match out {
            Ok((state, skipped)) => env(json!({"result":{"ok":true,"skipped":skipped},"is_favorite":state})),
            Err(e) => fail(1002, &e),
        };
    }
    if src == "bika" {
        let tok = bika_user_token(&st, &id).await;
        if tok.is_empty() {
            return fail(1002, "请先登录哔咔账号");
        }
        match st
            .bika
            .request(
                reqwest::Method::POST,
                &format!("/comics/{cid}/favourite"),
                vec![],
                Some(json!({})),
                &tok,
            )
            .await
        {
            Ok(d) => {
                let inferred = d
                    .get("action")
                    .and_then(|x| x.as_str())
                    .map(|x| x == "favourite")
                    .unwrap_or(desired.unwrap_or(true));
                let actual = st
                    .bika
                    .request(
                        reqwest::Method::GET,
                        &format!("/comics/{cid}"),
                        vec![],
                        None,
                        &tok,
                    )
                    .await
                    .ok()
                    .and_then(|x| {
                        x.get("comic")
                            .cloned()
                            .unwrap_or(x)
                            .get("isFavourite")
                            .and_then(|v| v.as_bool())
                    })
                    .unwrap_or(inferred);
                return env(json!({"result":d,"is_favorite":actual}));
            }
            Err(e) => return fail(1002, &e),
        }
    }
    let cur = local_fav(&st, &id.user, &cid);
    if desired == Some(cur) {
        return env(json!({"result":{"skipped":true},"is_favorite":cur}));
    }
    match jm_post_data(&st, &id, "/favorite", vec![("aid".into(), cid.clone())]).await {
        Ok(raw) => {
            let state = fav_state(&raw, desired, cur);
            set_local_fav(&st, &id.user, &cid, state);
            env(json!({"result":raw,"is_favorite":state}))
        }
        Err(e) => fail(1002, &e),
    }
}
pub async fn legacy_favorite_folder(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Json(body): Json<Value>,
) -> Json<Value> {
    let mut form = vec![("type".into(), s(body.get("type")))];
    for k in ["folder_id", "folder_name", "aid"] {
        let v = s(body.get(k));
        if !v.is_empty() {
            form.push((k.into(), v))
        }
    }
    if !form.iter().any(|(k, _)| k == "aid") {
        let aid = s(body.get("album_id"));
        if !aid.is_empty() {
            form.push(("aid".into(), aid));
        }
    }
    match jm_post_data(&st, &id, "/favorite_folder", form).await {
        Ok(v) => env(v),
        Err(e) => fail(1002, &e),
    }
}
fn bika_comment_node(item: &Value) -> Value {
    let user = item.get("_user").cloned().unwrap_or(json!({}));
    let avatar = user.get("avatar").cloned().unwrap_or(json!({}));
    let rawav = bika_img_kind(
        &s(avatar.get("fileServer")),
        &s(avatar.get("path")),
        "creator",
    );
    let avatar_url = if rawav.is_empty() {
        Value::Null
    } else {
        json!(format!(
            "/api/image-proxy.jpg?url={}",
            url::form_urlencoded::byte_serialize(rawav.as_bytes()).collect::<String>()
        ))
    };
    let mut reply_count = i(item.get("commentsCount"));
    if reply_count == 0 {
        reply_count = i(item.get("totalComments"));
    }
    let content = sanitize_comment_text(&s(item.get("content")))
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    json!({"CID":s(item.get("_id").or(item.get("id"))),"nickname":s(user.get("name")),"username":s(user.get("name")),"avatar":avatar_url,"content":content,"created_at":s(item.get("created_at")),"likes":i(item.get("likesCount")),"reply_count":reply_count,"replys":[]})
}

pub async fn v2_comments(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path((src, cid)): Path<(String, String)>,
    Query(q): Query<HashMap<String, String>>,
) -> Json<Value> {
    let page = qv(&q, "page", "1");
    if src == "copy" {
        return match st.copy.comments(&cid, qi(&q, "page", 1)).await {
            Ok(v) => env(sanitize_comments(v)),
            Err(e) => fail(1002, &e),
        };
    }
    if src == "bika" {
        let tok = bika_token(&st, &id).await;
        match st
            .bika
            .request(
                reqwest::Method::GET,
                &format!("/comics/{cid}/comments"),
                vec![("page".into(), page)],
                None,
                &tok,
            )
            .await
        {
            Ok(d) => {
                let docs = d
                    .pointer("/comments/docs")
                    .and_then(|x| x.as_array())
                    .cloned()
                    .unwrap_or_default();
                let mut list = docs.iter().map(bika_comment_node).collect::<Vec<_>>();
                let total = {
                    let t = i(d.pointer("/comments/total"));
                    if t == 0 {
                        list.len() as i64
                    } else {
                        t
                    }
                };
                let jobs = list
                    .iter()
                    .enumerate()
                    .filter_map(|(idx, x)| {
                        if i(x.get("reply_count")) > 0 {
                            let cid = s(x.get("CID"));
                            if !cid.is_empty() {
                                Some((idx, cid))
                            } else {
                                None
                            }
                        } else {
                            None
                        }
                    })
                    .collect::<Vec<_>>();
                if !jobs.is_empty() {
                    let children: Vec<_> =
                        futures::stream::iter(jobs.into_iter().take(20).map(|(idx, cid)| {
                            let st = st.clone();
                            let tok = tok.clone();

                            async move {
                                let kids = st
                                    .bika
                                    .request(
                                        reqwest::Method::GET,
                                        &format!("/comments/{cid}/childrens"),
                                        vec![("page".into(), "1".into())],
                                        None,
                                        &tok,
                                    )
                                    .await
                                    .ok()
                                    .map(|d| {
                                        arr(d.pointer("/comments/docs"))
                                            .iter()
                                            .map(bika_comment_node)
                                            .collect::<Vec<_>>()
                                    })
                                    .unwrap_or_default();
                                (idx, kids)
                            }
                        }))
                        .buffered(6)
                        .collect()
                        .await;
                    for (idx, kids) in children {
                        if let Some(node) = list.get_mut(idx).and_then(|x| x.as_object_mut()) {
                            node.insert("replys".into(), json!(kids));
                        }
                    }
                }
                return env(json!({"list":list,"total":total}));
            }
            Err(e) => return fail(1002, &e),
        }
    }
    match jm_data(
        &st,
        &id,
        "/forum",
        vec![
            ("mode".into(), "manhua".into()),
            ("aid".into(), cid),
            ("page".into(), page),
        ],
        false,
    )
    .await
    {
        Ok(v) => env(sanitize_comments(v)),
        Err(e) => fail(1002, &e),
    }
}
pub async fn v2_send_comment(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path((src, cid)): Path<(String, String)>,
    Json(body): Json<Value>,
) -> Json<Value> {
    let content = s(body.get("content"));
    if content.is_empty() {
        return fail(1002, "Field required");
    }
    let reply = s(body.get("reply_to"));
    if src == "copy" {
        return fail(1002, "拷贝漫画总评仅支持读取，官方公开接口暂未提供发布入口");
    }
    if src == "bika" {
        let tok = bika_user_token(&st, &id).await;
        if tok.is_empty() {
            return fail(1002, "请先登录哔咔账号");
        }
        let (path, bodyv) = if reply.is_empty() {
            (
                format!("/comics/{cid}/comments"),
                json!({"content":content}),
            )
        } else {
            (format!("/comments/{reply}"), json!({"content":content}))
        };
        match st
            .bika
            .request(reqwest::Method::POST, &path, vec![], Some(bodyv), &tok)
            .await
        {
            Ok(d) => return env(json!({"result":d})),
            Err(e) => return fail(1002, &e),
        }
    }
    let mut form = vec![("comment".into(), content), ("aid".into(), cid)];
    if !reply.is_empty() {
        form.push(("comment_id".into(), reply))
    }
    match jm_post_data(&st, &id, "/comment", form).await {
        Ok(v) => env(sanitize_comments(v)),
        Err(e) => fail(1002, &e),
    }
}
pub async fn v2_like_comment(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path((src, cid)): Path<(String, String)>,
) -> Json<Value> {
    if src == "bika" {
        return fail(1002, "哔咔暂不支持评论点赞");
    }
    match jm_post_data(&st, &id, "/comment/like", vec![("cid".into(), cid)]).await {
        Ok(v) => env(v),
        Err(e) => fail(1002, &e),
    }
}
pub async fn v2_like_comic(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path((src, cid)): Path<(String, String)>,
) -> Json<Value> {
    if src == "bika" {
        let tok = bika_user_token(&st, &id).await;
        if tok.is_empty() {
            return fail(1002, "请先登录哔咔账号");
        }
        match st
            .bika
            .request(
                reqwest::Method::POST,
                &format!("/comics/{cid}/like"),
                vec![],
                Some(json!({})),
                &tok,
            )
            .await
        {
            Ok(d) => return env(json!({"result":d})),
            Err(e) => return fail(1002, &e),
        }
    }
    fail(1002, "JM comic like not supported in current API")
}

pub(super) fn adapt_novel_favorites(v: &Value) -> Value {
    if !v.is_object() {
        return json!({"content":[],"total":0,"pages":1,"folders":[]});
    }
    let content_src = if truthy(v.get("content").unwrap_or(&Value::Null)) {
        arr(v.get("content"))
    } else {
        arr(v.get("list"))
    };
    let mut content = vec![];
    for item in content_src {
        let Some(m) = item.as_object() else {
            continue;
        };
        let nid = s(m.get("id").or(m.get("novel_id")));
        if nid.is_empty() {
            continue;
        }
        let mut image = s(m.get("image"));
        if image.is_empty() {
            image = novel_cover_url(&nid);
        }
        let mut category = cat_title(m.get("category"));
        if category.is_empty() {
            category = "Novel Favorite".into();
        }
        content.push(json!({"novel_id":nid,"title":s(m.get("name").or(m.get("title"))),"author":author(m.get("author")),"image":image,"category":category}));
    }
    let folder_src = if truthy(v.get("folder_list").unwrap_or(&Value::Null)) {
        arr(v.get("folder_list"))
    } else {
        arr(v.get("folders"))
    };
    let folders = folder_src
        .iter()
        .filter_map(|f| {
            let m = f.as_object()?;
            let mut id = s(m.get("FID").or(m.get("id")));
            if id.is_empty() {
                id = "0".into();
            }
            Some(json!({"id":id,"name":s(m.get("name"))}))
        })
        .collect::<Vec<_>>();
    let total = if truthy(v.get("total").unwrap_or(&Value::Null)) {
        i(v.get("total"))
    } else {
        0
    };
    let mut page_size = content.len() as i64;
    if truthy(v.get("count").unwrap_or(&Value::Null)) {
        page_size = i(v.get("count"));
    }
    let pages_raw = if truthy(v.get("page_count").unwrap_or(&Value::Null)) {
        i(v.get("page_count"))
    } else {
        i(v.get("pages"))
    };
    let pages = if pages_raw > 0 {
        pages_raw
    } else if total > 0 && page_size > 0 {
        (total + page_size - 1) / page_size
    } else {
        1
    };
    json!({"content":content,"total":total,"pages":pages,"folders":folders})
}
pub async fn v2_novel_favorites(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path(src): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Json<Value> {
    if src != "jm" {
        return fail(1002, "Not supported source");
    }
    match jm_data(
        &st,
        &id,
        "/novel_favorites",
        vec![
            ("page".into(), qv(&q, "page", "1")),
            ("folder_id".into(), qv(&q, "folder_id", "")),
            ("o".into(), qv(&q, "o", "mr")),
        ],
        false,
    )
    .await
    {
        Ok(v) => {
            let v = adapt_novel_favorites(&v);
            env(
                json!({"list":novel_list_out(&v),"total":i(v.get("total")),"pages":v.get("pages").cloned().unwrap_or(json!(1)),"folders":v.get("folders").cloned().unwrap_or(json!([]))}),
            )
        }
        Err(e) => fail(1002, &e),
    }
}
pub async fn v2_novel_like(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path((src, nid)): Path<(String, String)>,
) -> Json<Value> {
    if src != "jm" {
        return fail(1002, "Not supported source");
    }
    match jm_post_data(&st, &id, "/like", vec![("nid".into(), nid)]).await {
        Ok(v) => env(v),
        Err(e) => fail(1002, &e),
    }
}
pub async fn v2_novel_toggle_favorite(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path((src, nid)): Path<(String, String)>,
    body: Option<Json<Value>>,
) -> Json<Value> {
    if src != "jm" {
        return fail(1002, "Not supported source");
    }
    let desired = body.and_then(|x| x.get("desired_state").and_then(|v| v.as_bool()));
    match jm_post_data(&st, &id, "/novel_favorites", vec![("nid".into(), nid)]).await {
        Ok(raw) => {
            let state = fav_state(&raw, desired, false);
            env(json!({"result":raw,"is_favorite":state}))
        }
        Err(e) => fail(1002, &e),
    }
}
pub async fn v2_novel_favorite_folder(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path((src, nid)): Path<(String, String)>,
    Json(body): Json<Value>,
) -> Json<Value> {
    if src != "jm" {
        return fail(1002, "Not supported source");
    }
    let mut form = vec![("type".into(), s(body.get("type"))), ("nid".into(), nid)];
    for k in ["folder_id", "folder_name"] {
        let v = s(body.get(k));
        if !v.is_empty() {
            form.push((k.into(), v))
        }
    }
    match jm_post_data(&st, &id, "/novel_favorites_folder", form).await {
        Ok(v) => env(json!({"result":v})),
        Err(e) => fail(1002, &e),
    }
}
pub async fn v2_novel_comments(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path((src, nid)): Path<(String, String)>,
    Query(q): Query<HashMap<String, String>>,
) -> Json<Value> {
    if src != "jm" {
        return fail(1002, "Not supported source");
    }
    match jm_data(
        &st,
        &id,
        "/forum",
        vec![
            ("mode".into(), "novel".into()),
            ("nid".into(), nid),
            ("page".into(), qv(&q, "page", "1")),
        ],
        false,
    )
    .await
    {
        Ok(v) => env(sanitize_comments(v)),
        Err(e) => fail(1002, &e),
    }
}
pub async fn v2_novel_send_comment(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path((src, nid)): Path<(String, String)>,
    Json(body): Json<Value>,
) -> Json<Value> {
    if src != "jm" {
        return fail(1002, "Not supported source");
    }
    let content = s(body.get("content"));
    if content.is_empty() {
        return fail(1002, "Field required");
    }
    let mut form = vec![("comment".into(), content), ("nid".into(), nid)];
    let parent = s(body.get("comment_id"));
    if !parent.is_empty() {
        form.push(("comment_id".into(), parent))
    }
    match jm_post_data(&st, &id, "/comment", form).await {
        Ok(v) => env(sanitize_comments(v)),
        Err(e) => fail(1002, &e),
    }
}
