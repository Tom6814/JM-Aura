use super::*;

pub fn bika_img_kind(file_server: &str, pathv: &str, kind: &str) -> String {
    let mut u = file_server.trim().to_string();
    let mut p = pathv.trim().to_string();
    if u.is_empty() || p.is_empty() {
        return String::new();
    }
    // 2025 年后新上传的哔咔资源使用 m/vN 对象路径。它们不能走
    // img.picacomic.com 的 imgproxy 规则，真实对象暴露在对应 storage 域名的
    // /static/m/vN/ 下；Breeze 插件也采用了同样的修正。若漏掉这一步，
    // 新封面会稳定 404，并被误看成上游删图。
    if p.trim_start_matches('/').starts_with("m/v") {
        let static_path = p.trim_start_matches('/');
        let static_path = if static_path.starts_with("static/") {
            static_path.to_string()
        } else {
            format!("static/{static_path}")
        };
        return format!("{}/{static_path}", u.trim_end_matches('/'));
    }
    if u == "https://storage1.picacomic.com" {
        u = if kind == "cover" {
            "https://img.picacomic.com".into()
        } else {
            "https://s3.picacomic.com".into()
        }
    } else if u == "https://storage-b.picacomic.com" {
        u = if kind == "creator" {
            "https://storage-b.picacomic.com".into()
        } else if kind == "cover" {
            "https://img.picacomic.com".into()
        } else {
            "https://storage-b.diwodiwo.xyz".into()
        }
    }
    if p.contains("picacomic-paint.jpg") || p.contains("picacomic-gift.jpg") {
        u = "https://s3.picacomic.com/static".into()
    } else if p.contains("tobeimg/") {
        p = p.replacen("tobeimg/", "", 1)
    } else if p.contains("tobs/") {
        p = format!("static/{}", p.replacen("tobs/", "", 1))
    } else if !p.contains('/') && !u.contains("static") {
        p = format!("static/{p}")
    }
    format!("{u}/{p}")
}
pub fn bika_img(file_server: &str, pathv: &str, cover: bool) -> String {
    bika_img_kind(file_server, pathv, if cover { "cover" } else { "else" })
}
fn bika_sum_mode(x: &Value, favorite: bool) -> Option<Value> {
    let m = x.as_object()?;
    let id = s(m.get("_id").or(m.get("id")));
    if id.is_empty() {
        return None;
    }
    let th = m.get("thumb").cloned().unwrap_or(json!({}));
    let cover = bika_img_kind(
        &s(th.get("fileServer")),
        &s(th.get("path")),
        if favorite { "favourite" } else { "cover" },
    );
    let cats = arr(m.get("categories"))
        .iter()
        .map(|x| s(Some(x)))
        .filter(|x| !x.is_empty())
        .collect::<Vec<_>>();
    Some(
        json!({"source":"bika","comic_id":id,"title":s(m.get("title")),"author":author(m.get("author")),"cover_url":cover,"tags":tags(m.get("tags")),"category":cats.first().cloned(),"views":m.get("totalViews").cloned(),"likes":m.get("likesCount").cloned().or(m.get("totalLikes").cloned()),"raw":x}),
    )
}
pub(super) fn bika_sum(x: &Value) -> Option<Value> {
    bika_sum_mode(x, false)
}
pub(super) fn bika_sum_fav(x: &Value) -> Option<Value> {
    bika_sum_mode(x, true)
}

static BIKA_PUBLIC_TOKEN: once_cell::sync::Lazy<dashmap::DashMap<String, String>> =
    once_cell::sync::Lazy::new(|| dashmap::DashMap::new());
