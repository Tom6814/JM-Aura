use super::*;

fn env_flag(key: &str) -> bool {
    matches!(
        std::env::var(key)
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str(),
        "1" | "true" | "on" | "yes"
    )
}
pub(super) fn mcp_require_auth() -> bool {
    env_flag("JM_AURA_MCP_REQUIRE_AUTH")
}
pub(super) fn mcp_sponsor_only() -> bool {
    env_flag("JM_AURA_MCP_SPONSOR_ONLY")
}
fn mcp_write_enabled() -> bool {
    env_flag("JM_AURA_MCP_WRITE")
}
fn mcp_tools() -> Value {
    let all = json!([
     {"name":"search_comics","label":"搜索漫画","auth_required":false,"write":false},{"name":"get_comic","label":"漫画详情","auth_required":false,"write":false},{"name":"get_chapter_pages","label":"章节页表","auth_required":false,"write":false},{"name":"get_chapter_page_image","label":"取章节图","auth_required":false,"write":false},{"name":"get_comments","label":"评论区","auth_required":false,"write":false},{"name":"get_leaderboard","label":"排行榜","auth_required":false,"write":false},{"name":"get_random","label":"随机漫画","auth_required":false,"write":false},{"name":"get_my_favorites","label":"我的收藏","auth_required":true,"write":false},{"name":"get_my_history","label":"阅读历史","auth_required":true,"write":false},{"name":"search_novels","label":"搜索小说","auth_required":false,"write":false},{"name":"get_novel","label":"小说详情","auth_required":false,"write":false},{"name":"get_novel_chapter","label":"读小说章","auth_required":false,"write":false},{"name":"get_my_novel_favorites","label":"小说收藏","auth_required":true,"write":false},{"name":"get_novel_comments","label":"小说评论","auth_required":false,"write":false},{"name":"get_novel_list","label":"小说列表","auth_required":false,"write":false},{"name":"get_random_novels","label":"随机小说","auth_required":false,"write":false},{"name":"post_novel_comment","label":"发小说评论","auth_required":true,"write":true},{"name":"post_comment","label":"发评论","auth_required":true,"write":true}
    ]);
    json!(all
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(
            |x| !x.get("write").and_then(|v| v.as_bool()).unwrap_or(false) || mcp_write_enabled()
        )
        .collect::<Vec<_>>())
}
fn mcp_schema(props: Value, required: Vec<&str>) -> Value {
    json!({"type":"object","properties":props,"required":required})
}
fn mcp_list_schema() -> Value {
    let arr=mcp_tools().as_array().cloned().unwrap_or_default().into_iter().map(|t|{let n=s(t.get("name"));let schema=match n.as_str(){"search_comics"=>mcp_schema(json!({"query":{"type":"string"},"page":{"type":"integer"},"source":{"type":"string"}}),vec!["query"]),"get_comic"=>mcp_schema(json!({"comic_id":{"type":"string"},"source":{"type":"string"}}),vec!["comic_id"]),"get_chapter_pages"=>mcp_schema(json!({"chapter_id":{"type":"string"},"source":{"type":"string"}}),vec!["chapter_id"]),"get_chapter_page_image"=>mcp_schema(json!({"chapter_id":{"type":"string"},"page":{"type":"integer"},"source":{"type":"string"}}),vec!["chapter_id","page"]),"get_comments"=>mcp_schema(json!({"comic_id":{"type":"string"},"page":{"type":"integer"},"source":{"type":"string"}}),vec!["comic_id"]),"get_leaderboard"=>mcp_schema(json!({"category":{"type":"string"},"sort":{"type":"string"},"page":{"type":"integer"},"source":{"type":"string"}}),vec![]),"get_random"=>mcp_schema(json!({"source":{"type":"string"}}),vec![]),"get_my_favorites"=>mcp_schema(json!({"page":{"type":"integer"},"source":{"type":"string"}}),vec![]),"get_my_history"=>mcp_schema(json!({"limit":{"type":"integer"}}),vec![]),"search_novels"=>mcp_schema(json!({"query":{"type":"string"},"page":{"type":"integer"}}),vec!["query"]),"get_novel"=>mcp_schema(json!({"novel_id":{"type":"string"}}),vec!["novel_id"]),"get_novel_chapter"=>mcp_schema(json!({"chapter_id":{"type":"string"},"lang":{"type":"string"}}),vec!["chapter_id"]),"get_my_novel_favorites"=>mcp_schema(json!({"page":{"type":"integer"}}),vec![]),"get_novel_comments"=>mcp_schema(json!({"novel_id":{"type":"string"},"page":{"type":"integer"}}),vec!["novel_id"]),"get_novel_list"=>mcp_schema(json!({"page":{"type":"integer"}}),vec![]),"get_random_novels"=>mcp_schema(json!({}),vec![]),_=>mcp_schema(json!({"content":{"type":"string"},"comic_id":{"type":"string"},"novel_id":{"type":"string"}}),vec!["content"])};json!({"name":n,"description":s(t.get("label")),"inputSchema":schema})}).collect::<Vec<_>>();
    json!(arr)
}

