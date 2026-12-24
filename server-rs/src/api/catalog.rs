use super::*;

pub(super) fn parsev(b: &Bytes) -> Result<Value, String> {
    serde_json::from_slice(b).map_err(|e| e.to_string())
}
fn v2sum(item: &Value, withcat: bool) -> Option<Value> {
    let mut x = comic_summary(item)?;
    let mut m = item.clone();
    if let Some(o) = m.as_object_mut() {
        o.insert(
            "album_id".into(),
            x.get("comic_id").cloned().unwrap_or_default(),
        );
    }
    if std::env::var("JM_AURA_LIST_RAW")
        .map(|x| matches!(x.as_str(), "1" | "true" | "on"))
        .unwrap_or(false)
    {
        x.as_object_mut()?.insert("raw".into(), m);
    }
    if !withcat {
        x.as_object_mut()?.remove("category");
    }
    Some(x)
}
pub(super) fn v2list(data: &Value, withcat: bool) -> Vec<Value> {
    let empty = vec![];
    let a = data
        .get("content")
        .or(data.get("list"))
        .and_then(|x| x.as_array())
        .unwrap_or(&empty);
    a.iter().filter_map(|x| v2sum(x, withcat)).collect()
}
pub(super) async fn jm_relogin_saved(st: &AppState, id: &Identity) -> bool {
    if id.site_user.is_empty() {
        return false;
    }
    let (u, p) = cred_get(st, &id.site_user);
    if u.is_empty() || p.is_empty() {
        return false;
    }
    match st.jm.login(&u, &p).await {
        Ok((raw, ck)) => {
            st.store.write_cookies(&id.user, &ck);
            jm_profile_store(st, &id.user, &raw);
            true
        }
        Err(_) => false,
    }
}

