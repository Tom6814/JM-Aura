use super::*;

pub(super) fn site_users_map_mut(d: &mut Value) -> &mut serde_json::Map<String, Value> {
    let compatible = d.get("users").and_then(|x| x.as_object()).is_some();
    if !compatible {
        let old = std::mem::replace(d, Value::Null);
        let mut users = serde_json::Map::new();
        if let Some(obj) = old.as_object() {
            if let Some(existing) = obj.get("users").and_then(|x| x.as_object()) {
                users = existing.clone();
            } else {
                for (k, v) in obj {
                    if v.get("salt_b64").is_some() && v.get("hash_b64").is_some() {
                        users.insert(k.clone(), v.clone());
                    }
                }
            }
        }
        *d = json!({"v":1,"users":users});
    }
    d.get_mut("users").and_then(|x| x.as_object_mut()).unwrap()
}

fn yaml_scalar(v: &str) -> String {
    let mut x = v.trim().to_string();
    if let Some(pos) = x.find(" #") {
        x.truncate(pos);
    }
    x = x.trim().trim_matches('"').trim_matches('\'').to_string();
    x
}
pub(super) fn migrate_op_yml_credentials(st: &AppState, site_user_name: &str) {
    if site_user_name.is_empty() || !cred_get(st, site_user_name).0.is_empty() {
        return;
    }
    let mut candidates = vec![];
    if let Ok(p) = std::env::var("JM_AURA_CONFIG_PATH") {
        if !p.trim().is_empty() {
            candidates.push(PathBuf::from(p));
        }
    }
    candidates.push(PathBuf::from("config/op.yml"));
    candidates.push(PathBuf::from("../config/op.yml"));
    candidates.push(st.store.path("op.yml"));
    let Some(path) = candidates.into_iter().find(|p| p.is_file()) else {
        return;
    };
    let Ok(txt) = std::fs::read_to_string(&path) else {
        return;
    };
    let mut user = String::new();
    let mut pass = String::new();
    let mut out_lines = vec![];
    for line in txt.lines() {
        let trimmed = line.trim_start();
        let indent = line.len() - trimmed.len();
        if indent == 0 {
            if let Some(v) = trimmed.strip_prefix("username:") {
                user = yaml_scalar(v);
                continue;
            }
            if let Some(v) = trimmed.strip_prefix("password:") {
                pass = yaml_scalar(v);
                continue;
            }
        }
        out_lines.push(line);
    }
    if !user.is_empty() && !pass.is_empty() {
        cred_set(st, site_user_name, &user, &pass);
        let mut rewritten = out_lines.join("\n");
        if txt.ends_with('\n') {
            rewritten.push('\n');
        }
        let tmp = path.with_extension("yml.tmp");
        if std::fs::write(&tmp, rewritten).is_ok() {
            let _ = std::fs::rename(tmp, &path);
        }
    }
}
pub(super) fn migrate_legacy_cookies(st: &AppState, user: &str) {
    if user.is_empty() || !st.store.read_cookies(user).is_empty() {
        return;
    }
    let candidates = [
        PathBuf::from("config/cookies.json"),
        PathBuf::from("../config/cookies.json"),
        st.store.path("cookies.json"),
    ];
    let Some(path) = candidates.into_iter().find(|p| p.is_file()) else {
        return;
    };
    let Ok(txt) = std::fs::read_to_string(path) else {
        return;
    };
    let Ok(v) = serde_json::from_str::<Value>(&txt) else {
        return;
    };
    let mut cookies = HashMap::new();
    for (k, x) in obj(&v) {
        let val = match x {
            Value::String(s) => s,
            Value::Number(n) => n.to_string(),
            Value::Bool(b) => b.to_string(),
            _ => continue,
        };
        if !k.trim().is_empty() && !val.is_empty() {
            cookies.insert(k, val);
        }
    }
    if !cookies.is_empty() {
        st.store.write_cookies(user, &cookies);
    }
}
pub async fn site_login(
    State(st): State<AppState>,
    axum::extract::ConnectInfo(addr): axum::extract::ConnectInfo<std::net::SocketAddr>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let ip = headers
        .get("x-forwarded-for")
        .and_then(|x| x.to_str().ok())
        .and_then(|x| x.split(',').next())
        .map(str::trim)
        .filter(|x| !x.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| addr.ip().to_string());
    static LOGIN_RATE: once_cell::sync::Lazy<dashmap::DashMap<String, Vec<i64>>> =
        once_cell::sync::Lazy::new(dashmap::DashMap::new);
    if LOGIN_RATE.len() >= 4096 {
        LOGIN_RATE.clear();
    }
    let cutoff = now() - 60;
    let mut hits = LOGIN_RATE.entry(format!("login:{ip}")).or_default();
    hits.retain(|x| *x > cutoff);
    if hits.len() >= 10 {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            Json(errst(1006, "Rate limit exceeded")),
        )
            .into_response();
    }
    hits.push(now());
    drop(hits);

    let u = norm_user(body.get("username").and_then(|x| x.as_str()).unwrap_or(""));
    let pw = body.get("password").and_then(|x| x.as_str()).unwrap_or("");
    if u.is_empty() || pw.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(errst(1002, "Username and password required")),
        )
            .into_response();
    }
    match st.jm.login(&u, pw).await {
        Err(e) => {
            return (
                StatusCode::UNAUTHORIZED,
                Json(errst(1002, &format!("JM Login failed: {e}"))),
            )
                .into_response()
        }
        Ok((_raw, captured)) => {
            let salt = random_b64(16);
            let sb = general_purpose::STANDARD
                .decode(&salt)
                .unwrap_or_else(|_| salt.as_bytes().to_vec());
            let h = hash_pw_async(pw.to_string(), sb.clone()).await;
            st.store.update("site_users.json", json!({"v":1,"users":{}}), true, |d| {
                let users = site_users_map_mut(d);
                let old_admin = users
                    .get(&u)
                    .and_then(|x| x.get("is_admin"))
                    .and_then(|x| x.as_bool())
                    .unwrap_or(false);
                users.insert(
                    u.clone(),
                    json!({"salt_b64":general_purpose::STANDARD.encode(&sb),"hash_b64":general_purpose::STANDARD.encode(h),"is_admin":old_admin,"created_at":now()}),
                );
            });
            migrate_op_yml_credentials(&st, &u);
            cred_set(&st, &u, &u, pw);
            st.store.write_cookies(&u, &captured);
            migrate_legacy_cookies(&st, &u);
            jm_profile_store(&st, &u, &_raw);
            let sid = create_session(&st.store, &u);
            let is_admin = st.store.read_doc("site_users.json", |users| {
                site_user(users, &u)
                    .and_then(|x| x.get("is_admin"))
                    .and_then(|x| x.as_bool())
                    .unwrap_or(false)
            });
            let mut resp = Json(ok(json!({"username":u,"is_admin":is_admin}))).into_response();
            if let Ok(v) = HeaderValue::from_str(&format!(
                "jm_aura_sid={sid}; Path=/; HttpOnly; Max-Age=604800; SameSite=Lax"
            )) {
                resp.headers_mut().insert(header::SET_COOKIE, v);
            }
            resp
        }
    }
}
pub async fn site_me(State(st): State<AppState>, id: Extension<Identity>) -> Json<Value> {
    let id = id.0;
    if id.site_user.is_empty() {
        return fail(1014, "未登录");
    }
    let admin = st.store.read_doc("site_users.json", |users| {
        site_user(users, &id.site_user)
            .and_then(|x| x.get("is_admin"))
            .and_then(|x| x.as_bool())
            .unwrap_or(false)
    });
    env(json!({"username":id.site_user,"is_admin":admin}))
}
pub async fn site_logout(State(st): State<AppState>, req: Request<Body>) -> Response {
    if let Some(c) = req
        .headers()
        .get(header::COOKIE)
        .and_then(|x| x.to_str().ok())
    {
        for p in c.split(';') {
            if let Some((a, b)) = p.trim().split_once('=') {
                if a == "jm_aura_sid" {
                    delete_session(&st.store, b);
                }
            }
        }
    }
    let mut resp = Json(ok(json!({"status":"success"}))).into_response();
    resp.headers_mut().insert(
        header::SET_COOKIE,
        HeaderValue::from_static("jm_aura_sid=; Path=/; HttpOnly; Max-Age=0; SameSite=Lax"),
    );
    resp
}
pub async fn site_online(State(st): State<AppState>) -> Json<Value> {
    let cutoff = now() - 120;
    let n = st.online.iter().filter(|x| *x.value() >= cutoff).count();
    env(json!({"online":n}))
}
pub(super) fn announcement_text(st: &AppState) -> String {
    crate::admin::content_text(&st.store, "announcement")
}
pub async fn config_get(State(st): State<AppState>, id: Extension<Identity>) -> Json<Value> {
    let id = id.0;
    let u = if id.site_user.is_empty() {
        String::new()
    } else {
        crate::api::cred_user(&st, &id.site_user)
    };
    let logged = !u.is_empty() && !st.store.read_cookies(&id.user).is_empty();
    let txt = announcement_text(&st);
    let about = crate::admin::content_text(&st.store, "about");
    Json(
        json!({"st":1001,"msg":"ok","username":u.clone(),"is_logged_in":logged,"announcement":txt.clone(),"about":about.clone(),"data":{"username":u,"is_logged_in":logged,"announcement":txt,"about":about}}),
    )
}
pub fn cred_active(st: &AppState, site: &str) -> String {
    let d = st.store.doc("credentials.json");
    s(d.pointer(&format!("/users/{}/active", site)))
}
pub fn cred_get(st: &AppState, site: &str) -> (String, String) {
    let d = st.store.doc("credentials.json");
    let mut u = cred_active(st, site);
    if u.is_empty() {
        let mut keys: Vec<String> = d
            .pointer(&format!("/users/{}/accounts", site))
            .and_then(|x| x.as_object())
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default();
        keys.sort();
        u = keys.first().cloned().unwrap_or_default()
    }
    let p = s(d.pointer(&format!("/users/{}/accounts/{}/password_plain", site, u)));
    (u, p)
}
pub fn cred_set(st: &AppState, site: &str, user: &str, pass: &str) {
    st.store
        .update("credentials.json", json!({"v":2,"users":{}}), true, |d| {
            if !d.is_object() {
                *d = json!({"v":2,"users":{}})
            }
            let root = d.as_object_mut().unwrap();
            root.insert("v".into(), json!(2));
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
                user.into(),
                json!({"password_plain":pass,"password_keyring":false}),
            );
            b.insert("active".into(), json!(user));
        });
}
pub fn cred_clear(st: &AppState, site: &str) {
    st.store
        .update("credentials.json", json!({"v":2,"users":{}}), true, |d| {
            if let Some(b) = d
                .pointer_mut(&format!("/users/{site}"))
                .and_then(|x| x.as_object_mut())
            {
                b.insert("accounts".into(), json!({}));
                b.remove("active");
            }
        });
}
pub fn cred_user(st: &AppState, site: &str) -> String {
    cred_active(st, site)
}
pub async fn credentials_get(State(st): State<AppState>, id: Extension<Identity>) -> Json<Value> {
    let id = id.0;
    let u = cred_user(&st, &id.site_user);
    env(json!({"has_saved":!u.is_empty(),"username":u}))
}
pub async fn credentials_del(State(st): State<AppState>, id: Extension<Identity>) -> Json<Value> {
    let id = id.0;
    if !id.site_user.is_empty() {
        cred_clear(&st, &id.site_user)
    }
    env(json!({"status":"success"}))
}