pub(crate) fn bika_cred_login(st: &AppState, site: &str) -> (String, String, String) {
    let doc = st.store.doc("bika_credentials.json");
    let base = format!("/users/{site}");
    let mut email = s(doc.pointer(&format!("{base}/active")));
    if email.is_empty() {
        let mut keys: Vec<String> = doc
            .pointer(&format!("{base}/accounts"))
            .and_then(|x| x.as_object())
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default();
        keys.sort();
        email = keys.first().cloned().unwrap_or_default();
    }
    if email.is_empty() {
        return (String::new(), String::new(), String::new());
    }
    let rec = doc.pointer(&format!("{base}/accounts/{email}"));
    (
        email,
        s(rec.and_then(|x| x.get("password_plain"))),
        s(rec.and_then(|x| x.get("token"))),
    )
}
pub(super) fn bika_cred_set(st: &AppState, site: &str, email: &str, password: &str, token: &str) {
    st.store.update(
        "bika_credentials.json",
        json!({"v":1,"users":{}}),
        true,
        |d| {
            if !d.is_object() {
                *d = json!({"v":1,"users":{}});
            }
            let root = d.as_object_mut().unwrap();
            root.insert("v".into(), json!(1));
            if !root.contains_key("users") {
                root.insert("users".into(), json!({}));
            }
            let users = root.get_mut("users").unwrap().as_object_mut().unwrap();
            if !users.contains_key(site) {
                users.insert(site.into(), json!({"accounts":{}}));
            }
            let b = users.get_mut(site).unwrap().as_object_mut().unwrap();
            if !b.contains_key("accounts") {
                b.insert("accounts".into(), json!({}));
            }
            let acc = b.get_mut("accounts").unwrap().as_object_mut().unwrap();
            acc.insert(
                email.into(),
                json!({"password_plain":password,"password_keyring":false,"token":token,"token_at":now()}),
            );
            b.insert("active".into(), json!(email));
        },
    );
}
fn bika_cred_set_token(st: &AppState, site: &str, email: &str, token: &str) {
    let (_, pw, _) = bika_cred_login(st, site);
    bika_cred_set(st, site, email, &pw, token);
}
pub(super) fn bika_cred_clear(st: &AppState, site: &str) {
    st.store.update(
        "bika_credentials.json",
        json!({"v":1,"users":{}}),
        true,
        |d| {
            if let Some(users) = d.get_mut("users").and_then(|x| x.as_object_mut()) {
                users.remove(site);
            }
        },
    );
}

pub(crate) fn copy_cred_login(st: &AppState, site: &str) -> (String, String, String) {
    let doc = st.store.doc("copy_credentials.json");
    let base = format!("/users/{site}");
    let mut username = s(doc.pointer(&format!("{base}/active")));
    if username.is_empty() {
        let mut keys: Vec<String> = doc
            .pointer(&format!("{base}/accounts"))
            .and_then(|x| x.as_object())
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default();
        keys.sort();
        username = keys.first().cloned().unwrap_or_default();
    }
    if username.is_empty() {
        return (String::new(), String::new(), String::new());
    }
    let rec = doc.pointer(&format!("{base}/accounts/{username}"));
    (
        username,
        s(rec.and_then(|x| x.get("password_plain"))),
        s(rec.and_then(|x| x.get("token"))),
    )
}
pub(super) fn copy_cred_set(st: &AppState, site: &str, username: &str, password: &str, token: &str) {
    st.store.update(
        "copy_credentials.json",
        json!({"v":1,"users":{}}),
        true,
        |d| {
            if !d.is_object() {
                *d = json!({"v":1,"users":{}});
            }
            let root = d.as_object_mut().unwrap();
            root.insert("v".into(), json!(1));
            if !root.contains_key("users") {
                root.insert("users".into(), json!({}));
            }
            let users = root.get_mut("users").unwrap().as_object_mut().unwrap();
            if !users.contains_key(site) {
                users.insert(site.into(), json!({"accounts":{}}));
            }
            let b = users.get_mut(site).unwrap().as_object_mut().unwrap();
            if !b.contains_key("accounts") {
                b.insert("accounts".into(), json!({}));
            }
            let acc = b.get_mut("accounts").unwrap().as_object_mut().unwrap();
            acc.insert(
                username.into(),
                json!({"password_plain":password,"password_keyring":false,"token":token,"token_at":now()}),
            );
            b.insert("active".into(), json!(username));
        },
    );
}
pub(super) fn copy_cred_clear(st: &AppState, site: &str) {
    st.store.update(
        "copy_credentials.json",
        json!({"v":1,"users":{}}),
        true,
        |d| {
            if let Some(users) = d.get_mut("users").and_then(|x| x.as_object_mut()) {
                users.remove(site);
            }
        },
    );
}
pub(super) fn copy_auth_expired(e: &str) -> bool {
    let x = e.to_lowercase();
    e.starts_with("HTTP 401")
        || e.starts_with("HTTP 403")
        || x.contains("invalid token")
        || x.contains("login again")
        || x.contains("unauthorized")
}

pub(super) async fn copy_relogin(st: &AppState, id: &Identity) -> String {
    let (username, password, _) = copy_cred_login(st, &id.site_user);
    if username.is_empty() || password.is_empty() {
        return String::new();
    }
    if let Ok(v) = st.copy.login(&username, &password).await {
        let token = s(v.get("token"));
        if !token.is_empty() {
            copy_cred_set(st, &id.site_user, &username, &password, &token);
            return token;
        }
    }
    String::new()
}

