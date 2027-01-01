use super::*;
use axum::extract::ConnectInfo;
use sha2::{Digest, Sha256};
use std::net::SocketAddr;
use tokio::io::{AsyncReadExt, AsyncSeekExt};

fn client_error(status: StatusCode, code: &str, message: &str) -> Response {
    let st = match status {
        StatusCode::UNAUTHORIZED => 1014,
        StatusCode::TOO_MANY_REQUESTS => 1006,
        StatusCode::NOT_FOUND => 1004,
        StatusCode::CONFLICT => 1009,
        StatusCode::BAD_REQUEST => 1002,
        _ => 1002,
    };
    (
        status,
        Json(json!({"st":st,"error":{"code":code,"message":message}})),
    )
        .into_response()
}

fn unix_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}
fn client_ms(v: i64) -> i64 {
    if v.abs() < 1_000_000_000_000 {
        v * 1000
    } else {
        v
    }
}
fn refresh_hash(token: &str) -> String {
    general_purpose::URL_SAFE_NO_PAD.encode(Sha256::digest(token.as_bytes()))
}
pub(crate) fn clean_device(v: Option<&Value>) -> Value {
    let d = v.cloned().unwrap_or(json!({}));
    json!({
        "deviceId": s(d.get("deviceId")).chars().take(80).collect::<String>(),
        "platform": s(d.get("platform")).chars().take(40).collect::<String>(),
        "model": s(d.get("model")).chars().take(80).collect::<String>(),
        "appVersion": s(d.get("appVersion")).chars().take(40).collect::<String>(),
    })
}
pub(crate) fn issue_refresh(
    st: &AppState,
    user: &str,
    device: Value,
    scope: &str,
) -> (String, i64) {
    let token = random_b64(48);
    let hash = refresh_hash(&token);
    let exp = now() + 30 * 86400;
    st.store.update(
        "client_tokens.json",
        json!({"v":1,"tokens":{}}),
        true,
        |d| {
            if !d.is_object() {
                *d = json!({"v":1,"tokens":{}})
            }
            let root = d.as_object_mut().unwrap();
            if !root.contains_key("tokens") {
                root.insert("tokens".into(), json!({}));
            }
            let cutoff = now();
            if let Some(tokens) = root.get_mut("tokens").and_then(|x| x.as_object_mut()) {
                tokens.retain(|_, r| i(r.get("exp")) > cutoff);
                let mut rec = json!({"u":user,"exp":exp,"device":device,"created_at":now()});
                if !scope.is_empty() {
                    rec.as_object_mut()
                        .unwrap()
                        .insert("scope".into(), json!(scope));
                }
                tokens.insert(hash.clone(), rec);
            }
        },
    );
    (token, exp)
}
pub(crate) fn client_user_info(st: &AppState, user: &str) -> Value {
    let (is_admin, created_at) = st.store.read_doc("site_users.json", |users| {
        let x = site_user(users, user);
        (
            x.and_then(|v| v.get("is_admin"))
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            x.map(|v| i(v.get("created_at"))).unwrap_or(0),
        )
    });
    json!({"username":user,"isAdmin":is_admin,"createdAt":created_at})
}
fn auth_tokens_response(st: &AppState, user: &str, device: Value) -> Json<Value> {
    let access = create_session(&st.store, user);
    let (refresh, refresh_exp) = issue_refresh(st, user, device, "");
    env(json!({
        "accessToken":access,
        "refreshToken":refresh,
        "expiresIn":604800,
        "refreshExpiresAt":refresh_exp,
        "user":client_user_info(st,user),
    }))
}

pub async fn client_manifest(State(_st): State<AppState>, h: HeaderMap) -> Response {
    let key = "client:manifest";
    if let Some(r) = packed_lookup(key, &h) {
        return r;
    }
    packed_json(
        key.into(),
        5,
        &h,
        json!({
            "server":"jm-aura",
            "serverVersion":env!("CARGO_PKG_VERSION"),
            "apiVersion":1,
            "minClientVersion":"0.1.0",
            "officialClient":true,
            "time":now(),
            "sources":["jm","bika","copy"],
            "features":{
                "community":true,"polls":true,"novels":true,"comments":true,"favorites":true,
                "checkin":true,"serverDownloads":true,"sync":true,"mcp":true,
                "mcpWrite":matches!(std::env::var("JM_AURA_MCP_WRITE").unwrap_or_default().as_str(),"1"|"true"|"on"|"yes"),
                "afdian":true,"copyPilot":true,"telemetry":false,
            },
            "auth":{"bearer":true,"refreshToken":true,"oauth":true,"appOAuth":true,"credentialsDelivery":true},
            "limits":{"batchSyncMaxItems":200,"downloadMaxConcurrentTasks":3},
            "ai":{"toolSpecVersion":1,"execution":"mcp","endpoint":"/api/mcp"},
        }),
    )
}