pub async fn config_post(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Json(body): Json<Value>,
) -> Response {
    if id.site_user.is_empty() {
        return (
            StatusCode::UNAUTHORIZED,
            Json(errst(1014, "Aura login required")),
        )
            .into_response();
    }
    let u = s(body.get("username"));
    let p = s(body.get("password"));
    if u.is_empty() || p.is_empty() {
        return fail(1002, "Missing username or password").into_response();
    }
    match st.jm.login(&u, &p).await {
        Ok((raw, ck)) => {
            st.store.write_cookies(&id.user, &ck);
            jm_profile_store(&st, &id.user, &raw);
            let save = body
                .get("save_password")
                .and_then(|x| x.as_bool())
                .unwrap_or(false)
                || body
                    .get("auto_login")
                    .and_then(|x| x.as_bool())
                    .unwrap_or(false);
            if save {
                cred_set(&st, &id.site_user, &u, &p)
            };
            Json(json!({"status":"success","message":"Login successful and configuration updated","st":1001,"msg":"","raw":raw})).into_response()
        }
        Err(_) => (
            StatusCode::UNAUTHORIZED,
            Json(errst(
                1002,
                "Login failed. Please check your username and password.",
            )),
        )
            .into_response(),
    }
}
pub async fn session_relogin(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Json(body): Json<Value>,
) -> Json<Value> {
    if id.site_user.is_empty() {
        return fail(1014, "Aura login required");
    }
    let (mut u, mut p) = (s(body.get("username")), s(body.get("password")));
    if u.is_empty() || p.is_empty() {
        let x = cred_get(&st, &id.site_user);
        if u.is_empty() {
            u = x.0
        }
        if p.is_empty() {
            p = x.1
        }
    }
    if u.is_empty() || p.is_empty() {
        return fail(1002, "Missing username or password");
    }
    match st.jm.login(&u, &p).await {
        Ok((raw, ck)) => {
            st.store.write_cookies(&id.user, &ck);
            jm_profile_store(&st, &id.user, &raw);
            env(json!({"status":"success","raw":raw}))
        }
        Err(_) => fail(1014, "Relogin failed"),
    }
}
pub async fn v2_auth_login(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path(src): Path<String>,
    Json(body): Json<Value>,
) -> Json<Value> {
    let u = s(body.get("username"));
    let p = s(body.get("password"));
    if u.is_empty() || p.is_empty() {
        return fail(1002, "Missing username or password");
    }
    if src == "bika" {
        if id.site_user.is_empty() {
            return fail(1014, "请先登录站点账号");
        }
        match st.bika.sign_in(&u, &p).await {
            Ok(t) => {
                bika_cred_set(&st, &id.site_user, &u, &p, &t);
                return env(json!({"ok":true,"username":u}));
            }
            Err(e) => return fail(1002, &e),
        }
    }
    if src == "copy" {
        if id.site_user.is_empty() {
            return fail(1014, "请先登录站点账号");
        }
        match st.copy.login(&u, &p).await {
            Ok(v) => {
                let token = s(v.get("token"));
                copy_cred_set(&st, &id.site_user, &u, &p, &token);
                return env(json!({
                    "ok":true,
                    "username":u,
                    "nickname":v.get("nickname").cloned().unwrap_or(Value::Null),
                    "avatar_url":v.get("avatar").cloned().unwrap_or(Value::Null),
                }));
            }
            Err(e) => return fail(1002, &e),
        }
    }
    match st.jm.login(&u, &p).await {
        Ok((raw, ck)) => {
            st.store.write_cookies(&id.user, &ck);
            jm_profile_store(&st, &id.user, &raw);
            if !id.site_user.is_empty() {
                cred_set(&st, &id.site_user, &u, &p)
            }
            env(raw)
        }
        Err(e) => fail(1002, &e),
    }
}
pub async fn v2_auth_logout(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path(src): Path<String>,
) -> Json<Value> {
    if src == "bika" && !id.site_user.is_empty() {
        bika_cred_clear(&st, &id.site_user);
    } else if src == "copy" && !id.site_user.is_empty() {
        copy_cred_clear(&st, &id.site_user);
    } else {
        st.store.write_cookies(&id.user, &HashMap::new());
        if !id.site_user.is_empty() {
            cred_clear(&st, &id.site_user)
        }
    }
    env(json!({"ok":true}))
}
pub async fn v2_profile(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path(src): Path<String>,
) -> Json<Value> {
    if src == "bika" {
        let tok = bika_user_token(&st, &id).await;
        if tok.is_empty() {
            return fail(1002, "请先登录哔咔账号");
        }
        match st
            .bika
            .request(reqwest::Method::GET, "/users/profile", vec![], None, &tok)
            .await
        {
            Ok(d) => {
                let u = d.get("user").cloned().unwrap_or(d);
                let av = u.get("avatar").cloned().unwrap_or(json!({}));
                let rawav = bika_img_kind(&s(av.get("fileServer")), &s(av.get("path")), "creator");
                let avatar_url = if rawav.is_empty() {
                    Value::Null
                } else {
                    json!(format!(
                        "/api/image-proxy.jpg?url={}",
                        url::form_urlencoded::byte_serialize(rawav.as_bytes()).collect::<String>()
                    ))
                };
                return env(
                    json!({"source":"bika","username":u.get("email").cloned(),"nickname":u.get("name").cloned(),"avatar_url":avatar_url,"signature":u.get("slogan").cloned(),"raw":u}),
                );
            }
            Err(e) => return fail(1002, &e),
        }
    }
    if src == "copy" {
        let tok = copy_user_token(&st, &id).await;
        if tok.is_empty() {
            return fail(1002, "请先登录拷贝漫画账号");
        }
        let mut info = st.copy.member_info(&tok).await;
        if let Err(e) = &info {
            if copy_auth_expired(e) {
                let fresh = copy_relogin(&st, &id).await;
                if !fresh.is_empty() {
                    info = st.copy.member_info(&fresh).await;
                }
            }
        }
        match info {
            Ok(v) => {
                return env(json!({
                    "source":"copy",
                    "username":v.get("username").cloned().unwrap_or(Value::Null),
                    "nickname":v.get("nickname").cloned().or(v.get("username").cloned()).unwrap_or(Value::Null),
                    "avatar_url":v.get("avatar").cloned().unwrap_or(Value::Null),
                    "signature":null,
                    "raw":v,
                }));
            }
            Err(e) => return fail(1002, &e),
        }
    }
    let u = cred_user(&st, &id.site_user);
    let raw = jm_profile_raw(&st, &id.user);
    let nick = s(raw.get("fname").or(raw.get("username")));
    env(
        json!({"source":"jm","username":u,"nickname":if nick.is_empty(){Value::Null}else{json!(nick)},"avatar_url":null,"signature":null,"raw":raw}),
    )
}
pub async fn v2_checkin(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path(src): Path<String>,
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
                "/users/punch-in",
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
    let uid = jm_user_id(&st, &id.user);
    if uid.is_empty() {
        return fail(1002, "Missing user_id, please login again");
    }
    match jm_data(
        &st,
        &id,
        "/daily",
        vec![("user_id".into(), uid.clone())],
        false,
    )
    .await
    {
        Ok(d) => {
            let daily = find_daily_id(&d);
            if daily.is_empty() {
                return fail(1002, "Unable to get daily_id");
            }
            match jm_post_data(
                &st,
                &id,
                "/daily_chk",
                vec![("user_id".into(), uid), ("daily_id".into(), daily)],
            )
            .await
            {
                Ok(x) => env(x),
                Err(e) => fail(1002, &e),
            }
        }
        Err(e) => fail(1002, &e),
    }
}