pub(super) async fn jm_data(
    st: &AppState,
    id: &Identity,
    path: &str,
    q: Vec<(String, String)>,
    shared: bool,
) -> Result<Value, String> {
    let ck = st.store.read_cookies(&id.user);
    let b = match st.jm.get(path, q.clone(), ck, shared).await {
        Ok(x) => x,
        Err(e) => {
            if e.contains("HTTP 401") && jm_relogin_saved(st, id).await {
                let ck = st.store.read_cookies(&id.user);
                st.jm.get(path, q, ck, shared).await?
            } else {
                return Err(e);
            }
        }
    };
    parsev(&b)
}
fn collect_cover_urls(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::Object(m) => {
            for k in ["image", "cover_url"] {
                if let Some(x) = m.get(k).and_then(|x| x.as_str()) {
                    if x.starts_with("http") && !out.iter().any(|y| y == x) {
                        out.push(x.into())
                    }
                }
            }
            for x in m.values() {
                collect_cover_urls(x, out)
            }
        }
        Value::Array(a) => {
            for x in a {
                collect_cover_urls(x, out)
            }
        }
        _ => {}
    }
}
fn prewarm_covers(st: AppState, v: &Value) {
    let mut urls = vec![];
    collect_cover_urls(v, &mut urls);
    if urls.is_empty() {
        return;
    }
    urls.truncate(240);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(1200)).await;
        futures::stream::iter(urls.into_iter().map(|u| {
            let st = st.clone();
            async move {
                if let Ok(raw) = st.img.fetch_fast(&u, 5).await {
                    if crate::img::dimensions(&raw.0)
                        .map(|(sw, _)| sw > 336)
                        .unwrap_or(false)
                    {
                        let key = format!("thumb:320:{u}");
                        let src = raw.0.clone();
                        let _ = st
                            .img
                            .transform(key, &src, move |b| crate::img::thumb(b, 320))
                            .await;
                    }
                }
            }
        }))
        .buffer_unordered(2)
        .collect::<Vec<_>>()
        .await;
    });
}
fn fillcovers(mut v: Value) -> Value {
    fn walk(v: &mut Value) {
        match v {
            Value::Object(m) => {
                let id = s(m.get("id").or(m.get("album_id")));
                if !id.is_empty() && !truthy(m.get("image").unwrap_or(&Value::Null)) {
                    m.insert("image".into(), json!(cover_url(&id)));
                }
                for x in m.values_mut() {
                    walk(x)
                }
            }
            Value::Array(a) => {
                for x in a {
                    walk(x)
                }
            }
            _ => {}
        }
    }
    walk(&mut v);
    v
}
pub async fn api_promote(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Query(q): Query<HashMap<String, String>>,
    h: HeaderMap,
) -> Response {
    let page = qv(&q, "page", "0");
    let key = format!("promote:{page}");
    if !rule_active(&filter_rule(&st.store, &id.user, "jm")) {
        if let Some(r) = packed_lookup(&key, &h) {
            return r;
        }
    }
    match jm_data(&st, &id, "/promote", vec![("page".into(), page)], true).await {
        Ok(v) => {
            let rule = filter_rule(&st.store, &id.user, "jm");
            if rule_active(&rule) {
                Json(mask_legacy_value(fillcovers(v), &rule)).into_response()
            } else {
                let out = fillcovers(v);
                prewarm_covers(st.clone(), &out);
                packed_raw_json(key, 30, &h, out)
            }
        }
        Err(e) => fail(1002, &e).into_response(),
    }
}
pub async fn api_latest(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Query(q): Query<HashMap<String, String>>,
    h: HeaderMap,
) -> Response {
    let page = qv(&q, "page", "0");
    let key = format!("latest:{page}");
    if let Some(r) = packed_lookup(&key, &h) {
        return r;
    }
    match jm_data(&st, &id, "/latest", vec![("page".into(), page)], true).await {
        Ok(v) => {
            let out = fillcovers(v);
            prewarm_covers(st.clone(), &out);
            packed_raw_json(key, 15, &h, out)
        }
        Err(e) => fail(1002, &e).into_response(),
    }
}
pub async fn v2_caps(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path(src): Path<String>,
) -> Json<Value> {
    if src == "copy" {
        let (copy_user, _, _) = copy_cred_login(&st, &id.site_user);
        return env(
            json!({"source":"copy","caps":{"search":true,"categories":true,"leaderboard":true,"random":true,"comic_detail":true,"chapter":true,"also_viewed":true,"favorite":true,"favorite_folder":false,"like":false,"comment":true,"comment_like":false,"comment_write":false,"novel":false,"novel_export":false,"download":true,"checkin":false,"register":false,"daily":false},"logged_in":!copy_user.is_empty(),"public_account":false}),
        );
    }
    if src == "bika" {
        bika_migrate_legacy(&st, &id.site_user);
        let (_, _, user_tok) = bika_cred_login(&st, &id.site_user);
        return env(
            json!({"source":"bika","caps":{"search":true,"categories":true,"leaderboard":true,"random":true,"comic_detail":true,"chapter":true,"also_viewed":true,"favorite":true,"favorite_folder":false,"like":true,"comment":true,"comment_like":false,"novel":false,"novel_export":false,"download":true,"checkin":true,"register":true,"daily":true},"logged_in":!user_tok.is_empty(),"public_account":!(std::env::var("BIKA_ACCOUNT").unwrap_or_default().is_empty()||std::env::var("BIKA_PASSWORD").unwrap_or_default().is_empty())}),
        );
    }
    env(
        json!({"source":"jm","caps":{"search":true,"categories":true,"leaderboard":true,"random":true,"comic_detail":true,"chapter":true,"also_viewed":true,"favorite":true,"favorite_folder":true,"like":true,"comment":true,"comment_like":true,"novel":true,"novel_export":true,"download":true,"checkin":true,"register":false,"daily":false},"logged_in":!cred_user(&st,&id.site_user).is_empty(),"register_url":"https://18comic.ink/signup","public_account":false}),
    )
}
pub async fn v2_categories(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path(src): Path<String>,
) -> Json<Value> {
    if src == "copy" {
        return env(crate::copy::copy_categories());
    }
    if src == "bika" {
        let tok = bika_token(&st, &id).await;
        match st
            .bika
            .request(reqwest::Method::GET, "/categories", vec![], None, &tok)
            .await
        {
            Ok(d) => {
                let out = arr(d.get("categories"))
                    .iter()
                    .filter_map(|c| {
                        if c.get("isWeb").and_then(|x| x.as_bool()).unwrap_or(false) {
                            return None;
                        }
                        let title = s(c.get("title"));
                        if title.is_empty() {
                            return None;
                        }
                        let th = c.get("thumb").cloned().unwrap_or(json!({}));
                        let raw = bika_img(&s(th.get("fileServer")), &s(th.get("path")), true);
                        let cover = if raw.is_empty() {
                            String::new()
                        } else {
                            format!(
                                "/api/image-proxy.jpg?url={}",
                                url::form_urlencoded::byte_serialize(raw.as_bytes())
                                    .collect::<String>()
                            )
                        };
                        Some(json!({"id":title,"title":title,"name":title,"cover":cover}))
                    })
                    .collect::<Vec<_>>();
                return env(json!(out));
            }
            Err(e) => return fail(1002, &e),
        }
    }
    match jm_data(&st, &id, "/categories", vec![], true).await {
        Ok(v) => env(v
            .get("categories")
            .cloned()
            .or(v.get("data").cloned())
            .unwrap_or(json!([]))),
        Err(e) => fail(1002, &e),
    }
}
pub async fn v2_search(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path(src): Path<String>,
    Query(q): Query<HashMap<String, String>>,
    h: HeaderMap,
) -> Response {
    let page = qv(&q, "page", "1");
    let kw = qv(&q, "q", "");
    st.stats.record_search(&src, &kw);
    let packed_key = format!("v2search:{src}:{kw}:{page}");
    if uncached_rule(&st, &id, &src) {
        if let Some(r) = packed_lookup(&packed_key, &h) {
            return r;
        }
    }
    if src == "bika" {
        let tok = bika_token(&st, &id).await;
        let body = json!({"sort":"dd","keyword":kw,"categories":[]});
        match st
            .bika
            .request(
                reqwest::Method::POST,
                "/comics/advanced-search",
                vec![("page".into(), page)],
                Some(body),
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
                let items = filter_summaries(
                    &st,
                    &id,
                    &src,
                    docs.iter().filter_map(bika_sum).collect::<Vec<_>>(),
                );
                let out = json!(items);
                if uncached_rule(&st, &id, &src) {
                    return packed_json(packed_key, 30, &h, out);
                }
                return env(out).into_response();
            }
            Err(e) => return fail(1002, &e).into_response(),
        }
    }
    if src == "copy" {
        return match st.copy.search(&kw, page.parse::<i64>().unwrap_or(1)).await {
            Ok(items) => {
                let out = json!(filter_summaries(&st, &id, &src, items));
                if uncached_rule(&st, &id, &src) {
                    packed_json(packed_key, 30, &h, out)
                } else {
                    env(out).into_response()
                }
            }
            Err(e) => fail(1002, &e).into_response(),
        };
    }
    match jm_data(
        &st,
        &id,
        "/search",
        vec![
            ("search_query".into(), kw.clone()),
            ("o".into(), "mr".into()),
            ("page".into(), page.clone()),
        ],
        true,
    )
    .await
    {
        Ok(v) => {
            let out = json!(filter_summaries(&st, &id, &src, v2list(&v, true)));
            prewarm_covers(st.clone(), &out);
            if uncached_rule(&st, &id, &src) {
                packed_json(packed_key, 30, &h, out)
            } else {
                env(out).into_response()
            }
        }
        Err(e) => fail(1002, &e).into_response(),
    }
}
pub async fn v2_leaderboard(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path(src): Path<String>,
    Query(q): Query<HashMap<String, String>>,
    h: HeaderMap,
) -> Response {
    let page = qv(&q, "page", "1");
    let cat = qv(&q, "category", "0");
    let sort = qv(&q, "sort", "mr");
    let tag = qv(&q, "tag", "");
    let period_key = qv(&q, "period", "H24");
    let packed_key = format!("v2leader:{src}:{cat}:{sort}:{tag}:{page}:{period_key}");
    if uncached_rule(&st, &id, &src) {
        if let Some(r) = packed_lookup(&packed_key, &h) {
            return r;
        }
    }
    if src == "bika" {
        let tok = bika_token(&st, &id).await;
        if !tag.is_empty() {
            let body = json!({"sort":"dd","keyword":tag,"categories":[]});
            return match st
                .bika
                .request(
                    reqwest::Method::POST,
                    "/comics/advanced-search",
                    vec![("page".into(), page)],
                    Some(body),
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
                    let out = json!(filter_summaries(
                        &st,
                        &id,
                        &src,
                        docs.iter().filter_map(bika_sum).collect::<Vec<_>>(),
                    ));
                    if uncached_rule(&st, &id, &src) {
                        packed_json(packed_key.clone(), 30, &h, out)
                    } else {
                        env(out).into_response()
                    }
                }
                Err(e) => fail(1002, &e).into_response(),
            };
        }
        let tt = match qv(&q, "period", "H24").as_str() {
            "D7" | "7d" | "week" => "D7",
            "D30" | "30d" | "month" => "D30",
            _ => "H24",
        };
        match st
            .bika
            .request(
                reqwest::Method::GET,
                "/comics/leaderboard",
                vec![("tt".into(), tt.into()), ("ct".into(), "VC".into())],
                None,
                &tok,
            )
            .await
        {
            Ok(d) => {
                let docs = d
                    .get("comics")
                    .and_then(|x| x.as_array())
                    .cloned()
                    .unwrap_or_default();
                let out = json!(filter_summaries(
                    &st,
                    &id,
                    &src,
                    docs.iter().filter_map(bika_sum).collect::<Vec<_>>(),
                ));
                if uncached_rule(&st, &id, &src) {
                    return packed_json(packed_key, 30, &h, out);
                }
                return env(out).into_response();
            }
            Err(e) => return fail(1002, &e).into_response(),
        }
    }
    if src == "copy" {
        let page_num = page.parse::<i64>().unwrap_or(1).max(1);
        let result = if !tag.is_empty() {
            st.copy.search(&tag, page_num).await
        } else if cat != "0" && !cat.is_empty() {
            let ordering = if sort == "mr" { "-datetime_updated" } else { "-popular" };
            st.copy.comics(&cat, ordering, page_num, 18).await
        } else if sort == "mr" {
            st.copy.comics("", "-datetime_updated", page_num, 18).await
        } else {
            let date = match period_key.as_str() {
                "D7" | "7d" | "week" => "week",
                "D30" | "30d" | "month" => "month",
                "total" => "total",
                _ => "day",
            };
            st.copy.ranks(date, page_num).await
        };
        return match result {
            Ok(items) => {
                let out = json!(filter_summaries(&st, &id, &src, items));
                if uncached_rule(&st, &id, &src) {
                    packed_json(packed_key, 30, &h, out)
                } else {
                    env(out).into_response()
                }
            }
            Err(e) => fail(1002, &e).into_response(),
        };
    }
    let (path, qq) = if !tag.is_empty() {
        (
            "/search",
            vec![
                ("search_query".into(), tag.clone()),
                (
                    "o".into(),
                    if sort.is_empty() {
                        "tf".into()
                    } else {
                        sort.clone()
                    },
                ),
                ("page".into(), page.clone()),
            ],
        )
    } else {
        (
            "/categories/filter",
            vec![
                ("page".into(), page.clone()),
                ("o".into(), sort.clone()),
                ("c".into(), cat.clone()),
            ],
        )
    };
    match jm_data(&st, &id, path, qq, true).await {
        Ok(v) => {
            let out = json!(filter_summaries(&st, &id, &src, v2list(&v, false)));
            prewarm_covers(st.clone(), &out);
            if uncached_rule(&st, &id, &src) {
                packed_json(packed_key, 30, &h, out)
            } else {
                env(out).into_response()
            }
        }
        Err(e) => fail(1002, &e).into_response(),
    }
}
pub async fn v2_random(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path(src): Path<String>,
) -> Json<Value> {
    if src == "bika" {
        let tok = bika_token(&st, &id).await;
        if tok.is_empty() {
            return fail(1002, "登录已过期");
        }
        let mut cats = vec![];
        if let Ok(d) = st
            .bika
            .request(reqwest::Method::GET, "/categories", vec![], None, &tok)
            .await
        {
            cats = arr(d.get("categories"))
                .iter()
                .filter(|x| !x.get("isWeb").and_then(|v| v.as_bool()).unwrap_or(false))
                .map(|x| s(x.get("title")))
                .filter(|x| !x.is_empty())
                .collect::<Vec<_>>();
        }
        let bsorts = ["dd", "da", "ld", "vd"];
        let mut specs = (0..4)
            .map(|_| (true, String::new(), "dd".to_string(), 1usize))
            .collect::<Vec<_>>();
        {
            use rand::Rng;
            let mut rng = rand::rng();
            for _ in 0..3 {
                let cat = if cats.is_empty() {
                    String::new()
                } else {
                    cats[rng.random_range(0..cats.len())].clone()
                };
                specs.push((
                    false,
                    cat,
                    bsorts[rng.random_range(0..bsorts.len())].to_string(),
                    rng.random_range(1..=6usize),
                ));
            }
        }
        let results = futures::future::join_all(specs.into_iter().map(|(rnd, cat, sort, page)| {
            let st = st.clone();
            let tok = tok.clone();
            async move {
                if rnd {
                    st.bika
                        .request(reqwest::Method::GET, "/comics/random", vec![], None, &tok)
                        .await
                        .ok()
                        .map(|d| arr(d.get("comics")))
                        .unwrap_or_default()
                } else {
                    let mut q = vec![
                        ("page".to_string(), page.to_string()),
                        ("s".to_string(), sort),
                    ];
                    if !cat.is_empty() {
                        q.push(("c".to_string(), cat));
                    }
                    st.bika
                        .request(reqwest::Method::GET, "/comics", q, None, &tok)
                        .await
                        .ok()
                        .map(|d| arr(d.pointer("/comics/docs")))
                        .unwrap_or_default()
                }
            }
        }))
        .await;
        let mut out = vec![];
        let mut seen = std::collections::HashSet::new();
        for docs in results {
            for x in docs.iter().filter_map(bika_sum) {
                let cid = s(x.get("comic_id"));
                if seen.insert(cid) {
                    out.push(x)
                }
                if out.len() >= 10 {
                    break;
                }
            }
            if out.len() >= 10 {
                break;
            }
        }
        return env(json!(filter_summaries(&st, &id, &src, out)));
    }
    if src == "copy" {
        return match st.copy.random().await {
            Ok(items) => env(json!(filter_summaries(&st, &id, &src, items))),
            Err(e) => fail(1002, &e),
        };
    }
    use rand::seq::SliceRandom;
    let sorts = ["mr", "tf", "mv", "mp"];
    let specs = {
        let mut rng = rand::rng();
        (0..5)
            .map(|_| {
                use rand::Rng;
                (
                    (rng.random_range(1..=50)).to_string(),
                    sorts[rng.random_range(0..sorts.len())],
                )
            })
            .collect::<Vec<_>>()
    };
    let results = futures::future::join_all(specs.into_iter().map(|(page, sort)| {
        let st = st.clone();
        let id = id.clone();
        async move {
            jm_data(
                &st,
                &id,
                "/categories/filter",
                vec![
                    ("page".into(), page),
                    ("o".into(), sort.into()),
                    ("c".into(), "0".into()),
                ],
                true,
            )
            .await
            .ok()
        }
    }))
    .await;
    let mut pool = vec![];
    let mut seen = std::collections::HashSet::new();
    for v in results.into_iter().flatten() {
        for x in v2list(&v, false) {
            let cid = s(x.get("comic_id"));
            if !cid.is_empty() && seen.insert(cid) {
                pool.push(x)
            }
        }
    }
    let mut rng = rand::rng();
    pool.shuffle(&mut rng);
    pool.truncate(10);
    env(json!(filter_summaries(&st, &id, &src, pool)))
}
pub(super) async fn v2_comic_data(
    st: &AppState,
    id: &Identity,
    src: &str,
    cid: &str,
) -> Json<Value> {
    if src == "copy" {
        // 详情永远保持公共缓存形态；登录用户收藏态由独立轻量接口查询，避免打穿高热共享缓存。
        return match st.copy.comic_detail(cid).await {
            Ok(detail) => env(mark_detail(&st, &id, &src, detail).await),
            Err(e) => fail(1002, &e),
        };
    }
    if src == "bika" {
        return bika_comic_detail(&st, &id, &cid).await;
    }
    match jm_data(
        &st,
        &id,
        "/album",
        vec![
            ("comicName".into(), "".into()),
            ("id".into(), cid.to_string()),
        ],
        true,
    )
    .await
    {
        Ok(v) => {
            let mut chapters = vec![];
            for (idx, ep) in arr(v.get("series")).iter().enumerate() {
                let eid = s(ep.get("id"));
                if eid.is_empty() {
                    continue;
                }
                let mut title = s(ep.get("name"));
                if title.is_empty() {
                    title = format!(
                        "第 {} 话",
                        s(ep.get("sort")).parse::<i64>().unwrap_or((idx + 1) as i64)
                    )
                }
                chapters.push(json!({"id":eid,"title":title,"order":idx}))
            }
            if chapters.is_empty() {
                chapters.push(json!({"id":cid,"title":"第 1 话","order":0}))
            }
            let author = crate::util::author(v.get("author"));
            let cover = cover_url(&cid);
            let fav = st
                .store
                .doc("jm_favorites.json")
                .get(&id.user)
                .and_then(|x| x.get(&cid))
                .is_some();
            {
                let detail = json!({"source":"jm","comic_id":cid,"title":s(v.get("name")),"author":author,"cover_url":cover,"description":s(v.get("description")),"tags":tags(v.get("tags")),"category":null,"is_favorite":fav,"chapters":chapters,"raw":v});
                env(mark_detail(&st, &id, &src, detail).await)
            }
        }
        Err(e) => fail(1002, &e),
    }
}
fn envelope_title(x: &Json<Value>) -> String {
    x.0.pointer("/data/title")
        .and_then(|v| v.as_str())
        .or_else(|| x.0.pointer("/data/name").and_then(|v| v.as_str()))
        .unwrap_or("")
        .to_string()
}

