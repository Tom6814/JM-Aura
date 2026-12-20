use super::*;

pub(super) fn rec_doc_posts(d: &Value) -> Vec<Value> {
    arr(d.get("posts"))
}
pub(super) fn rec_stats(p: &Value, me: &str) -> (i64, i64, bool) {
    let comments = arr(p.get("comments"));
    let (like_count, liked) = match p.get("likes") {
        Some(Value::Object(m)) => (m.len(), !me.is_empty() && m.contains_key(me)),
        Some(Value::Array(a)) => (
            a.len(),
            !me.is_empty() && a.iter().any(|x| s(Some(x)) == me),
        ),
        _ => (0, false),
    };
    (like_count as i64, comments.len() as i64, liked)
}
pub(super) fn jm_display_name(st: &AppState, author: &str) -> String {
    let users = st.store.doc("jm.json");
    let Some(map) = users.get("users").and_then(|x| x.as_object()) else {
        return author.to_string();
    };
    let mut profile = map.get(author).and_then(|x| x.get("profile"));
    if profile.is_none() {
        let prefix = format!("{author}#jm#");
        profile = map
            .iter()
            .find(|(k, _)| k.starts_with(&prefix))
            .and_then(|(_, v)| v.get("profile"));
    }
    let name = profile
        .map(|p| {
            let a = s(p.get("fname"));
            if a.is_empty() {
                s(p.get("username"))
            } else {
                a
            }
        })
        .unwrap_or_default();
    if name.is_empty() {
        author.to_string()
    } else {
        name
    }
}
pub(super) fn rec_comment_public(st: &AppState, c: &Value, me: &str, admin: bool) -> Value {
    let author = s(c.get("author"));
    json!({"id":s(c.get("id")),"body":s(c.get("body")),"author":author,"author_name":jm_display_name(st,&author),"created_at":i(c.get("created_at")),"can_delete":admin||(!me.is_empty()&&me==author)})
}

pub(super) fn rec_public(st: &AppState, p: &Value, me: &str, admin: bool) -> Value {
    let (lc, cc, liked) = rec_stats(p, me);
    let author = s(p.get("author"));
    let source = if s(p.get("source")) == "bika" {
        "bika"
    } else {
        "jm"
    };
    let kind = if s(p.get("kind")) == "novel" {
        "novel"
    } else {
        "comic"
    };
    let cid = s(p.get("comic_id"));
    let mut cover = s(p.get("cover_url"));
    if cover.is_empty() && !cid.is_empty() && source != "bika" {
        cover = if kind == "novel" {
            novel_cover_url(&cid)
        } else {
            cover_url(&cid)
        }
    }
    json!({"id":s(p.get("id")),"comic_id":cid,"comic_title":s(p.get("comic_title")),"kind":kind,"source":source,"body":s(p.get("body")),"author":author.clone(),"author_name":jm_display_name(st,&author),"created_at":i(p.get("created_at")),"cover_url":cover,"images":p.get("images").cloned().unwrap_or(json!([])),"like_count":lc,"comment_count":cc,"liked_by_me":liked,"can_delete":admin||(!me.is_empty()&&me==author)})
}
pub(super) static COMMUNITY_RATE: once_cell::sync::Lazy<dashmap::DashMap<String, Vec<i64>>> =
    once_cell::sync::Lazy::new(|| dashmap::DashMap::new());
pub(super) fn community_rate_allow(key: &str, limit: usize) -> bool {
    let cutoff = now() - 60;
    let mut e = COMMUNITY_RATE.entry(key.into()).or_default();
    e.retain(|x| *x > cutoff);
    if e.len() >= limit {
        return false;
    }
    e.push(now());
    true
}