pub(crate) fn mcp_client_tool_projection() -> Value {
    let meta = mcp_tools();
    let schemas = mcp_list_schema();
    let mut by_name = serde_json::Map::new();
    for t in meta.as_array().cloned().unwrap_or_default() {
        by_name.insert(s(t.get("name")), t);
    }
    let tools = schemas
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .map(|mut x| {
            let name = s(x.get("name"));
            let m = by_name.get(&name).cloned().unwrap_or(json!({}));
            let write = m.get("write").and_then(|v| v.as_bool()).unwrap_or(false);
            if let Some(o) = x.as_object_mut() {
                o.insert("kind".into(), json!(if write { "write" } else { "read" }));
                o.insert("requiresConfirmation".into(), json!(write));
                o.insert("authRequired".into(), json!(m.get("auth_required").and_then(|v| v.as_bool()).unwrap_or(false)));
                o.insert("execution".into(), json!("mcp"));
            }
            x
        })
        .collect::<Vec<_>>();
    json!(tools)
}

fn mcp_text(v: Value) -> Value {
    json!({"content":[{"type":"text","text":serde_json::to_string(&v).unwrap_or_else(|_|"{}".into())}]})
}
fn mcp_err(msg: &str) -> Value {
    json!({"isError":true,"content":[{"type":"text","text":msg}]})
}
fn rpc_result(id: Value, result: Value) -> Value {
    json!({"jsonrpc":"2.0","id":id,"result":result})
}
fn rpc_error(id: Value, code: i64, msg: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":msg}})
}
fn sniff_image(b: &[u8], fallback: &str) -> String {
    if b.starts_with(&[0xff, 0xd8, 0xff]) {
        "image/jpeg".into()
    } else if b.starts_with(b"\x89PNG") {
        "image/png".into()
    } else if b.starts_with(b"GIF8") {
        "image/gif".into()
    } else if b.len() > 12 && b.starts_with(b"RIFF") && &b[8..12] == b"WEBP" {
        "image/webp".into()
    } else if fallback.is_empty() {
        "image/jpeg".into()
    } else {
        fallback.into()
    }
}
async fn mcp_page_image(
    st: &AppState,
    id: &Identity,
    src: &str,
    chapter: &str,
    page: usize,
    width: u32,
) -> Result<(Bytes, String), String> {
    if page == 0 {
        return Err("page 必须从 1 开始".into());
    }
    let x = v2_chapter_data(st, id, src, chapter).await.0;
    if x.get("st").and_then(|v| v.as_i64()) != Some(1001) {
        return Err(s(x.get("msg")));
    }
    let d = x.get("data").cloned().unwrap_or(json!({}));
    let (mut data, mut ct) = if src == "bika" {
        let imgs = arr(d.get("images"));
        if page > imgs.len() {
            return Err(format!("页码超出范围：本章共 {} 页", imgs.len()));
        }
        let mut target = s(imgs[page - 1].get("url"));
        if target.is_empty() {
            return Err("章节缺少图片地址".into());
        }
        if target.starts_with("/api/image-proxy") {
            if let Ok(u) = url::Url::parse(&format!("http://local{target}")) {
                if let Some((_, raw)) = u.query_pairs().find(|(k, _)| k == "url") {
                    target = raw.to_string()
                }
            }
        }
        let raw = fetch_jm_image(st, &target).await?;
        (raw.0.clone(), raw.1.clone())
    } else {
        let rawmeta = d.get("raw").cloned().unwrap_or(json!({}));
        let names = arr(rawmeta.get("images"))
            .iter()
            .map(|x| s(Some(x)))
            .collect::<Vec<_>>();
        if page > names.len() {
            return Err(format!("页码超出范围：本章共 {} 页", names.len()));
        }
        let name = names[page - 1].clone();
        let photo = if s(rawmeta.get("photo_id")).is_empty() {
            chapter.to_string()
        } else {
            s(rawmeta.get("photo_id"))
        };
        if name.is_empty() || photo.is_empty() {
            return Err("章节缺少图片标识".into());
        }
        let dom = s(rawmeta.get("data_original_domain"));
        let host = if dom.starts_with("cdn") {
            dom.as_str()
        } else {
            IMAGE_DOMAINS[0]
        };
        let url = format!("https://{host}/media/photos/{photo}/{name}");
        let raw = fetch_jm_image(st, &url).await?;
        let eps = photo.parse::<i64>().unwrap_or(0);
        let sid = s(rawmeta.get("scramble_id"))
            .parse::<i64>()
            .unwrap_or(220980);
        let pic = name.split('.').next().unwrap_or(&name);
        let num = crate::img::segnum(eps, sid, pic);
        if sid > 0 && num > 1 && !name.to_lowercase().ends_with(".gif") {
            let key = format!("dsc:{sid}:{photo}:{name}");
            let input = raw.0.clone();
            if let Ok(v) = st
                .img
                .transform(key, &input, move |b| {
                    crate::img::descramble(b, num, false, 90)
                })
                .await
            {
                (v.0.clone(), v.1.clone())
            } else {
                (raw.0.clone(), raw.1.clone())
            }
        } else {
            (raw.0.clone(), raw.1.clone())
        }
    };
    if crate::img::dimensions(&data)
        .map(|(sw, _)| sw > width + 16)
        .unwrap_or(false)
    {
        let key = format!("mcp:{src}:{chapter}:{page}:{width}");
        let input = data.clone();
        if let Ok(v) = st
            .img
            .transform(key, &input, move |b| crate::img::thumb(b, width))
            .await
        {
            data = v.0.clone();
            ct = v.1.clone()
        }
    }
    ct = sniff_image(&data, &ct);
    Ok((data, ct))
}
fn mcp_audit(st: &AppState, line: &str) {
    static MU: once_cell::sync::Lazy<std::sync::Mutex<()>> =
        once_cell::sync::Lazy::new(|| std::sync::Mutex::new(()));
    let _g = MU.lock().unwrap_or_else(|e| e.into_inner());
    let path = st.store.path("mcp_audit.log");
    if std::fs::metadata(&path)
        .map(|x| x.len() > 4 * 1024 * 1024)
        .unwrap_or(false)
    {
        let old1 = format!("{}.1", path.display());
        let old2 = format!("{}.2", path.display());
        if std::path::Path::new(&old1).exists() {
            let _ = std::fs::rename(&old1, &old2);
        }
        let _ = std::fs::rename(&path, &old1);
    }
    let mut opt = std::fs::OpenOptions::new();
    opt.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opt.mode(0o600);
    }
    if let Ok(mut f) = opt.open(&path) {
        use std::io::Write;
        let ts = chrono::Local::now().to_rfc3339();
        let _ = writeln!(f, "{ts} {line}");
    }
}
fn mcp_comment_rate_allow(user: &str) -> bool {
    static MCP_COMMENT_RATE: once_cell::sync::Lazy<dashmap::DashMap<String, Vec<i64>>> =
        once_cell::sync::Lazy::new(dashmap::DashMap::new);
    if MCP_COMMENT_RATE.len() >= 4096 {
        MCP_COMMENT_RATE.clear();
    }
    let cutoff = now() - 600;
    let mut hits = MCP_COMMENT_RATE.entry(format!("user:{user}")).or_default();
    hits.retain(|x| *x > cutoff);
    if hits.len() >= 3 {
        return false;
    }
    hits.push(now());
    true
}
async fn mcp_exec(
    st: &AppState,
    id: &Identity,
    name: &str,
    args: &Value,
    ip: &str,
) -> Result<Value, String> {
    let src = s(args.get("source"));
    let src: String = if src == "bika" {
        "bika".into()
    } else {
        "jm".into()
    };
    match name {
        "search_comics" => {
            let mut q = vec![
                ("main_tag".into(), "0".into()),
                ("search_query".into(), s(args.get("query"))),
                ("o".into(), "mr".into()),
            ];
            if i(args.get("page")) > 1 {
                q.push(("page".into(), i(args.get("page")).to_string()))
            };
            if src == "bika" {
                let body = json!({"sort":"dd","keyword":s(args.get("query")),"categories":[]});
                let d = st
                    .bika
                    .request(
                        reqwest::Method::POST,
                        "/comics/advanced-search",
                        vec![("page".into(), i(args.get("page")).max(1).to_string())],
                        Some(body),
                        &bika_token(st, id).await,
                    )
                    .await?;
                Ok(
                    json!({"items":arr(d.pointer("/comics/docs")).iter().filter_map(bika_sum).collect::<Vec<_>>()}),
                )
            } else {
                let ck = st.store.read_cookies(&id.user);
                let b = st.jm.get("/search", q, ck, true).await?;
                let v = parsev(&b)?;
                Ok(json!({"items":v2list(&v,true)}))
            }
        }
        "get_comic" => {
            let x = v2_comic_data(&st, &id, &src, &s(args.get("comic_id")))
                .await
                .0;
            Ok(x.get("data").cloned().unwrap_or(json!({})))
        }
        "get_chapter_pages" => {
            let x = v2_chapter_data(&st, &id, &src, &s(args.get("chapter_id")))
                .await
                .0;
            Ok(x.get("data").cloned().unwrap_or(json!({})))
        }
        "get_comments" => {
            let x = v2_comments(
                State(st.clone()),
                Extension(id.clone()),
                Path((src.clone(), s(args.get("comic_id")))),
                Query(HashMap::from([(
                    String::from("page"),
                    i(args.get("page")).max(1).to_string(),
                )])),
            )
            .await
            .0;
            Ok(x.get("data").cloned().unwrap_or(json!({})))
        }
        "get_leaderboard" => {
            let cat = s(args.get("category"));
            let cat = if cat.is_empty() { "0".into() } else { cat };
            let sort = s(args.get("sort"));
            let sort = if sort.is_empty() { "mr".into() } else { sort };
            let page = i(args.get("page")).max(1).to_string();
            if src == "bika" {
                let d = st
                    .bika
                    .request(
                        reqwest::Method::GET,
                        "/comics/leaderboard",
                        vec![("tt".into(), "H24".into()), ("ct".into(), "VC".into())],
                        None,
                        &bika_token(st, id).await,
                    )
                    .await?;
                Ok(arr(d.get("comics"))
                    .iter()
                    .filter_map(bika_sum)
                    .collect::<Vec<_>>()
                    .into())
            } else {
                let v = jm_data(
                    st,
                    id,
                    "/categories/filter",
                    vec![("page".into(), page), ("o".into(), sort), ("c".into(), cat)],
                    true,
                )
                .await?;
                Ok(json!(filter_summaries(st, id, &src, v2list(&v, false))))
            }
        }
        "get_random" => {
            let x = v2_random(State(st.clone()), Extension(id.clone()), Path(src))
                .await
                .0;
            Ok(x.get("data").cloned().unwrap_or(json!([])))
        }
        "get_my_favorites" => {
            if id.site_user.is_empty() {
                return Err("需要登录".into());
            }
            let x = v2_favorites(
                State(st.clone()),
                Extension(id.clone()),
                Path(src),
                Query(HashMap::from([(
                    String::from("page"),
                    i(args.get("page")).max(1).to_string(),
                )])),
            )
            .await
            .0;
            Ok(x.get("data").cloned().unwrap_or(json!({})))
        }
        "get_my_history" => {
            if id.site_user.is_empty() {
                return Err("需要登录".into());
            }
            let x = aura_history_get(
                State(st.clone()),
                Extension(id.clone()),
                Query(HashMap::from([(
                    String::from("limit"),
                    i(args.get("limit")).max(20).to_string(),
                )])),
            )
            .await
            .0;
            Ok(x.get("data").cloned().unwrap_or(json!([])))
        }
        "search_novels" => {
            let v = jm_data(
                st,
                id,
                "/search_novels",
                vec![
                    ("search_query".into(), s(args.get("query"))),
                    ("page".into(), i(args.get("page")).max(1).to_string()),
                    ("o".into(), "mr".into()),
                ],
                true,
            )
            .await?;
            Ok(
                json!({"list":novel_list_out(&v),"total":i(v.get("total")),"redirect_aid":s(v.get("redirect_aid"))}),
            )
        }
        "get_novel" => {
            let x = v2_novel(
                State(st.clone()),
                Extension(id.clone()),
                Path(("jm".into(), s(args.get("novel_id")))),
            )
            .await
            .0;
            Ok(x.get("data").cloned().unwrap_or(json!({})))
        }
        "get_novel_chapter" => {
            let x = v2_novel_chapter(
                State(st.clone()),
                Extension(id.clone()),
                Path(("jm".into(), s(args.get("chapter_id")))),
                Query(HashMap::from([(String::from("lang"), s(args.get("lang")))])),
            )
            .await
            .0;
            Ok(x.get("data").cloned().unwrap_or(json!({})))
        }
        "get_my_novel_favorites" => {
            if id.site_user.is_empty() {
                return Err("需要登录".into());
            }
            let x = v2_novel_favorites(
                State(st.clone()),
                Extension(id.clone()),
                Path("jm".into()),
                Query(HashMap::from([(
                    String::from("page"),
                    i(args.get("page")).max(1).to_string(),
                )])),
            )
            .await
            .0;
            Ok(x.get("data").cloned().unwrap_or(json!({})))
        }
        "get_novel_comments" => {
            let x = v2_novel_comments(
                State(st.clone()),
                Extension(id.clone()),
                Path(("jm".into(), s(args.get("novel_id")))),
                Query(HashMap::from([(
                    String::from("page"),
                    i(args.get("page")).max(1).to_string(),
                )])),
            )
            .await
            .0;
            Ok(x.get("data").cloned().unwrap_or(json!({})))
        }
        "get_novel_list" => {
            let v = jm_data(
                st,
                id,
                "/novels",
                vec![
                    ("page".into(), i(args.get("page")).max(1).to_string()),
                    ("o".into(), "mr".into()),
                ],
                true,
            )
            .await?;
            Ok(json!({"list":novel_list_out(&v),"total":i(v.get("total"))}))
        }
        "get_random_novels" => {
            let v = jm_data(
                st,
                id,
                "/novels",
                vec![
                    ("page".into(), ((now() % 20) + 1).to_string()),
                    ("o".into(), "mr".into()),
                ],
                true,
            )
            .await?;
            Ok(json!({"list":novel_list_out(&v),"total":i(v.get("total"))}))
        }
        "get_chapter_page_image" => {
            static MCP_IMAGE_RATE: once_cell::sync::Lazy<dashmap::DashMap<String, Vec<i64>>> =
                once_cell::sync::Lazy::new(dashmap::DashMap::new);
            if MCP_IMAGE_RATE.len() >= 4096 {
                MCP_IMAGE_RATE.clear();
            }
            let cutoff = now() - 60;
            let mut hits = MCP_IMAGE_RATE.entry(format!("img:{ip}")).or_default();
            hits.retain(|x| *x > cutoff);
            if hits.len() >= 30 {
                return Err("Rate limit exceeded".into());
            }
            hits.push(now());
            drop(hits);
            let page = i(args.get("page")).max(0) as usize;
            let w0 = i(args.get("width"));
            let width = (if w0 <= 0 { 720 } else { w0 }).clamp(320, 1200) as u32;
            let (data, mime) =
                mcp_page_image(st, id, &src, &s(args.get("chapter_id")), page, width).await?;
            Ok(
                json!({"_mcp_image":general_purpose::STANDARD.encode(&data),"mime":mime,"meta":{"source":src,"chapter_id":s(args.get("chapter_id")),"page":page,"width":width,"bytes":data.len()}}),
            )
        }
        "post_comment" => {
            if !mcp_write_enabled() {
                return Err("写操作未启用".into());
            }
            if id.site_user.is_empty() {
                return Err("需要登录".into());
            }
            let target = s(args.get("comic_id"));
            let content = s(args.get("content")).trim().to_string();
            let chars = content.chars().count();
            if target.is_empty() || content.is_empty() {
                return Err("comic_id 与 content 都不能为空".into());
            }
            if chars > 500 {
                return Err(format!("评论过长（{chars} 字），上限 500 字"));
            }
            if !mcp_comment_rate_allow(&id.site_user) {
                return Err("Rate limit exceeded".into());
            }
            let reply = s(args.get("reply_to"));
            let x = v2_send_comment(
                State(st.clone()),
                Extension(id.clone()),
                Path((src.clone(), target.clone())),
                Json(json!({"content":content,"reply_to":reply})),
            )
            .await
            .0;
            let ok = x.get("st").and_then(|v| v.as_i64()) == Some(1001);
            let err = if ok { "none".into() } else { s(x.get("msg")) };
            mcp_audit(
                st,
                &format!(
                    "post_comment user={} source={} comic={} reply={} chars={} err={}",
                    id.site_user,
                    src,
                    target,
                    s(args.get("reply_to")),
                    chars,
                    err
                ),
            );
            if ok {
                Ok(x.get("data").cloned().unwrap_or(json!({})))
            } else {
                Err(format!("发送失败: {err}"))
            }
        }
        "post_novel_comment" => {
            if !mcp_write_enabled() {
                return Err("写操作未启用".into());
            }
            if id.site_user.is_empty() {
                return Err("需要登录".into());
            }
            let target = s(args.get("novel_id"));
            let content = s(args.get("content")).trim().to_string();
            let chars = content.chars().count();
            if target.is_empty() || content.is_empty() {
                return Err("novel_id 与 content 都不能为空".into());
            }
            if chars > 500 {
                return Err(format!("评论过长（{chars} 字），上限 500 字"));
            }
            if !mcp_comment_rate_allow(&id.site_user) {
                return Err("Rate limit exceeded".into());
            }
            let reply = s(args.get("comment_id"));
            let x = v2_novel_send_comment(
                State(st.clone()),
                Extension(id.clone()),
                Path(("jm".into(), target.clone())),
                Json(json!({"content":content,"comment_id":reply})),
            )
            .await
            .0;
            let ok = x.get("st").and_then(|v| v.as_i64()) == Some(1001);
            let err = if ok { "none".into() } else { s(x.get("msg")) };
            mcp_audit(
                st,
                &format!(
                    "post_novel_comment user={} source={} novel={} reply={} chars={} err={}",
                    id.site_user,
                    src,
                    target,
                    s(args.get("comment_id")),
                    chars,
                    err
                ),
            );
            if ok {
                Ok(x.get("data").cloned().unwrap_or(json!({})))
            } else {
                Err(format!("发送失败: {err}"))
            }
        }
        _ => Err(format!("unknown tool: {name}")),
    }
}
pub async fn mcp_rpc(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    axum::extract::ConnectInfo(addr): axum::extract::ConnectInfo<std::net::SocketAddr>,
    headers: HeaderMap,
    Json(req): Json<Value>,
) -> Response {
    if matches!(
        std::env::var("JM_AURA_MCP_ENABLE")
            .unwrap_or_default()
            .to_ascii_lowercase()
            .as_str(),
        "0" | "false" | "off" | "no"
    ) {
        return (StatusCode::NOT_FOUND, Json(errst(1002, "MCP disabled"))).into_response();
    }
    let ip = headers
        .get("x-forwarded-for")
        .and_then(|x| x.to_str().ok())
        .and_then(|x| x.split(',').next())
        .map(str::trim)
        .filter(|x| !x.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| addr.ip().to_string());
    static MCP_RATE: once_cell::sync::Lazy<dashmap::DashMap<String, Vec<i64>>> =
        once_cell::sync::Lazy::new(dashmap::DashMap::new);
    if MCP_RATE.len() >= 4096 {
        MCP_RATE.clear();
    }
    let cutoff = now() - 60;
    let mut hits = MCP_RATE.entry(ip.clone()).or_default();
    hits.retain(|x| *x > cutoff);
    if hits.len() >= 120 {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            [(header::RETRY_AFTER, "60")],
            Json(errst(1006, "Rate limit exceeded")),
        )
            .into_response();
    }
    hits.push(now());
    drop(hits);
    let rid = req.get("id").cloned().unwrap_or(Value::Null);
    let method = s(req.get("method"));
    if mcp_require_auth() && id.site_user.is_empty() {
        st.stats.record_mcp(&method, "", &id.site_user, false);
        let host = headers
            .get(header::HOST)
            .and_then(|x| x.to_str().ok())
            .unwrap_or("localhost");
        let proto = headers
            .get("x-forwarded-proto")
            .and_then(|x| x.to_str().ok())
            .unwrap_or("http");
        let mut resp = (
            StatusCode::UNAUTHORIZED,
            Json(json!({"jsonrpc":"2.0","id":rid,"error":{"code":-32600,"message":"需要登录本站账号","data":{"http_status":401}}})),
        )
            .into_response();
        if let Ok(v) = HeaderValue::from_str(&format!(
            r#"Bearer resource_metadata="{proto}://{host}/.well-known/oauth-protected-resource""#
        )) {
            resp.headers_mut().insert(header::WWW_AUTHENTICATE, v);
        }
        resp.headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        return resp;
    }
    if mcp_sponsor_only() && !afdian_bound(&st, &id.site_user) {
        st.stats.record_mcp(&method, "", &id.site_user, false);
        let msg =
            "MCP 是爱发电赞助者专享：请先用本站账号登录，再到「设置」里绑定爱发电赞助订单号。";
        let mut resp = (
            StatusCode::FORBIDDEN,
            Json(json!({"jsonrpc":"2.0","id":rid,"error":{"code":-32600,"message":msg,"data":{"http_status":403,"reason":"not_sponsor"}}})),
        )
            .into_response();
        if let Ok(v) = HeaderValue::from_str(&format!(
            r#"Bearer error="insufficient_scope", error_description="{}""#,
            msg.replace('"', "'")
        )) {
            resp.headers_mut().insert(header::WWW_AUTHENTICATE, v);
        }
        resp.headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        return resp;
    }
    match method.as_str() {
        "initialize" => {
            st.stats.record_mcp(&method, "", &id.site_user, true);
            Json(rpc_result(
            rid,
            json!({"protocolVersion":"2025-06-18","capabilities":{"tools":{"listChanged":false}},"serverInfo":{"name":"jm-aura","version":"3.0.0"}}),
            ))
            .into_response()
        }
        "ping" => {
            st.stats.record_mcp(&method, "", &id.site_user, true);
            Json(rpc_result(rid, json!({}))).into_response()
        }
        "tools/list" => {
            st.stats.record_mcp(&method, "", &id.site_user, true);
            Json(rpc_result(rid, json!({"tools":mcp_list_schema()}))).into_response()
        }
        "tools/call" => {
            let params = req.get("params").cloned().unwrap_or(json!({}));
            let name = s(params.get("name"));
            let args = params.get("arguments").cloned().unwrap_or(json!({}));
            match mcp_exec(&st, &id, &name, &args, &ip).await {
                Ok(v) => {
                    st.stats.record_mcp(&method, &name, &id.site_user, true);
                    if let Some(b64) = v.get("_mcp_image").and_then(|x| x.as_str()) {
                        let text = serde_json::to_string(v.get("meta").unwrap_or(&json!({})))
                            .unwrap_or_else(|_| "{}".into());
                        Json(rpc_result(
                            rid,
                            json!({"content":[{"type":"image","data":b64,"mimeType":s(v.get("mime"))},{"type":"text","text":text}]}),
                        ))
                        .into_response()
                    } else {
                        Json(rpc_result(rid, mcp_text(v))).into_response()
                    }
                }
                Err(e) => {
                    st.stats.record_mcp(&method, &name, &id.site_user, false);
                    Json(rpc_result(rid, mcp_err(&e))).into_response()
                }
            }
        }
        _ => {
            st.stats.record_mcp(&method, "", &id.site_user, false);
            Json(rpc_error(rid, -32601, "method not found")).into_response()
        }
    }
}
pub async fn mcp_method_not_allowed() -> Response {
    let mut r = StatusCode::METHOD_NOT_ALLOWED.into_response();
    r.headers_mut()
        .insert(header::ALLOW, HeaderValue::from_static("POST"));
    r
}