pub(super) fn jm_profile_store(st: &AppState, identity: &str, raw: &Value) {
    let mut uid = s(raw.get("uid").or(raw.get("user_id")).or(raw.get("id")));
    if uid.is_empty() {
        for k in ["user", "userinfo", "profile", "member"] {
            if let Some(sub) = raw.get(k) {
                uid = s(sub.get("uid").or(sub.get("user_id")).or(sub.get("id")));
                if !uid.is_empty() {
                    break;
                }
            }
        }
    }
    st.store
        .update("jm.json", json!({"v":1,"users":{}}), true, |d| {
            if !d.is_object() {
                *d = json!({"v":1,"users":{}})
            }
            let root = d.as_object_mut().unwrap();
            if !root.contains_key("users") {
                root.insert("users".into(), json!({}));
            }
            let users = root.get_mut("users").unwrap().as_object_mut().unwrap();
            if !users.contains_key(identity) {
                users.insert(identity.into(), json!({}));
            }
            let b = users.get_mut(identity).unwrap().as_object_mut().unwrap();
            b.insert("profile".into(), raw.clone());
            if !uid.is_empty() {
                b.insert("user_id".into(), json!(uid));
            }
        });
}
fn jm_legacy_identity(st: &AppState, identity: &str) -> String {
    if identity.contains("#jm#") || identity.starts_with("g:") {
        return String::new();
    }
    let active = cred_active(st, identity);
    if active.is_empty() {
        String::new()
    } else {
        format!("{identity}#jm#{active}")
    }
}
pub(super) fn jm_store_field(st: &AppState, identity: &str, field: &str) -> Value {
    let doc = st.store.doc("jm.json");
    if let Some(v) = doc.pointer(&format!("/users/{identity}/{field}")) {
        return v.clone();
    }
    let legacy = jm_legacy_identity(st, identity);
    if !legacy.is_empty() {
        if let Some(v) = doc.pointer(&format!("/users/{legacy}/{field}")) {
            return v.clone();
        }
    }
    Value::Null
}