pub async fn client_login(
    State(st): State<AppState>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    static LOGIN_RATE: once_cell::sync::Lazy<dashmap::DashMap<String, Vec<i64>>> =
        once_cell::sync::Lazy::new(dashmap::DashMap::new);
    let ip = headers
        .get("x-forwarded-for")
        .and_then(|x| x.to_str().ok())
        .and_then(|x| x.split(',').next())
        .map(str::trim)
        .filter(|x| !x.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| addr.ip().to_string());
    let cutoff = now() - 60;
    if LOGIN_RATE.len() >= 4096 {
        LOGIN_RATE.clear();
    }
    let mut hits = LOGIN_RATE.entry(format!("client-login:{ip}")).or_default();
    hits.retain(|x| *x > cutoff);
    if hits.len() >= 10 {
        return client_error(
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limited",
            "登录尝试过快",
        );
    }
    hits.push(now());
    drop(hits);

    let u = norm_user(&s(body.get("username")));
    let pw = s(body.get("password"));
    if u.is_empty() || pw.is_empty() {
        return client_error(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "用户名和密码不能为空",
        );
    }
    match st.jm.login(&u, &pw).await {
        Err(e) => client_error(
            StatusCode::UNAUTHORIZED,
            "upstream_failed",
            &format!("JM 登录失败：{e}"),
        ),
        Ok((raw, captured)) => {
            let salt = random_b64(16);
            let sb = general_purpose::STANDARD
                .decode(&salt)
                .unwrap_or_else(|_| salt.as_bytes().to_vec());
            let h = hash_pw_async(pw.clone(), sb.clone()).await;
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
            cred_set(&st, &u, &u, &pw);
            st.store.write_cookies(&u, &captured);
            migrate_legacy_cookies(&st, &u);
            jm_profile_store(&st, &u, &raw);
            auth_tokens_response(&st, &u, clean_device(body.get("device"))).into_response()
        }
    }
}

pub async fn client_refresh(State(st): State<AppState>, Json(body): Json<Value>) -> Response {
    let token = s(body.get("refreshToken"));
    if token.len() < 20 {
        return client_error(
            StatusCode::UNAUTHORIZED,
            "invalid_request",
            "refreshToken 无效",
        );
    }
    let old_hash = refresh_hash(&token);
    let rec = st.store.read_doc("client_tokens.json", |d| {
        d.pointer(&format!("/tokens/{old_hash}")).cloned()
    });
    let Some(rec) = rec else {
        return client_error(
            StatusCode::UNAUTHORIZED,
            "token_expired",
            "refresh token 不存在或已撤销",
        );
    };
    if rec
        .get("rotated")
        .and_then(|x| x.as_bool())
        .unwrap_or(false)
    {
        // 旧 refresh token 重放：按旋转链撤销后继 token，避免移动端 token 泄漏后被静默续期。
        if let Some(next_hash) = rec.get("replaced_by").and_then(|x| x.as_str()) {
            let next_hash = next_hash.to_string();
            st.store.update(
                "client_tokens.json",
                json!({"v":1,"tokens":{}}),
                true,
                |d| {
                    if let Some(tokens) = d.get_mut("tokens").and_then(|x| x.as_object_mut()) {
                        tokens.remove(&next_hash);
                    }
                },
            );
        }
        return client_error(
            StatusCode::UNAUTHORIZED,
            "token_expired",
            "refresh token 已被轮换",
        );
    }
    if i(rec.get("exp")) <= now() {
        return client_error(
            StatusCode::UNAUTHORIZED,
            "token_expired",
            "refresh token 已过期",
        );
    }
    let user = s(rec.get("u"));
    if user.is_empty() {
        return client_error(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "refresh token 用户无效",
        );
    }
    let device = rec.get("device").cloned().unwrap_or(json!({}));
    let scope = s(rec.get("scope"));
    let new_token = random_b64(48);
    let new_hash = refresh_hash(&new_token);
    let exp = now() + 30 * 86400;
    st.store.update(
        "client_tokens.json",
        json!({"v":1,"tokens":{}}),
        true,
        |d| {
            if let Some(tokens) = d.get_mut("tokens").and_then(|x| x.as_object_mut()) {
                if let Some(old) = tokens.get_mut(&old_hash).and_then(|x| x.as_object_mut()) {
                    old.insert("rotated".into(), json!(true));
                    old.insert("replaced_by".into(), json!(new_hash.clone()));
                    old.insert("exp".into(), json!(now() + 7 * 86400));
                }
                let mut rec = json!({"u":user,"exp":exp,"device":device,"created_at":now()});
                if !scope.is_empty() {
                    rec.as_object_mut()
                        .unwrap()
                        .insert("scope".into(), json!(scope.clone()));
                }
                tokens.insert(new_hash.clone(), rec);
            }
        },
    );
    let access = create_session_scoped(&st.store, &user, &scope);
    env(json!({
        "accessToken":access,
        "refreshToken":new_token,
        "expiresIn":604800,
        "refreshExpiresAt":exp,
        "user":client_user_info(&st,&user),
    }))
    .into_response()
}