pub(super) fn rec_admin(st: &AppState, u: &str) -> bool {
    if u.trim().is_empty() {
        return false;
    }
    let site_admin = site_user(&st.store.doc("site_users.json"), u)
        .and_then(|x| x.get("is_admin"))
        .and_then(|x| x.as_bool())
        .unwrap_or(false);
    site_admin
        || u.eq_ignore_ascii_case(
            &std::env::var("JM_AURA_RECOMMEND_ADMIN").unwrap_or_else(|_| "Tom6814".into()),
        )
}
pub async fn recommend_list(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Query(q): Query<HashMap<String, String>>,
) -> Json<Value> {
    let page = qi(&q, "page", 1).max(1) as usize;
    let size = (qi(&q, "page_size", 10).clamp(1, 50)) as usize;
    let me = &id.site_user;
    let mut posts = rec_doc_posts(&st.store.doc("recommendations.json"));
    posts.sort_by_key(|x| -i(x.get("created_at")));
    let total = posts.len();
    let start = ((page - 1) * size).min(total);
    let end = (start + size).min(total);
    let admin = rec_admin(&st, me);
    let items = posts[start..end]
        .iter()
        .map(|p| rec_public(&st, p, me, admin))
        .collect::<Vec<_>>();
    env(
        json!({"items":items,"total":total,"page":page,"page_size":size,"has_more":end<total,"is_moderator":admin}),
    )
}
pub(super) fn valid_recommend_id(source: &str, id: &str) -> bool {
    let id = id.trim();
    if source == "bika" {
        return (6..=32).contains(&id.len()) && id.chars().all(|c| c.is_ascii_hexdigit());
    }
    !id.is_empty() && id.len() <= 12 && id.chars().all(|c| c.is_ascii_digit())
}
pub async fn recommend_create(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Json(body): Json<Value>,
) -> Json<Value> {
    if id.site_user.is_empty() {
        return fail(1014, "Not authenticated");
    }
    if !community_rate_allow(&format!("post:{}", id.site_user), 5) {
        return fail(1006, "Rate limit exceeded");
    }
    let source = if s(body.get("source")) == "bika" {
        "bika"
    } else {
        "jm"
    };
    let cid = s(body.get("comic_id")).trim().to_string();
    let kind = if source == "bika" {
        "comic"
    } else if s(body.get("kind")) == "novel" {
        "novel"
    } else {
        "comic"
    };
    let mut title = String::new();
    let mut cover = String::new();
    if !cid.is_empty() {
        if !valid_recommend_id(source, &cid) {
            return fail(1006, "Invalid comic_id");
        }
        if source == "bika" {
            let d = bika_comic_detail(&st, &id, &cid).await.0;
            let x = d.get("data").cloned().unwrap_or(json!({}));
            title = s(x.get("title"));
            cover = s(x.get("cover_url"))
        } else if kind == "novel" {
            if let Ok(v) =
                jm_data(&st, &id, "/novel", vec![("nid".into(), cid.clone())], true).await
            {
                title = s(v.get("name"))
            }
        } else if let Ok(v) = jm_data(
            &st,
            &id,
            "/album",
            vec![("comicName".into(), "".into()), ("id".into(), cid.clone())],
            true,
        )
        .await
        {
            title = s(v.get("name"))
        }
    }
    let text = s(body.get("body"))
        .trim()
        .chars()
        .take(1000)
        .collect::<String>();
    let mut images = arr(body.get("images"))
        .iter()
        .map(|x| s(Some(x)))
        .filter(|x| x.starts_with("http://") || x.starts_with("https://"))
        .collect::<Vec<_>>();
    images.dedup();
    images.truncate(9);
    if text.is_empty() && images.is_empty() {
        return fail(1002, "Missing content");
    }
    let pid = random_b64(12);
    let post = json!({"id":pid,"comic_id":cid,"comic_title":title,"kind":kind,"source":source,"body":text,"author":id.site_user,"created_at":now()*1000,"images":images,"cover_url":cover,"likes":{},"comments":[]});
    st.store.update(
        "recommendations.json",
        json!({"v":1,"posts":[]}),
        false,
        |d| {
            let root = d.as_object_mut().unwrap();
            if !root.contains_key("posts") {
                root.insert("posts".into(), json!([]));
            }
            let a = root.get_mut("posts").unwrap().as_array_mut().unwrap();
            a.push(post.clone());
            if a.len() > 5000 {
                let n = a.len() - 5000;
                a.drain(0..n);
            }
        },
    );
    env(json!({"status":"success","post":rec_public(&st,&post,&id.site_user,true)}))
}
pub async fn recommend_delete(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path(pid): Path<String>,
) -> Json<Value> {
    if id.site_user.is_empty() {
        return fail(1014, "Not authenticated");
    }
    let admin = rec_admin(&st, &id.site_user);
    let mut result = Err("Post not found");
    st.store.update(
        "recommendations.json",
        json!({"v":1,"posts":[]}),
        false,
        |d| {
            if let Some(a) = d.get_mut("posts").and_then(|x| x.as_array_mut()) {
                if let Some(pos) = a.iter().position(|x| s(x.get("id")) == pid) {
                    if admin || s(a[pos].get("author")) == id.site_user {
                        a.remove(pos);
                        result = Ok(())
                    } else {
                        result = Err("Permission denied")
                    }
                }
            }
        },
    );
    match result {
        Ok(_) => env(json!({"status":"success"})),
        Err(e) => fail(1002, e),
    }
}
pub async fn recommend_like(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path(pid): Path<String>,
) -> Json<Value> {
    if id.site_user.is_empty() {
        return fail(1014, "Not authenticated");
    }
    if !community_rate_allow(&format!("like:{}", id.site_user), 40) {
        return fail(1006, "Too many requests");
    }
    let mut out = None;
    st.store.update(
        "recommendations.json",
        json!({"v":1,"posts":[]}),
        false,
        |d| {
            if let Some(p) = d
                .get_mut("posts")
                .and_then(|x| x.as_array_mut())
                .and_then(|a| a.iter_mut().find(|x| s(x.get("id")) == pid))
            {
                let m = p.as_object_mut().unwrap();
                if !m.get("likes").and_then(|x| x.as_object()).is_some() {
                    m.insert("likes".into(), json!({}));
                }
                let (liked, like_count) = {
                    let likes = m.get_mut("likes").unwrap().as_object_mut().unwrap();
                    let mut liked = false;
                    if likes.remove(&id.site_user).is_none() {
                        likes.insert(id.site_user.clone(), json!(now() * 1000));
                        liked = true;
                    }
                    (liked, likes.len())
                };
                if like_count == 0 {
                    m.remove("likes");
                }
                out = Some(json!({"liked":liked,"like_count":like_count}))
            }
        },
    );
    if let Some(x) = out {
        env(x)
    } else {
        fail(1002, "Post not found")
    }
}
pub async fn recommend_comments(
    State(_st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path(pid): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Json<Value> {
    let page = qi(&q, "page", 1).max(1) as usize;
    let size = qi(&q, "page_size", 20).clamp(1, 100) as usize;
    let d = _st.store.doc("recommendations.json");
    let posts_tmp = arr(d.get("posts"));
    let Some(p) = posts_tmp.iter().find(|x| s(x.get("id")) == pid) else {
        return fail(1002, "Post not found");
    };
    let mut cs = arr(p.get("comments"));
    cs.sort_by_key(|x| -i(x.get("created_at")));
    let total = cs.len();
    let start = ((page - 1) * size).min(total);
    let end = (start + size).min(total);
    let me = &id.site_user;
    let admin = rec_admin(&_st, me);
    let items = cs[start..end]
        .iter()
        .map(|c| rec_comment_public(&_st, c, me, admin))
        .collect::<Vec<_>>();
    env(json!({"items":items,"total":total,"page":page,"page_size":size,"has_more":end<total}))
}
pub async fn recommend_comment_create(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path(pid): Path<String>,
    Json(body): Json<Value>,
) -> Json<Value> {
    if id.site_user.is_empty() {
        return fail(1014, "Not authenticated");
    }
    let text = s(body.get("body"))
        .trim()
        .chars()
        .take(500)
        .collect::<String>();
    if !community_rate_allow(&format!("comment:{}", id.site_user), 20) {
        return fail(1006, "Too many requests");
    }
    if text.is_empty() {
        return fail(1002, "Missing content");
    }
    let c = json!({"id":random_b64(10),"body":text,"author":id.site_user,"author_name":jm_display_name(&st,&id.site_user),"created_at":now()*1000,"can_delete":true});
    let mut ok = false;
    st.store.update(
        "recommendations.json",
        json!({"v":1,"posts":[]}),
        false,
        |d| {
            if let Some(p) = d
                .get_mut("posts")
                .and_then(|x| x.as_array_mut())
                .and_then(|a| a.iter_mut().find(|x| s(x.get("id")) == pid))
            {
                let m = p.as_object_mut().unwrap();
                if !m.contains_key("comments") {
                    m.insert("comments".into(), json!([]));
                }
                let cs = m.get_mut("comments").unwrap().as_array_mut().unwrap();
                cs.push(c.clone());
                if cs.len() > 500 {
                    let n = cs.len() - 500;
                    cs.drain(0..n);
                }
                ok = true
            }
        },
    );
    if ok {
        env(c)
    } else {
        fail(1002, "Post not found")
    }
}
pub async fn recommend_comment_delete(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path(cid): Path<String>,
) -> Json<Value> {
    if id.site_user.is_empty() {
        return fail(1014, "Not authenticated");
    }
    let admin = rec_admin(&st, &id.site_user);
    let mut ok = false;
    st.store.update(
        "recommendations.json",
        json!({"v":1,"posts":[]}),
        false,
        |d| {
            if let Some(posts) = d.get_mut("posts").and_then(|x| x.as_array_mut()) {
                for p in posts {
                    if let Some(cs) = p.get_mut("comments").and_then(|x| x.as_array_mut()) {
                        if let Some(pos) = cs.iter().position(|x| s(x.get("id")) == cid) {
                            if admin || s(cs[pos].get("author")) == id.site_user {
                                cs.remove(pos);
                                ok = true;
                            }
                            break;
                        }
                    }
                }
            }
        },
    );
    if ok {
        env(json!({"status":"success"}))
    } else {
        fail(1002, "Permission denied")
    }
}