fn jm_user_id(st: &AppState, identity: &str) -> String {
    s(Some(&jm_store_field(st, identity, "user_id")))
}
fn jm_profile_raw(st: &AppState, identity: &str) -> Value {
    let v = jm_store_field(st, identity, "profile");
    if v.is_object() {
        v
    } else {
        json!({})
    }
}
fn find_daily_id(v: &Value) -> String {
    for k in ["daily_id", "id"] {
        let x = s(v.get(k));
        if !x.is_empty() {
            return x;
        }
    }
    for k in ["list", "daily_list", "data"] {
        if let Some(first) = arr(v.get(k)).first() {
            for kk in ["daily_id", "id"] {
                let x = s(first.get(kk));
                if !x.is_empty() {
                    return x;
                }
            }
        }
    }
    String::new()
}

static BIKA_REG_TASKS: once_cell::sync::Lazy<dashmap::DashMap<String, Value>> =
    once_cell::sync::Lazy::new(|| dashmap::DashMap::new());
fn bika_birthday() -> String {
    use chrono::Datelike;
    let d = chrono::Utc::now().date_naive();
    let year = d.year() - 20;
    chrono::NaiveDate::from_ymd_opt(year, d.month(), d.day())
        .or_else(|| chrono::NaiveDate::from_ymd_opt(year, 2, 28))
        .map(|x| x.format("%Y-%m-%d").to_string())
        .unwrap_or_else(|| "2000-01-01".into())
}
fn rand_alnum(n: usize) -> String {
    const A: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    let mut b = vec![0u8; n];
    rand::rng().fill_bytes(&mut b);
    b.iter()
        .map(|x| A[(*x as usize) % A.len()] as char)
        .collect()
}
fn bika_reg_fields() -> (String, String, String, Value) {
    let base = rand_alnum(7);
    let day = chrono::Utc::now().format("%Y%m%d").to_string();
    let email = format!("{base}{day}u");
    let password = format!("{base}{day}p");
    let name = format!("web{base}{day}");
    let body = json!({"name":name,"email":email,"password":password,"question1":rand_alnum(6),"answer1":rand_alnum(9),"question2":rand_alnum(6),"answer2":rand_alnum(9),"question3":rand_alnum(7),"answer3":rand_alnum(8),"birthday":bika_birthday(),"gender":"bot"});
    (email, name, password, body)
}
fn bika_reg_update(id: &str, f: impl FnOnce(&mut serde_json::Map<String, Value>)) {
    if let Some(mut x) = BIKA_REG_TASKS.get_mut(id) {
        if let Some(m) = x.as_object_mut() {
            f(m);
            m.insert("updated".into(), json!(now()));
        }
    }
}
async fn bika_register_run(st: AppState, id: String, owner: String) {
    let mut last = "哔咔注册失败（上游可能限流），请稍后重试".to_string();
    for attempt in 1..=4 {
        if attempt > 1 {
            bika_reg_update(&id, |m| {
                m.insert("step".into(), json!("上游限流，正在重试…"));
                m.insert("attempt".into(), json!(attempt));
            });
            tokio::time::sleep(std::time::Duration::from_millis(1500 * attempt as u64)).await;
        }
        let (email, name, password, body) = bika_reg_fields();
        bika_reg_update(&id, |m| {
            m.insert("step".into(), json!("正在创建哔咔账号…"));
            m.insert("attempt".into(), json!(attempt));
        });
        if let Err(e) = st
            .bika
            .request(
                reqwest::Method::POST,
                "/auth/register",
                vec![],
                Some(body),
                "",
            )
            .await
        {
            last = e;
            continue;
        }
        bika_reg_update(&id, |m| {
            m.insert("step".into(), json!("正在登录新账号…"));
        });
        let Ok(token) = st.bika.sign_in(&email, &password).await else {
            continue;
        };
        bika_reg_update(&id, |m| {
            m.insert("step".into(), json!("正在绑定到当前账号…"));
        });
        bika_cred_set(&st, &owner, &email, &password, &token);
        bika_reg_update(&id, |m| {
            m.insert("state".into(), json!("done"));
            m.insert("step".into(), json!("已完成绑定"));
            m.insert("account".into(), json!(email));
            m.insert("name".into(), json!(name));
        });
        return;
    }
    bika_reg_update(&id, |m| {
        m.insert("state".into(), json!("error"));
        m.insert("step".into(), json!(""));
        m.insert("error".into(), json!(last));
    });
}
static COPY_REG_TASKS: once_cell::sync::Lazy<dashmap::DashMap<String, Value>> =
    once_cell::sync::Lazy::new(dashmap::DashMap::new);