pub async fn client_logout(
    State(st): State<AppState>,
    headers: HeaderMap,
    body: Option<Json<Value>>,
) -> Response {
    if let Some(tok) = headers
        .get(header::AUTHORIZATION)
        .and_then(|x| x.to_str().ok())
        .and_then(|x| x.strip_prefix("Bearer "))
    {
        delete_session(&st.store, tok);
    }
    if let Some(Json(b)) = body {
        let refresh = s(b.get("refreshToken"));
        if !refresh.is_empty() {
            let hash = refresh_hash(&refresh);
            st.store.update(
                "client_tokens.json",
                json!({"v":1,"tokens":{}}),
                true,
                |d| {
                    if let Some(tokens) = d.get_mut("tokens").and_then(|x| x.as_object_mut()) {
                        tokens.remove(&hash);
                    }
                },
            );
        }
    }
    env(json!({"ok":true})).into_response()
}

pub async fn client_me(State(st): State<AppState>, Extension(id): Extension<Identity>) -> Response {
    if id.site_user.is_empty() {
        return client_error(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "未登录或 token 已过期",
        );
    }
    env(json!({"user":client_user_info(&st,&id.site_user)})).into_response()
}

fn bearer_token(headers: &HeaderMap) -> String {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|x| x.to_str().ok())
        .and_then(|x| x.strip_prefix("Bearer "))
        .unwrap_or("")
        .trim()
        .to_string()
}

/// 官方 App 授权后拉取服务器已绑定的上游凭据。
/// 只允许 scope=app 的 OAuth access token 调用；密码不在日志或缓存中出现。
pub async fn client_auth_credentials(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    headers: HeaderMap,
) -> Response {
    if id.site_user.is_empty() {
        return client_error(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "未登录或 token 已过期",
        );
    }
    let tok = bearer_token(&headers);
    if tok.is_empty() {
        return client_error(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "缺少 Bearer token",
        );
    }
    let scope = st.store.read_doc("site_sessions.json", |d| {
        s(d.pointer(&format!("/{tok}/scope")))
    });
    if scope != "app" {
        return client_error(
            StatusCode::FORBIDDEN,
            "insufficient_scope",
            "该接口只允许官方 App OAuth 授权 token 调用",
        );
    }
    bika_migrate_legacy(&st, &id.site_user);
    let (jm_user, jm_pass) = cred_get(&st, &id.site_user);
    let (bika_user, bika_pass, _) = bika_cred_login(&st, &id.site_user);
    let (copy_user, copy_pass, _) = copy_cred_login(&st, &id.site_user);
    let mut out = json!({});
    if !jm_user.is_empty() && !jm_pass.is_empty() {
        out["jm"] = json!({"username":jm_user,"password":jm_pass});
    }
    if !bika_user.is_empty() && !bika_pass.is_empty() {
        out["bika"] = json!({"username":bika_user,"password":bika_pass});
    }
    if !copy_user.is_empty() && !copy_pass.is_empty() {
        out["copy"] = json!({"username":copy_user,"password":copy_pass});
    }
    let mut resp = env(out).into_response();
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp.headers_mut()
        .insert(header::PRAGMA, HeaderValue::from_static("no-cache"));
    resp
}