pub async fn v2_comic(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path((src, cid)): Path<(String, String)>,
    h: HeaderMap,
) -> Response {
    st.stats
        .record_work(&src, "comic", &cid, crate::stats::WorkEvent::Detail, "");
    if src == "jm" {
        let cacheable = uncached_rule(&st, &id, &src) && !local_fav(&st, &id.user, &cid);
        let key = format!("comic:{cid}");
        if cacheable {
            if let Some(r) = packed_lookup(&key, &h) {
                return r;
            }
        }
        let x = v2_comic_data(&st, &id, &src, &cid).await;
        st.stats
            .title_work(&src, "comic", &cid, &envelope_title(&x));
        if cacheable && x.0.get("st").and_then(|v| v.as_i64()) == Some(1001) {
            return packed_json(key, 900, &h, x.0.get("data").cloned().unwrap_or(json!({})));
        }
        return x.into_response();
    }
    if src == "copy" {
        // 绑定过拷贝账号的用户详情带个人收藏态，不能复用公开共享包；
        // 未绑定用户继续走高命中共享缓存。
        let cacheable = uncached_rule(&st, &id, &src);
        let key = format!("copy:comic:{cid}");
        if cacheable {
            if let Some(r) = packed_lookup(&key, &h) {
                return r;
            }
        }
        let x = v2_comic_data(&st, &id, &src, &cid).await;
        st.stats
            .title_work(&src, "comic", &cid, &envelope_title(&x));
        if cacheable && x.0.get("st").and_then(|v| v.as_i64()) == Some(1001) {
            return packed_json(key, 900, &h, x.0.get("data").cloned().unwrap_or(json!({})));
        }
        return x.into_response();
    }
    let x = v2_comic_data(&st, &id, &src, &cid).await;
    st.stats
        .title_work(&src, "comic", &cid, &envelope_title(&x));
    x.into_response()
}
struct ChapterViewEntry {
    exp: i64,
    scramble: String,
    domain: String,
}
static CHAPTER_VIEW: once_cell::sync::Lazy<dashmap::DashMap<String, ChapterViewEntry>> =
    once_cell::sync::Lazy::new(|| dashmap::DashMap::new());