const COPY_REG_SPACING_SECS: i64 = 15 * 60;
const COPY_REG_UPSTREAM_COOLDOWN_SECS: i64 = 60 * 60;

fn copy_reg_reserve_slot(st: &AppState) -> i64 {
    st.store.update(
        "copy_register_state.json",
        json!({"next_slot":0}),
        false,
        |d| {
            let t = now();
            let cur = i(d.get("next_slot"));
            let slot = cur.max(t);
            if let Some(m) = d.as_object_mut() {
                m.insert("next_slot".into(), json!(slot + COPY_REG_SPACING_SECS));
            }
            slot
        },
    )
}

fn copy_reg_upstream_limited(msg: &str) -> bool {
    msg.contains("注冊賬號過多") || msg.contains("注册账号过多")
}

fn copy_reg_note_upstream_limited(st: &AppState) {
    st.store.update(
        "copy_register_state.json",
        json!({"next_slot":0}),
        false,
        |d| {
            let until = now() + COPY_REG_UPSTREAM_COOLDOWN_SECS;
            if i(d.get("next_slot")) < until {
                if let Some(m) = d.as_object_mut() {
                    m.insert("next_slot".into(), json!(until));
                }
            }
        },
    );
}

fn copy_reg_update(id: &str, f: impl FnOnce(&mut serde_json::Map<String, Value>)) {
    if let Some(mut x) = COPY_REG_TASKS.get_mut(id) {
        if let Some(m) = x.as_object_mut() {
            f(m);
            m.insert("updated".into(), json!(now()));
        }
    }
}