fn mask_name(x: &str) -> String {
    let mut chars = x.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    if x.contains('@') {
        let mut parts = x.split('@');
        let name = parts.next().unwrap_or("");
        let domain = parts.next().unwrap_or("");
        return format!("{}***@{}", name.chars().next().unwrap_or('*'), domain);
    }
    format!("{}***", first)
}
fn upstream_status(linked: bool, username: String, capabilities: &[&str]) -> Value {
    json!({
        "status":if linked{"linked"}else{"unlinked"},
        "username":if linked{mask_name(&username)}else{String::new()},
        "capabilities":capabilities,
        "accountRequired":true,
    })
}
pub async fn client_upstream_accounts(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
) -> Response {
    if id.site_user.is_empty() {
        return client_error(StatusCode::UNAUTHORIZED, "unauthorized", "未登录");
    }
    let jm_user = cred_user(&st, &id.site_user);
    bika_migrate_legacy(&st, &id.site_user);
    let (bika_user, _, bika_tok) = bika_cred_login(&st, &id.site_user);
    let (copy_user, _, copy_tok) = copy_cred_login(&st, &id.site_user);
    env(json!({
        "jm":upstream_status(!jm_user.is_empty(),jm_user,&["favorites","comments","checkin","favoriteFolders"]),
        "bika":{
            "status":if bika_user.is_empty(){"unlinked"}else if bika_tok.is_empty(){"expired"}else{"linked"},
            "username":if bika_user.is_empty(){String::new()}else{mask_name(&bika_user)},
            "capabilities":["favorites","comments","checkin"],
            "accountRequired":true,
            "expiredReason":if !bika_user.is_empty()&&bika_tok.is_empty(){"missing_token"}else{""},
        },
        "copy":{
            "status":if copy_user.is_empty(){"unlinked"}else if copy_tok.is_empty(){"expired"}else{"linked"},
            "username":if copy_user.is_empty(){String::new()}else{mask_name(&copy_user)},
            "capabilities":["favorites","commentsRead"],
            "accountRequired":true,
            "expiredReason":if !copy_user.is_empty()&&copy_tok.is_empty(){"missing_token"}else{""},
        },
    }))
    .into_response()
}

pub async fn client_upstream_bind(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path(src): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    if id.site_user.is_empty() {
        return client_error(StatusCode::UNAUTHORIZED, "unauthorized", "未登录");
    }
    if src == "jm" {
        return client_error(
            StatusCode::BAD_REQUEST,
            "feature_disabled",
            "JM 上游身份随 Aura 登录自动绑定，不需要单独绑定",
        );
    }
    if src == "copy" {
        let username = s(body.get("username"));
        let password = s(body.get("password"));
        if username.is_empty() || password.is_empty() {
            return client_error(
                StatusCode::BAD_REQUEST,
                "invalid_request",
                "拷贝漫画用户名和密码不能为空",
            );
        }
        return match st.copy.login(&username, &password).await {
            Ok(v) => {
                let token = s(v.get("token"));
                copy_cred_set(&st, &id.site_user, &username, &password, &token);
                env(json!({"ok":true,"source":"copy","status":"linked","username":mask_name(&username)})).into_response()
            }
            Err(e) => client_error(StatusCode::BAD_GATEWAY, "upstream_failed", &e),
        };
    }
    if src != "bika" {
        return client_error(StatusCode::NOT_FOUND, "not_found", "未知上游源");
    }
    let email = s(body.get("username"));
    let password = s(body.get("password"));
    if email.is_empty() || password.is_empty() {
        return client_error(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "哔咔用户名和密码不能为空",
        );
    }
    match st.bika.sign_in(&email, &password).await {
        Ok(token) => {
            bika_cred_set(&st, &id.site_user, &email, &password, &token);
            env(json!({"ok":true,"source":"bika","status":"linked","username":mask_name(&email)}))
                .into_response()
        }
        Err(e) => client_error(StatusCode::BAD_GATEWAY, "upstream_failed", &e),
    }
}

pub async fn client_upstream_delete(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path(src): Path<String>,
) -> Response {
    if id.site_user.is_empty() {
        return client_error(StatusCode::UNAUTHORIZED, "unauthorized", "未登录");
    }
    if src == "bika" {
        bika_cred_clear(&st, &id.site_user);
        return env(json!({"ok":true,"source":"bika","status":"unlinked"})).into_response();
    }
    if src == "jm" {
        return client_error(
            StatusCode::BAD_REQUEST,
            "feature_disabled",
            "JM 上游身份是 Aura 登录身份本身，不能单独解绑",
        );
    }
    if src == "copy" {
        copy_cred_clear(&st, &id.site_user);
        return env(json!({"ok":true,"source":"copy","status":"unlinked"})).into_response();
    }
    client_error(StatusCode::NOT_FOUND, "not_found", "未知上游源")
}