pub(super) async fn copy_user_token(st: &AppState, id: &Identity) -> String {
    if id.site_user.is_empty() {
        return String::new();
    }
    let (_, _, token) = copy_cred_login(st, &id.site_user);
    if !token.is_empty() {
        return token;
    }
    copy_relogin(st, id).await
}
pub(crate) fn bika_migrate_legacy(st: &AppState, site: &str) {
    let (email, _, _) = bika_cred_login(st, site);
    if !email.is_empty() || site.is_empty() {
        return;
    }
    let old = st
        .store
        .doc(&format!("bika/{}.json", crate::state::safe_user(site)));
    let email = s(old.get("email"));
    let pw = s(old.get("password_plain"));
    let token = s(old.get("token"));
    if !email.is_empty() && (!token.is_empty() || !pw.is_empty()) {
        bika_cred_set(st, site, &email, &pw, &token);
    }
}

fn bika_token_expiring(token: &str) -> bool {
    let Some(payload) = token.split('.').nth(1) else {
        return false;
    };
    let Ok(raw) = general_purpose::URL_SAFE_NO_PAD.decode(payload) else {
        return false;
    };
    let Ok(v) = serde_json::from_slice::<Value>(&raw) else {
        return false;
    };
    v.get("exp")
        .and_then(|x| x.as_i64())
        .map(|exp| exp <= now() + 300)
        .unwrap_or(false)
}

pub(super) async fn bika_user_token(st: &AppState, id: &Identity) -> String {
    if id.site_user.is_empty() {
        return String::new();
    }
    bika_migrate_legacy(st, &id.site_user);
    let (email, pw, token) = bika_cred_login(st, &id.site_user);
    if !token.is_empty() && !bika_token_expiring(&token) {
        return crate::bika::pack_token(&token, &email, &pw);
    }
    if !email.is_empty() && !pw.is_empty() {
        if let Ok(t) = st.bika.sign_in(&email, &pw).await {
            bika_cred_set_token(st, &id.site_user, &email, &t);
            return crate::bika::pack_token(&t, &email, &pw);
        }
    }
    String::new()
}
fn bika_public_saved_token(st: &AppState, email: &str) -> String {
    let v = st.store.doc("bika_public_token.json");
    let saved_email = s(v.get("email"));
    let token = s(v.get("token"));
    if saved_email == email && !token.is_empty() && !bika_token_expiring(&token) {
        token
    } else {
        String::new()
    }
}

fn bika_public_save_token(st: &AppState, email: &str, token: &str) {
    st.store
        .update("bika_public_token.json", json!({"v":1}), true, |v| {
            *v = json!({
                "v": 1,
                "email": email,
                "token": token,
                "updated_at": now(),
            });
        });
}

pub(crate) async fn bika_token(st: &AppState, id: &Identity) -> String {
    let user_token = bika_user_token(st, id).await;
    if !user_token.is_empty() {
        return user_token;
    }
    let email = std::env::var("BIKA_ACCOUNT")
        .unwrap_or_default()
        .trim()
        .to_string();
    let pw = std::env::var("BIKA_PASSWORD").unwrap_or_default();
    if email.is_empty() || pw.is_empty() {
        return String::new();
    }
    if let Some(t) = BIKA_PUBLIC_TOKEN.get("token").map(|x| x.clone()) {
        if !bika_token_expiring(&t) {
            return crate::bika::pack_token(&t, &email, &pw);
        }
    }
    let saved = bika_public_saved_token(st, &email);
    if !saved.is_empty() {
        BIKA_PUBLIC_TOKEN.insert("token".into(), saved.clone());
        return crate::bika::pack_token(&saved, &email, &pw);
    }
    if let Ok(t) = st.bika.sign_in(&email, &pw).await {
        BIKA_PUBLIC_TOKEN.insert("token".into(), t.clone());
        bika_public_save_token(st, &email, &t);
        return crate::bika::pack_token(&t, &email, &pw);
    }
    String::new()
}