async fn copy_register_run(st: AppState, id: String, owner: String) {
    let mut last = "拷贝漫画注册失败（上游可能限流），请稍后重试".to_string();
    // 上游按服务器出口 IP 全局限量（实测约每小时数个）；这里把全站注册请求串行稀疏化，
    // 避免高峰期瞬间打满上游配额。低频功能，持久状态只有一个 next_slot 数字。
    let slot = copy_reg_reserve_slot(&st);
    let wait_secs = slot - now();
    if wait_secs > 0 {
        copy_reg_update(&id, |m| {
            m.insert(
                "step".into(),
                json!(format!("上游注册冷却中，预计还需约 {} 分钟…", (wait_secs + 59) / 60)),
            );
        });
        tokio::time::sleep(std::time::Duration::from_secs(wait_secs as u64)).await;
    }
    for attempt in 1..=3 {
        if attempt > 1 {
            copy_reg_update(&id, |m| {
                m.insert("step".into(), json!("正在重试…"));
                m.insert("attempt".into(), json!(attempt));
            });
            tokio::time::sleep(std::time::Duration::from_millis(1200 * attempt as u64)).await;
        }
        let username = format!("aura{}", rand_alnum(8));
        let password = format!("a1{}z9", rand_alnum(12));
        copy_reg_update(&id, |m| {
            m.insert("step".into(), json!("正在创建拷贝漫画账号…"));
            m.insert("attempt".into(), json!(attempt));
        });
        if let Err(e) = st.copy.register(&username, &password).await {
            last = e;
            if copy_reg_upstream_limited(&last) {
                copy_reg_note_upstream_limited(&st);
                break;
            }
            // 风控/参数错误立刻停止；只有极罕见的用户名碰撞才值得换一个新用户名重试。
            let collision = last.contains("id已被佔用") || last.contains("id已被占用");
            if crate::copy::anti_piracy(&last) || !collision {
                break;
            }
            continue;
        }
        copy_reg_update(&id, |m| {
            m.insert("step".into(), json!("正在登录新账号…"));
        });
        match st.copy.login(&username, &password).await {
            Ok(v) => {
                let token = s(v.get("token"));
                if token.is_empty() {
                    last = "拷贝漫画注册成功，但登录未返回 token".into();
                    break;
                }
                copy_reg_update(&id, |m| {
                    m.insert("step".into(), json!("正在绑定到当前账号…"));
                });
                copy_cred_set(&st, &owner, &username, &password, &token);
                copy_reg_update(&id, |m| {
                    m.insert("state".into(), json!("done"));
                    m.insert("step".into(), json!("已完成绑定"));
                    m.insert("account".into(), json!(username));
                });
                return;
            }
            Err(e) => {
                // 不继续注册第二个账号，避免登录阶段抖动时在上游留下孤儿账号。
                last = format!("拷贝漫画注册成功，但登录失败：{e}");
                break;
            }
        }
    }
    if copy_reg_upstream_limited(&last) {
        last = "拷贝漫画上游当前注册人数已满，系统已自动冷却，请稍后重试".into();
    } else if crate::copy::anti_piracy(&last) {
        last = "拷贝漫画上游暂时限制服务器注册，请稍后重试或手动绑定已有账号".into();
    }
    copy_reg_update(&id, |m| {
        m.insert("state".into(), json!("error"));
        m.insert("step".into(), json!(""));
        m.insert("error".into(), json!(last));
    });
}