fn task_type(t: &Value) -> &'static str {
    if !s(t.get("novel_id")).is_empty() {
        if s(t.get("format")) == "epub" {
            "novel_epub"
        } else {
            "novel_txt"
        }
    } else {
        "comic_zip"
    }
}
fn normalized_task_status(t: &Value) -> &'static str {
    match s(t.get("status")).as_str() {
        "downloading" | "zipping" | "running" => "running",
        "completed" => "completed",
        "failed" => "failed",
        "cancelled" => "cancelled",
        _ => "queued",
    }
}
fn client_task(t: &Value) -> Value {
    let zip = s(t.get("zip_path"));
    let file_size = if zip.is_empty() {
        0
    } else {
        std::fs::metadata(&zip).map(|x| x.len()).unwrap_or(0)
    };
    let status = normalized_task_status(t);
    let progress = if status == "completed" {
        1.0
    } else {
        (f(t.get("percent")) / 100.0).clamp(0.0, 1.0)
    };
    let message = s(t.get("message"));
    json!({
        "id":s(t.get("task_id")),
        "source":s(t.get("source")),
        "type":task_type(t),
        "status":status,
        "stage":s(t.get("stage")),
        "progress":progress,
        "title":if s(t.get("album_title")).is_empty(){s(t.get("novel_title"))}else{s(t.get("album_title"))},
        "comicId":s(t.get("album_id")),
        "novelId":s(t.get("novel_id")),
        "createdAt":i(t.get("created_at")),
        "updatedAt":i(t.get("updated_at")),
        "expiresAt":0,
        "fileSize":file_size,
        "error":if status=="failed"||status=="cancelled"{json!(message)}else{Value::Null},
        "queuePosition":i(t.get("queue_position")),
    })
}
fn require_user(id: &Identity) -> Result<String, Response> {
    if id.site_user.is_empty() {
        Err(client_error(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "未登录",
        ))
    } else {
        Ok(id.site_user.clone())
    }
}

pub async fn client_download_tasks(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let owner = match require_user(&id) {
        Ok(x) => x,
        Err(r) => return r,
    };
    let status_filter = qv(&q, "status", "all");
    let type_filter = qv(&q, "type", "all");
    let page = qi(&q, "page", 1).max(1);
    let size = qi(&q, "size", 20).clamp(1, 100);
    let mut rows = st
        .dl
        .tasks
        .iter()
        .filter(|x| x.get("owner").and_then(|v| v.as_str()) == Some(owner.as_str()))
        .map(|x| x.clone())
        .collect::<Vec<_>>();
    rows.sort_by_key(|x| -i(x.get("created_at")));
    rows.retain(|x| {
        (status_filter == "all"
            || normalized_task_status(x) == status_filter
            || s(x.get("status")) == status_filter)
            && (type_filter == "all" || task_type(x) == type_filter)
    });
    let total = rows.len() as i64;
    let start = ((page - 1) * size).max(0) as usize;
    let items = rows
        .into_iter()
        .skip(start)
        .take(size as usize)
        .map(|x| client_task(&x))
        .collect::<Vec<_>>();
    env(json!({"items":items,"page":page,"size":size,"total":total})).into_response()
}

pub async fn client_download_task_get(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path(tid): Path<String>,
) -> Response {
    let owner = match require_user(&id) {
        Ok(x) => x,
        Err(r) => return r,
    };
    match st.dl.snapshot(&tid, &owner) {
        Some(t) => env(client_task(&t)).into_response(),
        None => client_error(StatusCode::NOT_FOUND, "not_found", "下载任务不存在"),
    }
}

pub async fn client_download_task_delete(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path(tid): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let owner = match require_user(&id) {
        Ok(x) => x,
        Err(r) => return r,
    };
    let Some(t) = st.dl.snapshot(&tid, &owner) else {
        return client_error(StatusCode::NOT_FOUND, "not_found", "下载任务不存在");
    };
    let active = matches!(normalized_task_status(&t), "queued" | "running");
    if active {
        let cancelled = st.dl.cancel(&tid);
        st.dl.persist(&st.store);
        return env(json!({"deleted":false,"cancelled":cancelled,"fileDeleted":false}))
            .into_response();
    }
    let delete_file = qv(&q, "delete_file", "1") != "0";
    let zip = s(t.get("zip_path"));
    let file_deleted = delete_file && !zip.is_empty() && std::fs::remove_file(&zip).is_ok();
    st.dl.tasks.remove(&tid);
    st.dl.persist(&st.store);
    env(json!({"deleted":true,"cancelled":false,"fileDeleted":file_deleted})).into_response()
}