pub(crate) async fn bika_eps_page_cached(
    st: &AppState,
    tok: &str,
    cid: &str,
    page: i64,
) -> Result<Arc<Value>, String> {
    static EPS_CACHE: once_cell::sync::Lazy<moka::sync::Cache<String, Arc<Value>>> =
        once_cell::sync::Lazy::new(|| {
            moka::sync::Cache::builder()
                .max_capacity(2000)
                .time_to_live(std::time::Duration::from_secs(21600))
                .build()
        });
    let key = format!("eps:{cid}:{page}");
    if let Some(v) = EPS_CACHE.get(&key) {
        return Ok(v);
    }
    static EPS_FLIGHTS: once_cell::sync::Lazy<
        dashmap::DashMap<String, Arc<tokio::sync::Mutex<()>>>,
    > = once_cell::sync::Lazy::new(dashmap::DashMap::new);
    let flight = EPS_FLIGHTS
        .entry(key.clone())
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
        .clone();
    let _guard = flight.lock().await;
    if let Some(v) = EPS_CACHE.get(&key) {
        EPS_FLIGHTS.remove(&key);
        return Ok(v);
    }
    let v = st
        .bika
        .request(
            reqwest::Method::GET,
            &format!("/comics/{cid}/eps"),
            vec![("page".into(), page.to_string())],
            None,
            tok,
        )
        .await;
    EPS_FLIGHTS.remove(&key);
    let v = Arc::new(v?);
    EPS_CACHE.insert(key.clone(), v.clone());
    EPS_FLIGHTS.remove(&key);
    Ok(v)
}
pub(crate) async fn bika_pages_cached(
    st: &AppState,
    tok: &str,
    cid: &str,
    order: i64,
    page: i64,
) -> Result<Arc<Value>, String> {
    static PAGES_CACHE: once_cell::sync::Lazy<moka::sync::Cache<String, Arc<Value>>> =
        once_cell::sync::Lazy::new(|| {
            moka::sync::Cache::builder()
                .max_capacity(1200)
                .time_to_live(std::time::Duration::from_secs(21600))
                .build()
        });
    let key = format!("pages:{cid}:{order}:{page}");
    if let Some(v) = PAGES_CACHE.get(&key) {
        return Ok(v);
    }
    static PAGE_FLIGHTS: once_cell::sync::Lazy<
        dashmap::DashMap<String, Arc<tokio::sync::Mutex<()>>>,
    > = once_cell::sync::Lazy::new(dashmap::DashMap::new);
    let flight = PAGE_FLIGHTS
        .entry(key.clone())
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
        .clone();
    let _guard = flight.lock().await;
    if let Some(v) = PAGES_CACHE.get(&key) {
        PAGE_FLIGHTS.remove(&key);
        return Ok(v);
    }
    let v = st
        .bika
        .request(
            reqwest::Method::GET,
            &format!("/comics/{cid}/order/{order}/pages"),
            vec![("page".into(), page.to_string())],
            None,
            tok,
        )
        .await;
    PAGE_FLIGHTS.remove(&key);
    let v = Arc::new(v?);
    PAGES_CACHE.insert(key.clone(), v.clone());
    PAGE_FLIGHTS.remove(&key);
    Ok(v)
}

fn bika_strip_favorite(v: &mut Value) {
    if let Some(c) = v.get_mut("comic").and_then(|x| x.as_object_mut()) {
        c.insert("isFavourite".into(), json!(false));
    } else if let Some(c) = v.as_object_mut() {
        c.insert("isFavourite".into(), json!(false));
    }
}
async fn bika_comic_info_public_cached(
    st: &AppState,
    tok: &str,
    cid: &str,
) -> Result<Arc<Value>, String> {
    static COMIC_CACHE: once_cell::sync::Lazy<moka::sync::Cache<String, Arc<Value>>> =
        once_cell::sync::Lazy::new(|| {
            moka::sync::Cache::builder()
                .max_capacity(5000)
                .time_to_live(std::time::Duration::from_secs(600))
                .build()
        });
    let key = format!("comic:{cid}");
    if let Some(v) = COMIC_CACHE.get(&key) {
        return Ok(v);
    }
    static COMIC_FLIGHTS: once_cell::sync::Lazy<
        dashmap::DashMap<String, Arc<tokio::sync::Mutex<()>>>,
    > = once_cell::sync::Lazy::new(dashmap::DashMap::new);
    let flight = COMIC_FLIGHTS
        .entry(key.clone())
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
        .clone();
    let _guard = flight.lock().await;
    if let Some(v) = COMIC_CACHE.get(&key) {
        COMIC_FLIGHTS.remove(&key);
        return Ok(v);
    }
    let res = st
        .bika
        .request(
            reqwest::Method::GET,
            &format!("/comics/{cid}"),
            vec![],
            None,
            tok,
        )
        .await;
    COMIC_FLIGHTS.remove(&key);
    let mut v = res?;
    bika_strip_favorite(&mut v);
    let v = Arc::new(v);
    COMIC_CACHE.insert(key, v.clone());
    Ok(v)
}