static CHAPTER_VIEW_FLIGHTS: once_cell::sync::Lazy<dashmap::DashMap<String, ()>> =
    once_cell::sync::Lazy::new(|| dashmap::DashMap::new());
fn parse_chapter_view(html: &str) -> (String, String) {
    static RE_SC: once_cell::sync::Lazy<regex::Regex> = once_cell::sync::Lazy::new(|| {
        regex::Regex::new(r"(?i)scramble[_\s-]?id\s*[:=]\s*(\d+)").unwrap()
    });
    static RE_DOM1: once_cell::sync::Lazy<regex::Regex> = once_cell::sync::Lazy::new(|| {
        regex::Regex::new(r#"(?i)data-original-domain\s*=\s*"([^"]+)""#).unwrap()
    });
    static RE_DOM2: once_cell::sync::Lazy<regex::Regex> = once_cell::sync::Lazy::new(|| {
        regex::Regex::new(r#"(?i)data_original_domain\s*[:=]\s*"([^"]+)""#).unwrap()
    });
    static RE_ORIG: once_cell::sync::Lazy<regex::Regex> = once_cell::sync::Lazy::new(|| {
        regex::Regex::new(r#"(?i)data-original\s*=\s*"(https?://[^"]+)""#).unwrap()
    });
    let sc = RE_SC
        .captures(html)
        .and_then(|c| c.get(1))
        .map(|x| x.as_str().to_string())
        .unwrap_or_else(|| "220980".into());
    let mut dom = RE_DOM1
        .captures(html)
        .or_else(|| RE_DOM2.captures(html))
        .and_then(|c| c.get(1))
        .map(|x| x.as_str().to_string())
        .unwrap_or_default();
    if dom.is_empty() {
        if let Some(u) = RE_ORIG
            .captures(html)
            .and_then(|c| c.get(1))
            .map(|x| x.as_str().to_string())
        {
            if let Ok(u) = url::Url::parse(&u) {
                dom = u.host_str().unwrap_or("").to_string()
            }
        }
    }
    (sc, dom)
}
fn chapter_view_cached(photo: &str) -> Option<(String, String)> {
    let x = CHAPTER_VIEW.get(photo)?;
    if x.exp <= now() {
        drop(x);
        CHAPTER_VIEW.remove(photo);
        return None;
    }
    Some((x.scramble.clone(), x.domain.clone()))
}
fn chapter_view_prefetch(st: &AppState, user: &str, photo: &str) {
    if chapter_view_cached(photo).is_some()
        || CHAPTER_VIEW_FLIGHTS.insert(photo.to_string(), ()).is_some()
    {
        return;
    }
    let st = st.clone();
    let user = user.to_string();
    let photo = photo.to_string();
    tokio::spawn(async move {
        let ck = st.store.read_cookies(&user);
        if let Ok(b) = st.jm.chapter_view_template(&photo, &ck).await {
            let html = String::from_utf8_lossy(&b);
            let (sc, dom) = parse_chapter_view(&html);
            if (!sc.is_empty() && sc != "0") || !dom.is_empty() {
                if CHAPTER_VIEW.len() > 512 {
                    CHAPTER_VIEW.clear()
                }
                CHAPTER_VIEW.insert(
                    photo.clone(),
                    ChapterViewEntry {
                        exp: now() + 7200,
                        scramble: sc,
                        domain: dom,
                    },
                );
            }
        }
        CHAPTER_VIEW_FLIGHTS.remove(&photo);
    });
}
fn chapter_names(v: &Value) -> Vec<String> {
    arr(v.get("images"))
        .iter()
        .map(|x| {
            let z = s(Some(x));
            if z.starts_with("http") {
                z.rsplit('/').next().unwrap_or(&z).to_string()
            } else {
                z.rsplit('/').next().unwrap_or(&z).to_string()
            }
        })
        .filter(|x| !x.is_empty())
        .collect()
}
pub(super) async fn v2_chapter_data(
    st: &AppState,
    id: &Identity,
    src: &str,
    cid: &str,
) -> Json<Value> {
    let _ = id;
    if src == "copy" {
        return match st.copy.chapter_detail(cid).await {
            Ok(v) => env(v),
            Err(e) => fail(1002, &e),
        };
    }
    if src == "bika" {
        return bika_chapter_detail(&st, &id, &cid).await;
    }
    match jm_data(
        &st,
        &id,
        "/chapter",
        vec![
            ("comicName".into(), "".into()),
            ("skip".into(), "".into()),
            ("id".into(), cid.to_string()),
        ],
        true,
    )
    .await
    {
        Ok(v) => {
            let names = chapter_names(&v);
            if names.is_empty() {
                return fail(1002, "本章图片暂时取不到（上游可能临时故障），请稍后重试");
            }
            let mut aid = s(v.get("series_id"));
            if aid.is_empty() || aid == "0" {
                aid = s(v.get("id"));
                if aid.is_empty() {
                    aid = cid.to_string()
                }
            }
            let idx = i(v.get("sort"));
            let mut sc = s(v.get("scramble_id"));
            let mut dom = s(v.get("data_original_domain"));
            if sc.is_empty() || sc == "0" || dom.is_empty() {
                if let Some((csc, cdom)) = chapter_view_cached(&cid) {
                    if sc.is_empty() || sc == "0" {
                        sc = csc
                    }
                    if dom.is_empty() {
                        dom = cdom
                    }
                } else {
                    chapter_view_prefetch(&st, &id.user, &cid)
                }
            }
            if sc.is_empty() || sc == "0" {
                sc = "220980".into()
            }
            let domv = if dom.is_empty() {
                v.get("data_original_domain")
                    .cloned()
                    .unwrap_or(Value::Null)
            } else {
                json!(dom)
            };
            let raw = json!({"photo_id":cid,"album_id":aid,"scramble_id":sc.parse::<i64>().unwrap_or(220980).to_string(),"data_original_domain":domv,"images":names,"title":s(v.get("name")),"index":if idx==2&&s(v.get("series_id"))=="0"{1}else{idx}});
            let images = names
                .iter()
                .map(|n| json!({"name":n,"url":null}))
                .collect::<Vec<_>>();
            env(
                json!({"source":"jm","chapter_id":cid,"title":s(v.get("name")),"images":images,"raw":raw}),
            )
        }
        Err(e) => fail(1002, &e),
    }
}

fn chapter_work_id(src: &str, cid: &str) -> String {
    if src == "bika" {
        cid.split(':').next().unwrap_or(cid).to_string()
    } else {
        cid.to_string()
    }
}

pub async fn v2_chapter(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path((src, cid)): Path<(String, String)>,
    h: HeaderMap,
) -> Response {
    let work_id = chapter_work_id(&src, &cid);
    st.stats
        .record_work(&src, "comic", &work_id, crate::stats::WorkEvent::Read, "");
    if src == "jm" {
        let key = format!("chapter:{cid}");
        if let Some(r) = packed_lookup(&key, &h) {
            return r;
        }
        let x = v2_chapter_data(&st, &id, &src, &cid).await;
        st.stats
            .title_work(&src, "comic", &work_id, &envelope_title(&x));
        if x.0.get("st").and_then(|v| v.as_i64()) == Some(1001)
            && chapter_view_cached(&cid).is_some()
        {
            return packed_json(key, 1800, &h, x.0.get("data").cloned().unwrap_or(json!({})));
        }
        return x.into_response();
    }
    if src == "bika" {
        let key = format!("bika:chapter:{cid}");
        if let Some(r) = packed_lookup(&key, &h) {
            return r;
        }
        let x = v2_chapter_data(&st, &id, &src, &cid).await;
        st.stats
            .title_work(&src, "comic", &work_id, &envelope_title(&x));
        if x.0.get("st").and_then(|v| v.as_i64()) == Some(1001) {
            return packed_json(key, 1800, &h, x.0.get("data").cloned().unwrap_or(json!({})));
        }
        return x.into_response();
    }
    if src == "copy" {
        let key = format!("copy:chapter:{cid}");
        if let Some(r) = packed_lookup(&key, &h) {
            return r;
        }
        let x = v2_chapter_data(&st, &id, &src, &cid).await;
        st.stats
            .title_work(&src, "comic", &work_id, &envelope_title(&x));
        if x.0.get("st").and_then(|v| v.as_i64()) == Some(1001) {
            return packed_json(key, 1800, &h, x.0.get("data").cloned().unwrap_or(json!({})));
        }
        return x.into_response();
    }
    let x = v2_chapter_data(&st, &id, &src, &cid).await;
    st.stats
        .title_work(&src, "comic", &work_id, &envelope_title(&x));
    x.into_response()
}

static DAILY_CACHE: once_cell::sync::Lazy<dashmap::DashMap<String, Value>> =
    once_cell::sync::Lazy::new(|| dashmap::DashMap::new());
pub async fn v2_daily(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path(src): Path<String>,
) -> Json<Value> {
    if src != "bika" {
        return fail(1002, "该内容源暂不支持每日精选");
    }
    let day = chrono::Utc::now().format("%Y-%m-%d").to_string();
    let key = format!("{src}:{day}");
    if let Some(v) = DAILY_CACHE.get(&key) {
        return env(json!(filter_summaries(&st, &id, &src, arr(Some(&*v)))));
    }
    let disk = st.store.doc("bika_daily.json");
    if s(disk.get("date")) == day {
        let items = arr(disk.get("items"));
        if !items.is_empty() {
            let v = json!(items);
            DAILY_CACHE.insert(key.clone(), v.clone());
            return env(json!(filter_summaries(&st, &id, &src, arr(Some(&v)))));
        }
    }
    let tok = bika_token(&st, &id).await;
    if tok.is_empty() {
        return fail(1002, "登录已过期");
    }
    let mut cats = vec![];
    if let Ok(d) = st
        .bika
        .request(reqwest::Method::GET, "/categories", vec![], None, &tok)
        .await
    {
        cats = arr(d.get("categories"))
            .iter()
            .filter(|x| !x.get("isWeb").and_then(|v| v.as_bool()).unwrap_or(false))
            .map(|x| s(x.get("title")))
            .filter(|x| !x.is_empty())
            .collect::<Vec<_>>();
    }
    let seed = day
        .bytes()
        .fold(0u64, |a, x| a.wrapping_mul(131) + x as u64);
    let sorts = ["dd", "da", "ld", "vd"];
    let mut specs = (0..4)
        .map(|_| (true, String::new(), "dd".to_string(), 1u64))
        .collect::<Vec<_>>();
    for n in 0..2u64 {
        let cat = if cats.is_empty() {
            String::new()
        } else {
            cats[((seed + n * 17) as usize) % cats.len()].clone()
        };
        specs.push((
            false,
            cat,
            sorts[((seed + n * 31) as usize) % sorts.len()].to_string(),
            1 + ((seed + n * 13) % 6),
        ));
    }
    let results = futures::future::join_all(specs.into_iter().map(|(rnd, cat, sort, page)| {
        let st = st.clone();
        let tok = tok.clone();
        async move {
            if rnd {
                st.bika
                    .request(reqwest::Method::GET, "/comics/random", vec![], None, &tok)
                    .await
                    .ok()
                    .map(|d| arr(d.get("comics")))
                    .unwrap_or_default()
            } else {
                let mut q = vec![
                    ("page".to_string(), page.to_string()),
                    ("s".to_string(), sort),
                ];
                if !cat.is_empty() {
                    q.push(("c".to_string(), cat));
                }
                st.bika
                    .request(reqwest::Method::GET, "/comics", q, None, &tok)
                    .await
                    .ok()
                    .map(|d| arr(d.pointer("/comics/docs")))
                    .unwrap_or_default()
            }
        }
    }))
    .await;
    let mut pool = vec![];
    for xs in results {
        pool.extend(xs)
    }
    let mut out = vec![];
    let mut seen = std::collections::HashSet::new();
    for x in pool.iter().filter_map(bika_sum) {
        let id = s(x.get("comic_id"));
        if seen.insert(id) {
            out.push(x)
        }
        if out.len() >= 40 {
            break;
        }
    }
    let v = json!(out);
    DAILY_CACHE.insert(key, v.clone());
    st.store.update("bika_daily.json", json!({}), false, |d| {
        *d = json!({"date":day,"items":v})
    });
    env(json!(filter_summaries(&st, &id, &src, arr(Some(&v)))))
}
pub async fn v2_also_viewed(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path((src, cid)): Path<(String, String)>,
) -> Json<Value> {
    if src == "copy" {
        return match st.copy.ranks("day", 1).await {
            Ok(items) => {
                let filtered = items
                    .into_iter()
                    .filter(|x| s(x.get("comic_id")) != cid)
                    .take(24)
                    .collect::<Vec<_>>();
                env(json!(filter_summaries(&st, &id, &src, filtered)))
            }
            Err(e) => fail(1002, &e),
        };
    }
    if src == "bika" {
        let tok = bika_token(&st, &id).await;
        match st
            .bika
            .request(
                reqwest::Method::GET,
                &format!("/comics/{cid}/recommendation"),
                vec![],
                None,
                &tok,
            )
            .await
        {
            Ok(d) => {
                let docs = arr(d.get("comics"));
                return env(json!(filter_summaries(
                    &st,
                    &id,
                    &src,
                    docs.iter().filter_map(bika_sum).collect::<Vec<_>>(),
                )));
            }
            Err(e) => return fail(1002, &e),
        }
    }
    match jm_data(
        &st,
        &id,
        "/promote",
        vec![("page".into(), "0".into())],
        true,
    )
    .await
    {
        Ok(v) => {
            let mut out = vec![];
            let mut seen = std::collections::HashSet::from([cid]);
            if let Some(sections) = v.as_array() {
                for sec in sections {
                    for x in arr(sec.get("content")) {
                        if let Some(z) = v2sum(&x, false) {
                            let id = s(z.get("comic_id"));
                            if seen.insert(id) {
                                out.push(z)
                            }
                            if out.len() >= 24 {
                                break;
                            }
                        }
                    }
                    if out.len() >= 24 {
                        break;
                    }
                }
            }
            env(json!(out))
        }
        Err(e) => fail(1002, &e),
    }
}

pub async fn announcement(State(st): State<AppState>) -> Json<Value> {
    let txt = announcement_text(&st);
    let hash = if txt.is_empty() {
        String::new()
    } else {
        use sha2::Digest;
        hex::encode(sha2::Sha256::digest(txt.as_bytes()))
    };
    Json(
        json!({"st":1001,"msg":"ok","announcement":txt,"hash":hash,"data":{"announcement":txt,"hash":hash}}),
    )
}