fn parse_range_header(value: &str, len: u64) -> Result<(u64, u64), ()> {
    let Some(spec) = value.strip_prefix("bytes=") else {
        return Err(());
    };
    if spec.contains(',') {
        return Err(());
    }
    let Some((a, b)) = spec.split_once('-') else {
        return Err(());
    };
    if a.is_empty() {
        let suffix = b.parse::<u64>().map_err(|_| ())?;
        if suffix == 0 {
            return Err(());
        }
        let n = suffix.min(len);
        return Ok((len - n, n));
    }
    let start = a.parse::<u64>().map_err(|_| ())?;
    if start >= len {
        return Err(());
    }
    let end = if b.is_empty() {
        len - 1
    } else {
        b.parse::<u64>().map_err(|_| ())?
    };
    if end < start {
        return Err(());
    }
    let end = end.min(len - 1);
    Ok((start, end - start + 1))
}

pub async fn client_download_file(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path(tid): Path<String>,
    headers: HeaderMap,
) -> Response {
    let owner = match require_user(&id) {
        Ok(x) => x,
        Err(r) => return r,
    };
    let Some(t) = st.dl.snapshot(&tid, &owner) else {
        return client_error(StatusCode::NOT_FOUND, "not_found", "文件不可用");
    };
    if normalized_task_status(&t) != "completed" {
        return client_error(StatusCode::NOT_FOUND, "not_found", "文件尚未完成");
    }
    let zp = s(t.get("zip_path"));
    let mut f = match tokio::fs::File::open(&zp).await {
        Ok(f) => f,
        Err(_) => return client_error(StatusCode::NOT_FOUND, "not_found", "文件不存在或已清理"),
    };
    let meta = match f.metadata().await {
        Ok(x) => x,
        Err(_) => return client_error(StatusCode::NOT_FOUND, "not_found", "文件状态读取失败"),
    };
    let len = meta.len();
    if len == 0 {
        return client_error(StatusCode::NOT_FOUND, "not_found", "文件为空");
    }
    let range = headers
        .get(header::RANGE)
        .and_then(|x| x.to_str().ok())
        .map(|x| parse_range_header(x, len));
    let (status, start, part_len) = match range {
        None => (StatusCode::OK, 0, len),
        Some(Ok(x)) => (StatusCode::PARTIAL_CONTENT, x.0, x.1),
        Some(Err(_)) => {
            let mut r = client_error(
                StatusCode::RANGE_NOT_SATISFIABLE,
                "invalid_request",
                "Range 不合法",
            );
            if let Ok(v) = HeaderValue::from_str(&format!("bytes */{len}")) {
                r.headers_mut().insert(header::CONTENT_RANGE, v);
            }
            return r;
        }
    };
    if start > 0 {
        if f.seek(std::io::SeekFrom::Start(start)).await.is_err() {
            return client_error(
                StatusCode::RANGE_NOT_SATISFIABLE,
                "invalid_request",
                "Range 不合法",
            );
        }
    }
    let stream = tokio_util::io::ReaderStream::new(f.take(part_len));
    let mut r = Response::new(Body::from_stream(stream));
    *r.status_mut() = status;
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
    if let Ok(v) = HeaderValue::from_str(content_type) {
        r.headers_mut().insert(header::CONTENT_TYPE, v);
    }
    if let Ok(v) = HeaderValue::from_str(&part_len.to_string()) {
        r.headers_mut().insert(header::CONTENT_LENGTH, v);
    }
    r.headers_mut()
        .insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    if status == StatusCode::PARTIAL_CONTENT {
        if let Ok(v) =
            HeaderValue::from_str(&format!("bytes {}-{}/{}", start, start + part_len - 1, len))
        {
            r.headers_mut().insert(header::CONTENT_RANGE, v);
        }
    }
    let mtime = meta
        .modified()
        .ok()
        .and_then(|x| x.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|x| x.as_secs())
        .unwrap_or(0);
    if let Ok(v) = HeaderValue::from_str(&format!("\"{}-{}\"", len, mtime)) {
        r.headers_mut().insert(header::ETAG, v);
    }
    if mtime > 0 {
        if let Some(dt) = chrono::DateTime::from_timestamp(mtime as i64, 0) {
            if let Ok(v) =
                HeaderValue::from_str(&dt.format("%a, %d %b %Y %H:%M:%S GMT").to_string())
            {
                r.headers_mut().insert(header::LAST_MODIFIED, v);
            }
        }
    }
    if let Some(name) = std::path::Path::new(&zp)
        .file_name()
        .and_then(|x| x.to_str())
    {
        if let Ok(v) = HeaderValue::from_str(&content_disposition_attachment(name)) {
            r.headers_mut().insert(header::CONTENT_DISPOSITION, v);
        }
    }
    r
}