pub(super) async fn bika_comic_detail(st: &AppState, id: &Identity, cid: &str) -> Json<Value> {
    let tok = bika_token(st, id).await;
    let user_logged = !bika_cred_login(st, &id.site_user).0.is_empty();
    let comic_result = if user_logged {
        st.bika
            .request(
                reqwest::Method::GET,
                &format!("/comics/{cid}"),
                vec![],
                None,
                &tok,
            )
            .await
    } else {
        bika_comic_info_public_cached(st, &tok, cid)
            .await
            .map(|x| (*x).clone())
    };
    match comic_result {
        Ok(d) => {
            let c = d.get("comic").cloned().unwrap_or(d.clone());
            let epsn = i(c.get("epsCount"));
            let pages = (epsn / 40 + 1).max(1);
            let mut eps = vec![];
            for p in 1..=pages {
                if let Ok(ed) = bika_eps_page_cached(st, &tok, cid, p).await {
                    eps.extend(arr(ed.pointer("/eps/docs")))
                }
            }
            eps.sort_by_key(|x| i(x.get("order")));
            let chapters=eps.iter().filter_map(|e|{let ord=i(e.get("order"));if ord<=0{None}else{Some(json!({"id":format!("{cid}:{ord}"),"title":s(e.get("title")),"order":ord}))}}).collect::<Vec<_>>();
            let th = c.get("thumb").cloned().unwrap_or(json!({}));
            let cover = bika_img(&s(th.get("fileServer")), &s(th.get("path")), true);
            let cats = arr(c.get("categories"))
                .iter()
                .map(|x| s(Some(x)))
                .filter(|x| !x.is_empty())
                .collect::<Vec<_>>();
            let desc = sanitize_comment_text(&s(c.get("description")))
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            let detail = json!({"source":"bika","comic_id":cid,"title":s(c.get("title")),"author":author(c.get("author")),"cover_url":cover,"description":desc,"tags":tags(c.get("tags")),"category":cats.first().cloned(),"is_favorite":user_logged&&c.get("isFavourite").and_then(|x|x.as_bool()).unwrap_or(false),"chapters":chapters,"raw":c});
            env(mark_detail(st, id, "bika", detail).await)
        }
        Err(e) => fail(1002, &e),
    }
}
pub(super) async fn bika_chapter_detail(st: &AppState, id: &Identity, key: &str) -> Json<Value> {
    let Some((cid, ords)) = key.rsplit_once(':') else {
        return fail(1002, "无效的章节标识");
    };
    let Ok(order) = ords.parse::<i64>() else {
        return fail(1002, "无效的章节标识");
    };
    let tok = bika_token(st, id).await;
    let mut docs = vec![];
    let mut title = String::new();
    for page in 1..=50 {
        match bika_pages_cached(st, &tok, cid, order, page).await {
            Ok(d) => {
                if title.is_empty() {
                    title = s(d.pointer("/ep/title"))
                }
                docs.extend(arr(d.pointer("/pages/docs")));
                let total = i(d.pointer("/pages/pages"));
                if page >= total || total <= 1 {
                    break;
                }
            }
            Err(e) => {
                if page == 1 {
                    return fail(1002, &e);
                } else {
                    break;
                }
            }
        }
    }
    let images = docs
        .iter()
        .map(|x| {
            let media = x.get("media").cloned().unwrap_or(json!({}));
            let raw = bika_img(&s(media.get("fileServer")), &s(media.get("path")), false);
            let mut name = s(media.get("originalName"));
            if name.is_empty() {
                name = s(media.get("path")).rsplit('/').next().unwrap_or("").into()
            }
            let proxy = if raw.is_empty() {
                Value::Null
            } else {
                json!(format!(
                    "/api/image-proxy.jpg?url={}",
                    url::form_urlencoded::byte_serialize(raw.as_bytes()).collect::<String>()
                ))
            };
            // 哔咔正文图不需要 canvas 还原，优先让浏览器直连上游 CDN；
            // 直连失败/被阻断时前端再用 fallback_url 回退到本站代理。
            json!({"name":name,"url":raw,"fallback_url":proxy})
        })
        .collect::<Vec<_>>();
    env(
        json!({"source":"bika","chapter_id":key,"title":title,"images":images,"raw":{"scramble_id":"0","album_id":cid,"photo_id":order.to_string(),"index":order}}),
    )
}