pub async fn v2_register(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path(src): Path<String>,
    _body: Option<Json<Value>>,
) -> Json<Value> {
    if src == "copy" {
        if id.site_user.is_empty() {
            return fail(1014, "请先登录站点账号");
        }
        for x in COPY_REG_TASKS.iter() {
            if s(x.get("owner")) == id.site_user && s(x.get("state")) == "running" {
                let mut v = x.clone();
                if let Some(m) = v.as_object_mut() {
                    m.remove("owner");
                    m.remove("updated");
                }
                return env(v);
            }
        }
        let (existing, _, _) = copy_cred_login(&st, &id.site_user);
        if !existing.is_empty() {
            return env(json!({"state":"done","step":"已完成绑定","account":existing}));
        }
        let tid = rand_alnum(16);
        let task = json!({"task_id":tid,"state":"running","step":"正在创建拷贝漫画账号…","attempt":1,"max_attempts":3,"owner":id.site_user,"updated":now()});
        COPY_REG_TASKS.insert(tid.clone(), task.clone());
        let st2 = st.clone();
        let owner = id.site_user.clone();
        tokio::spawn(async move { copy_register_run(st2, tid.clone(), owner).await });
        let mut v = task;
        if let Some(m) = v.as_object_mut() {
            m.remove("owner");
            m.remove("updated");
        }
        return env(v);
    }
    if src != "bika" {
        return fail(1002, "JM register not supported in app API");
    }
    if id.site_user.is_empty() {
        return fail(1014, "请先登录站点账号");
    }
    for x in BIKA_REG_TASKS.iter() {
        if s(x.get("owner")) == id.site_user && s(x.get("state")) == "running" {
            let mut v = x.clone();
            if let Some(m) = v.as_object_mut() {
                m.remove("owner");
                m.remove("updated");
            }
            return env(v);
        }
    }
    bika_migrate_legacy(&st, &id.site_user);
    let (existing, _, _) = bika_cred_login(&st, &id.site_user);
    if !existing.is_empty() {
        return env(json!({"state":"done","step":"已完成绑定","account":existing}));
    }
    let tid = rand_alnum(16);
    let task = json!({"task_id":tid,"state":"running","step":"正在创建哔咔账号…","attempt":1,"max_attempts":4,"owner":id.site_user,"updated":now()});
    BIKA_REG_TASKS.insert(tid.clone(), task.clone());
    let st2 = st.clone();
    let owner = id.site_user.clone();
    tokio::spawn(async move { bika_register_run(st2, tid.clone(), owner).await });
    let mut v = task;
    if let Some(m) = v.as_object_mut() {
        m.remove("owner");
        m.remove("updated");
    }
    env(v)
}
pub async fn v2_register_status(
    State(_): State<AppState>,
    Extension(id): Extension<Identity>,
    Path((src, tid)): Path<(String, String)>,
) -> Json<Value> {
    if src == "copy" {
        if id.site_user.is_empty() {
            return fail(1014, "请先登录站点账号");
        }
        let Some(x) = COPY_REG_TASKS.get(&tid) else {
            return fail(1002, "注册任务不存在或已过期");
        };
        if s(x.get("owner")) != id.site_user {
            return fail(1002, "注册任务不存在或已过期");
        }
        let mut v = x.clone();
        if let Some(m) = v.as_object_mut() {
            m.remove("owner");
            m.remove("updated");
        }
        return env(v);
    }
    if src != "bika" {
        return fail(1002, "Not supported source");
    }
    if id.site_user.is_empty() {
        return fail(1014, "请先登录站点账号");
    }
    let Some(x) = BIKA_REG_TASKS.get(&tid) else {
        return fail(1002, "注册任务不存在或已过期");
    };
    if s(x.get("owner")) != id.site_user {
        return fail(1002, "注册任务不存在或已过期");
    }
    let mut v = x.clone();
    if let Some(m) = v.as_object_mut() {
        m.remove("owner");
        m.remove("updated");
    }
    env(v)
}
pub async fn v2_profile_update(State(_): State<AppState>, Path(_src): Path<String>) -> Json<Value> {
    fail(1002, "Not supported")
}

pub async fn v2_password(State(_): State<AppState>, Path(_src): Path<String>) -> Json<Value> {
    fail(1002, "Not supported")
}
pub async fn v2_avatar(State(_): State<AppState>, Path(_src): Path<String>) -> Json<Value> {
    fail(1002, "Not supported")
}