fn history_item_out(source: String, comic: String, r: &Value) -> Value {
    let ms = i(r.get("timestamp"));
    json!({
        "source":source,
        "comicId":comic,
        "chapterId":s(r.get("photo_id")),
        "chapterTitle":s(r.get("title")),
        "comicTitle":s(r.get("album_title")),
        "pageIndex":i(r.get("page_index")).max(0),
        "progress":f(r.get("scroll_pct")).clamp(0.0,1.0),
        "updatedAt":ms/1000,
        "type":if s(r.get("type")).is_empty(){"comic".into()}else{s(r.get("type"))},
        "lang":s(r.get("lang")),
    })
}
pub async fn client_sync_history_get(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let owner = match require_user(&id) {
        Ok(x) => x,
        Err(r) => return r,
    };
    let since = client_ms(qi(&q, "since", 0));
    let d = super::library::aura_user_doc(&st, &owner);
    let h = d
        .get("history")
        .and_then(|x| x.as_object())
        .cloned()
        .unwrap_or_default();
    let items = super::library::merged_history_rows(h)
        .into_iter()
        .filter(|(_, _, r)| i(r.get("timestamp")) >= since)
        .map(|(src, comic, r)| history_item_out(src, comic, &r))
        .collect::<Vec<_>>();
    env(json!({"items":items,"serverTime":now()})).into_response()
}

pub async fn client_sync_history_batch(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Json(body): Json<Value>,
) -> Response {
    let owner = match require_user(&id) {
        Ok(x) => x,
        Err(r) => return r,
    };
    let items = arr(body.get("items"));
    if items.is_empty() || items.len() > 200 {
        return client_error(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "items 数量必须为 1–200",
        );
    }
    let file = super::library::aura_prepare(&st, &owner);
    let results = st.store.update(&file, json!({}), false, |d| {
        if !d.is_object() {
            *d = json!({})
        }
        let b = d.as_object_mut().unwrap();
        if !b.contains_key("history") {
            b.insert("history".into(), json!({}));
        }
        let h = b.get_mut("history").unwrap().as_object_mut().unwrap();
        let mut out = vec![];
        for item in items.iter().take(200) {
            let mutation = s(item.get("clientMutationId"));
            let src = super::library::history_source(&s(item.get("source")));
            let comic = s(item.get("comicId"));
            let comic = if comic.is_empty() { s(item.get("comic_id")) } else { comic };
            let chapter = s(item.get("chapterId"));
            let chapter = if chapter.is_empty() { s(item.get("chapter_id")) } else { chapter };
            let deleted = item.get("deleted").and_then(|x| x.as_bool()).unwrap_or(false);
            if deleted {
                out.push(json!({"clientMutationId":mutation,"accepted":false,"error":{"code":"invalid_request","message":"第一版暂不支持 deleted tombstone"}}));
                continue;
            }
            if comic.is_empty() || chapter.is_empty() {
                out.push(json!({"clientMutationId":mutation,"accepted":false,"error":{"code":"invalid_request","message":"comicId/chapterId 不能为空"}}));
                continue;
            }
            let key = super::library::canonical_history_key(&src, &comic);
            let legacy_key = if src == "jm" { comic.clone() } else { String::new() };
            let existing = h.get(&key).cloned().or_else(|| h.get(&legacy_key).cloned()).unwrap_or(json!({}));
            let incoming_ms = client_ms(i(item.get("updatedAt")).max(i(item.get("updated_at"))));
            let server_ms = unix_ms();
            let final_ms = if incoming_ms > 0 { incoming_ms } else { server_ms };
            if final_ms < i(existing.get("timestamp")) {
                out.push(json!({"clientMutationId":mutation,"accepted":false,"conflict":true,"serverUpdatedAt":i(existing.get("timestamp"))/1000,"error":{"code":"conflict","message":"服务端已有更新记录"}}));
                continue;
            }
            let mut rec = existing;
            if !rec.is_object() {
                rec = json!({})
            }
            let m = rec.as_object_mut().unwrap();
            m.insert("type".into(), json!("comic"));
            m.insert("source".into(), json!(src));
            let comic_title = s(item.get("comicTitle"));
            if !comic_title.is_empty() {
                m.insert("album_title".into(), json!(comic_title));
            }
            m.insert("photo_id".into(), json!(chapter));
            let chapter_title = s(item.get("chapterTitle"));
            if !chapter_title.is_empty() {
                m.insert("title".into(), json!(chapter_title));
            }
            m.insert("page_index".into(), json!(i(item.get("pageIndex")).max(0)));
            m.insert("scroll_pct".into(), json!(f(item.get("progress")).clamp(0.0, 1.0)));
            m.insert("timestamp".into(), json!(final_ms));
            h.insert(key, rec);
            out.push(json!({"clientMutationId":mutation,"accepted":true,"serverUpdatedAt":final_ms/1000}));
        }
        out
    });
    env(json!({"results":results,"serverTime":now()})).into_response()
}

