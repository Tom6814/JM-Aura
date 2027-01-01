use super::*;

pub async fn oauth_metadata(State(_): State<AppState>, req: Request<Body>) -> Json<Value> {
    let base = public_base(req.headers());
    Json(
        json!({"issuer":base,"authorization_endpoint":format!("{base}/api/mcp/oauth/authorize"),"token_endpoint":format!("{base}/api/mcp/oauth/token"),"registration_endpoint":format!("{base}/api/mcp/oauth/register"),"response_types_supported":["code"],"grant_types_supported":["authorization_code","client_credentials"],"code_challenge_methods_supported":["S256","plain"],"token_endpoint_auth_methods_supported":["client_secret_post","client_secret_basic","none"],"authorization_response_iss_parameter_supported":true,"require_pkce_for_public_clients":true,"client_id_metadata_document_supported":false,"scopes_supported":["mcp","app"],"service_documentation":format!("{base}/mcp")}),
    )
}
pub async fn oauth_resource(State(_): State<AppState>, req: Request<Body>) -> Json<Value> {
    let base = public_base(req.headers());
    Json(
        json!({"resource":format!("{base}/api/mcp"),"authorization_servers":[base.clone()],"bearer_methods_supported":["header"],"resource_documentation":format!("{base}/mcp")}),
    )
}
pub async fn oauth_register(headers: HeaderMap, Json(body): Json<Value>) -> Response {
    let same_host = headers
        .get(header::HOST)
        .and_then(|x| x.to_str().ok())
        .unwrap_or("")
        .split(':')
        .next()
        .unwrap_or("");
    let redirects = arr(body.get("redirect_uris"))
        .iter()
        .map(|x| s(Some(x)))
        .filter(|u| redirect_allowed(u, same_host))
        .collect::<Vec<_>>();
    (
        StatusCode::CREATED,
        Json(json!({"client_id":random_b64(18),"client_id_issued_at":now(),"token_endpoint_auth_method":"none","grant_types":["authorization_code"],"response_types":["code"],"redirect_uris":redirects})),
    )
        .into_response()
}
pub async fn oauth_authorize(
    Extension(id): Extension<Identity>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let qs = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(q.iter().map(|(a, b)| (a.as_str(), b.as_str())))
        .finish();
    // next 必须指向 SPA 的授权页而不是这个 API 端点：登录页用 React Router 的 navigate()
    // 回原处，那是纯前端跳转、不会打到服务器；如果 next 是 /api/... 就会被 SPA 路由兜底
    // 成首页，授权流程断裂（端到端测试实测复现）。SPA 授权页自己有未登录→登录页的闭环。
    let target = if id.site_user.is_empty() {
        format!(
            "/login?next={}",
            url::form_urlencoded::byte_serialize(format!("/oauth/authorize?{qs}").as_bytes())
                .collect::<String>()
        )
    } else {
        format!("/oauth/authorize?{qs}")
    };
    let mut r = StatusCode::FOUND.into_response();
    r.headers_mut()
        .insert(header::LOCATION, HeaderValue::from_str(&target).unwrap());
    r.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}
const APP_OAUTH_CLIENT_ID: &str = "auraapp-official";
const APP_OAUTH_REDIRECT: &str = "auraapp://oauth/callback";

fn scope_has(scope: &str, want: &str) -> bool {
    scope.split_whitespace().any(|x| x == want)
}

fn valid_app_oauth_client(client_id: &str, redirect: &str) -> bool {
    client_id == APP_OAUTH_CLIENT_ID && redirect == APP_OAUTH_REDIRECT
}