pub(super) fn public_base(headers: &HeaderMap) -> String {
    if let Ok(base) = std::env::var("JM_AURA_PUBLIC_BASE") {
        let base = base.trim().trim_end_matches('/');
        if !base.is_empty() {
            return base.to_string();
        }
    }
    let host = headers
        .get(header::HOST)
        .and_then(|x| x.to_str().ok())
        .unwrap_or("localhost");
    let proto = headers
        .get("x-forwarded-proto")
        .and_then(|x| x.to_str().ok())
        .unwrap_or("http");
    format!("{proto}://{host}")
}
pub async fn mcp_info(State(_): State<AppState>, req: Request<Body>) -> Json<Value> {
    let base = public_base(req.headers());
    env(
        json!({"enabled":!matches!(std::env::var("JM_AURA_MCP_ENABLE").unwrap_or_default().trim().to_ascii_lowercase().as_str(),"0"|"false"|"off"|"no"),"write_enabled":std::env::var("JM_AURA_MCP_WRITE").map(|x|matches!(x.as_str(),"1"|"true"|"on"|"yes")).unwrap_or(false),"endpoint":format!("{base}/api/mcp"),"protocol":"2025-06-18","server":{"name":"jm-aura","version":"3.0.0"},"tools":mcp_tools(),"limits":[{"label":"全部请求","value":"120 次/分钟/IP"},{"label":"取图","value":"30 次/分钟/IP"},{"label":"发评论","value":"3 条/10 分钟/账号"}],"sponsor_only":mcp_sponsor_only(),"sponsor_hint":"MCP 仅对爱发电赞助者开放：用本站账号连接，并在「设置」里绑定爱发电赞助订单号。","oauth":{"enabled":true,"require_auth":mcp_require_auth(),"authorize":format!("{base}/api/mcp/oauth/authorize"),"token_endpoint":format!("{base}/api/mcp/oauth/token"),"metadata":format!("{base}/.well-known/oauth-authorization-server")}}),
    )
}