fn settings_payload(v: &Value) -> (Value, i64, i64) {
    let obj = v.as_object().cloned().unwrap_or_default();
    let ms = i(v.get("updated_at"));
    let revision = i(v.get("revision"));
    let mut settings = obj;
    settings.remove("updated_at");
    settings.remove("revision");
    (Value::Object(settings), ms / 1000, revision)
}
pub async fn client_reader_settings_get(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
) -> Response {
    let owner = match require_user(&id) {
        Ok(x) => x,
        Err(r) => return r,
    };
    let root = super::library::aura_user_doc(&st, &owner);
    let raw = root.get("reader_settings").cloned().unwrap_or(json!({}));
    let (settings, updated, mut revision) = settings_payload(&raw);
    if revision == 0 {
        revision = i(root.get("reader_settings_revision"));
    }
    if revision == 0 {
        revision = 1;
    }
    env(json!({"settings":settings,"updatedAt":updated,"revision":revision})).into_response()
}
pub async fn client_reader_settings_put(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Json(body): Json<Value>,
) -> Response {
    let owner = match require_user(&id) {
        Ok(x) => x,
        Err(r) => return r,
    };
    let input = if body.get("settings").is_some() {
        body.get("settings").cloned().unwrap_or(json!({}))
    } else {
        body.clone()
    };
    let base_revision = i(body.get("baseRevision"));
    let file = super::library::aura_prepare(&st, &owner);
    let result = st.store.update(&file, json!({}), false, |d| {
        if !d.is_object() {
            *d = json!({})
        }
        let b = d.as_object_mut().unwrap();
        let old = b.get("reader_settings").cloned().unwrap_or(json!({}));
        let mut m = old.as_object().cloned().unwrap_or_default();
        let mut revision = i(b.get("reader_settings_revision"));
        if revision == 0 {
            revision = i(old.get("revision"));
        }
        if revision == 0 {
            revision = 1;
        }
        if base_revision > 0 && revision > 0 && base_revision != revision {
            return Err((revision, i(old.get("updated_at")) / 1000));
        }
        let mut changed = false;
        for (k, lo, hi) in [
            ("width", 20, 100),
            ("gap", 0, 50),
            ("initial", 1, 12),
            ("batch", 1, 6),
            ("keep_pages", 1, 4),
        ] {
            if let Some(x) = input.get(k) {
                m.insert(k.into(), json!(i(Some(x)).clamp(lo, hi)));
                changed = true;
            }
        }
        if !changed {
            return Err((revision, i(old.get("updated_at")) / 1000));
        }
        let ms = unix_ms();
        revision += 1;
        m.insert("updated_at".into(), json!(ms));
        m.insert("revision".into(), json!(revision));
        b.insert("reader_settings".into(), Value::Object(m.clone()));
        b.insert("reader_settings_revision".into(), json!(revision));
        Ok((m, ms / 1000, revision))
    });
    match result {
        Ok((m, updated, revision)) => {
            let (settings, _, _) = settings_payload(&Value::Object(m));
            env(json!({"settings":settings,"updatedAt":updated,"revision":revision}))
                .into_response()
        }
        Err((revision, updated)) => client_error(
            StatusCode::CONFLICT,
            "conflict",
            &format!("阅读器设置版本冲突，当前 revision={revision}, updatedAt={updated}"),
        ),
    }
}

pub async fn client_ai_tools(State(_st): State<AppState>, h: HeaderMap) -> Response {
    let key = "client:ai-tools";
    if let Some(r) = packed_lookup(key, &h) {
        return r;
    }
    packed_json(
        key.into(),
        3600,
        &h,
        json!({
            "toolSpecVersion":1,
            "execution":"mcp",
            "endpoint":"/api/mcp",
            "tools":crate::api::mcp_client_tool_projection(),
        }),
    )
}