fn redirect_allowed(u: &str, same_host: &str) -> bool {
    // 官方 Android App 是公开客户端；只放行这一个精确自定义 scheme 回调，不开放任意 scheme。
    if u == APP_OAUTH_REDIRECT {
        return true;
    }
    let Ok(x) = url::Url::parse(u) else {
        return false;
    };
    let host = x
        .host_str()
        .unwrap_or("")
        .trim_end_matches('.')
        .to_lowercase();
    if host.is_empty() {
        return false;
    }
    let loopback = host == "localhost" || host == "::1" || host.starts_with("127.");
    if x.scheme() != "https" && !(x.scheme() == "http" && loopback) {
        return false;
    }
    if !same_host.is_empty() && host == same_host.trim_end_matches('.').to_lowercase() {
        return true;
    }
    let mut allowed = vec![
        "oauth-redirect.googleusercontent.com",
        "claude.ai",
        "claude.com",
        "anthropic.com",
        "chatgpt.com",
        "chat.openai.com",
        "openai.com",
        "localhost",
        "127.0.0.1",
        "::1",
    ]
    .into_iter()
    .map(str::to_string)
    .collect::<Vec<_>>();
    if let Ok(extra) = std::env::var("JM_AURA_MCP_OAUTH_REDIRECT_HOSTS") {
        allowed.extend(
            extra
                .split(',')
                .map(|x| x.trim().to_lowercase())
                .filter(|x| !x.is_empty()),
        );
    }
    allowed
        .iter()
        .any(|suf| host == *suf || host.ends_with(&format!(".{suf}")))
}
pub async fn oauth_confirm(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if id.site_user.is_empty() {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({"detail":"请先登录站点账号"})),
        )
            .into_response();
    }
    if s(body.get("response_type")) != "code" {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"detail":"只支持 response_type=code"})),
        )
            .into_response();
    }
    let red = s(body.get("redirect_uri"));
    let same_host = headers
        .get(header::HOST)
        .and_then(|x| x.to_str().ok())
        .unwrap_or("")
        .split(':')
        .next()
        .unwrap_or("");
    if !redirect_allowed(&red, same_host) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"detail":"客户端传来的回调地址不在白名单内，为安全起见本站不会跳转。"})),
        )
            .into_response();
    }
    let scope = s(body.get("scope"));
    let app_scope = scope_has(&scope, "app");
    let client_id = s(body.get("client_id"));
    if (red == APP_OAUTH_REDIRECT || client_id == APP_OAUTH_CLIENT_ID)
        && !valid_app_oauth_client(&client_id, &red)
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"detail":"官方 App client_id 与回调地址必须精确匹配"})),
        )
            .into_response();
    }
    if app_scope && !valid_app_oauth_client(&client_id, &red) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"detail":"app scope 只允许官方 Aura App 客户端使用"})),
        )
            .into_response();
    }
    if app_scope
        && (s(body.get("code_challenge")).is_empty()
            || !s(body.get("code_challenge_method")).eq_ignore_ascii_case("s256"))
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"detail":"官方 App 授权必须使用 PKCE S256"})),
        )
            .into_response();
    }
    if mcp_sponsor_only() && !app_scope && !afdian_bound(&st, &id.site_user) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({"detail":"MCP 是爱发电赞助者专享：请先在「设置 → 爱发电赞助」里绑定赞助订单号。"})),
        )
            .into_response();
    }
    let code = st.store.issue_oauth_code(json!({
        "user": id.site_user,
        "challenge": s(body.get("code_challenge")),
        "method": if s(body.get("code_challenge_method")).eq_ignore_ascii_case("s256") { "S256" } else { "plain" },
        "redirect": red,
        "client_id": s(body.get("client_id")),
        "scope": scope,
        "exp": now()+600
    }));
    let sep = if red.contains('?') { "&" } else { "?" };
    let mut target = format!("{red}{sep}code={code}");
    let state = s(body.get("state"));
    if !state.is_empty() {
        target.push_str("&state=");
        target.push_str(&url::form_urlencoded::byte_serialize(state.as_bytes()).collect::<String>())
    }
    let base = public_base(&headers);
    target.push_str("&iss=");
    target.push_str(&url::form_urlencoded::byte_serialize(base.as_bytes()).collect::<String>());
    Json(json!({"redirect":target})).into_response()
}
fn oauth_token_error(status: StatusCode, code: &str, desc: &str) -> Response {
    let mut resp = (status, Json(json!({"error":code,"error_description":desc}))).into_response();
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp.headers_mut()
        .insert(header::PRAGMA, HeaderValue::from_static("no-cache"));
    resp
}
pub(super) async fn mcp_verify_aura_account(st: &AppState, user: &str, pass: &str) -> bool {
    let u = norm_user(user);
    if u.is_empty() || pass.is_empty() {
        return false;
    }
    let has_user = st
        .store
        .read_doc("site_users.json", |users| site_user(users, &u).is_some());
    if has_user {
        return verify_pw_async(&st.store, &u, pass).await;
    }
    let Ok((raw, captured)) = st.jm.login(&u, pass).await else {
        return false;
    };
    let salt = random_b64(16);
    let sb = general_purpose::STANDARD
        .decode(&salt)
        .unwrap_or_else(|_| salt.as_bytes().to_vec());
    let h = hash_pw_async(pass.to_string(), sb.clone()).await;
    st.store.update("site_users.json", json!({"v":1,"users":{}}), true, |d| {
        let users = site_users_map_mut(d);
        users.insert(
            u.clone(),
            json!({"salt_b64":general_purpose::STANDARD.encode(&sb),"hash_b64":general_purpose::STANDARD.encode(h),"is_admin":false,"created_at":now()}),
        );
    });
    migrate_op_yml_credentials(st, &u);
    cred_set(st, &u, &u, pass);
    st.store.write_cookies(&u, &captured);
    migrate_legacy_cookies(st, &u);
    jm_profile_store(st, &u, &raw);
    true
}
pub async fn oauth_token(
    State(st): State<AppState>,
    axum::extract::ConnectInfo(addr): axum::extract::ConnectInfo<std::net::SocketAddr>,
    req: Request<Body>,
) -> Response {
    let (parts, body) = req.into_parts();
    let ip = parts
        .headers
        .get("x-forwarded-for")
        .and_then(|x| x.to_str().ok())
        .and_then(|x| x.split(',').next())
        .map(str::trim)
        .filter(|x| !x.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| addr.ip().to_string());
    static OAUTH_TOKEN_RATE: once_cell::sync::Lazy<dashmap::DashMap<String, Vec<i64>>> =
        once_cell::sync::Lazy::new(dashmap::DashMap::new);
    if OAUTH_TOKEN_RATE.len() >= 4096 {
        OAUTH_TOKEN_RATE.clear();
    }
    let cutoff = now() - 60;
    let mut hits = OAUTH_TOKEN_RATE
        .entry(format!("oauth-token:{ip}"))
        .or_default();
    hits.retain(|x| *x > cutoff);
    if hits.len() >= 60 {
        let mut resp =
            oauth_token_error(StatusCode::TOO_MANY_REQUESTS, "slow_down", "请求过于频繁");
        resp.headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from_static("60"));
        return resp;
    }
    hits.push(now());
    drop(hits);

    let auth = parts
        .headers
        .get(header::AUTHORIZATION)
        .and_then(|x| x.to_str().ok())
        .map(str::to_string);
    let bytes = axum::body::to_bytes(body, 65536).await.unwrap_or_default();
    let txt = String::from_utf8_lossy(&bytes);
    let mut map: HashMap<String, String> = HashMap::new();
    if txt.trim_start().starts_with('{') {
        if let Ok(v) = serde_json::from_str::<Value>(&txt) {
            for (k, x) in obj(&v) {
                map.insert(k, s(Some(&x)));
            }
        }
    } else {
        for (k, v) in url::form_urlencoded::parse(txt.as_bytes()) {
            map.insert(k.into_owned(), v.into_owned());
        }
    }
    match map.get("grant_type").map(String::as_str).unwrap_or("") {
        "authorization_code" => {
            let code = map.get("code").cloned().unwrap_or_default();
            if code.is_empty() {
                return oauth_token_error(StatusCode::BAD_REQUEST, "invalid_request", "缺少 code");
            }
            let Some(rec) = st.store.take_oauth_code(&code) else {
                return oauth_token_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_grant",
                    "授权码无效或已被使用",
                );
            };
            if i(rec.get("exp")) < now() {
                return oauth_token_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_grant",
                    "授权码已过期，请重新授权",
                );
            }
            let client_id = map.get("client_id").cloned().unwrap_or_default();
            if !client_id.is_empty() && client_id != s(rec.get("client_id")) {
                return oauth_token_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_grant",
                    "client_id 与授权时不一致",
                );
            }
            let redirect = map.get("redirect_uri").cloned().unwrap_or_default();
            if !redirect.is_empty() && redirect != s(rec.get("redirect")) {
                return oauth_token_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_grant",
                    "redirect_uri 与授权时不一致",
                );
            }
            let scope = s(rec.get("scope"));
            let app_scope = scope_has(&scope, "app");
            let challenge = s(rec.get("challenge"));
            if app_scope && !s(rec.get("method")).eq_ignore_ascii_case("s256") {
                return oauth_token_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_grant",
                    "官方 App 授权必须使用 PKCE S256",
                );
            }
            if !challenge.is_empty() {
                let verifier = map.get("code_verifier").cloned().unwrap_or_default();
                let calc = if s(rec.get("method")).eq_ignore_ascii_case("s256") {
                    use sha2::Digest;
                    general_purpose::URL_SAFE_NO_PAD
                        .encode(sha2::Sha256::digest(verifier.as_bytes()))
                } else {
                    verifier
                };
                if calc != challenge {
                    return oauth_token_error(
                        StatusCode::BAD_REQUEST,
                        "invalid_grant",
                        "code_verifier 校验失败",
                    );
                }
            } else if mcp_require_auth() || app_scope {
                return oauth_token_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_request",
                    "缺少 code_challenge",
                );
            }
            let user = s(rec.get("user"));
            if mcp_sponsor_only() && !app_scope && !afdian_bound(&st, &user) {
                return oauth_token_error(
                    StatusCode::FORBIDDEN,
                    "access_denied",
                    "该账号不是爱发电赞助者：请先在站点「设置」里绑定赞助订单号",
                );
            }
            let mut resp = if app_scope {
                let access = create_session_scoped(&st.store, &user, "app");
                let (refresh, refresh_exp) = crate::api::client::issue_refresh(
                    &st,
                    &user,
                    crate::api::client::clean_device(None),
                    "app",
                );
                Json(json!({
                    "accessToken":access,
                    "refreshToken":refresh,
                    "expiresIn":604800,
                    "refreshExpiresAt":refresh_exp,
                    "user":crate::api::client::client_user_info(&st,&user),
                    "token_type":"Bearer",
                    "scope":"app",
                }))
                .into_response()
            } else {
                let token = create_session(&st.store, &user);
                Json(json!({"access_token":token,"token_type":"Bearer","expires_in":604800,"scope":"mcp"})).into_response()
            };
            resp.headers_mut()
                .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            resp.headers_mut()
                .insert(header::PRAGMA, HeaderValue::from_static("no-cache"));
            resp
        }
        "client_credentials" => {
            let mut client_id = String::new();
            let mut secret = String::new();
            if let Some(auth) = auth.as_deref().and_then(|x| x.strip_prefix("Basic ")) {
                if let Ok(raw) = general_purpose::STANDARD.decode(auth) {
                    if let Ok(txt) = String::from_utf8(raw) {
                        if let Some((u, p)) = txt.split_once(':') {
                            client_id = u.to_string();
                            secret = p.to_string();
                        }
                    }
                }
            }
            if client_id.is_empty() {
                client_id = map.get("client_id").cloned().unwrap_or_default();
                secret = map.get("client_secret").cloned().unwrap_or_default();
            }
            if !mcp_verify_aura_account(&st, &client_id, &secret).await {
                return oauth_token_error(
                    StatusCode::UNAUTHORIZED,
                    "invalid_client",
                    "账号或密码不正确",
                );
            }
            let user = norm_user(&client_id);
            if mcp_sponsor_only() && !afdian_bound(&st, &user) {
                return oauth_token_error(
                    StatusCode::FORBIDDEN,
                    "access_denied",
                    "该账号不是爱发电赞助者：请先在站点「设置」里绑定赞助订单号",
                );
            }
            let token = create_session(&st.store, &user);
            let mut resp = Json(json!({"access_token":token,"token_type":"Bearer","expires_in":604800,"scope":"mcp"})).into_response();
            resp.headers_mut()
                .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            resp.headers_mut()
                .insert(header::PRAGMA, HeaderValue::from_static("no-cache"));
            resp
        }
        _ => oauth_token_error(
            StatusCode::BAD_REQUEST,
            "unsupported_grant_type",
            "仅支持 authorization_code 与 client_credentials",
        ),
    }
}
