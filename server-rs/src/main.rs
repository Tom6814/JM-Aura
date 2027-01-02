mod admin;
mod bika;
mod copy;
mod download;
mod img;
mod jm;
mod polls;
mod s2t;
mod state;
mod stats;
mod util;
use mimalloc::MiMalloc;
#[global_allocator]
static GLOBAL: MiMalloc = MiMalloc;

mod api;
use admin::{
    admin_honeypot, admin_honeypot_login, content_block, content_blocks, sw_content_delete,
    sw_content_list, sw_content_save, sw_login, sw_logout, sw_stats,
};
use api::*;
use axum::{
    middleware,
    routing::{any, delete, get, post, put},
    Router,
};
use std::sync::Arc;
use tower_http::compression::{
    predicate::{NotForContentType, Predicate, SizeAbove},
    CompressionLayer,
};

fn main() {
    // 线程数跟随实际 CPU；小规格 VPS 可通过 JM_AURA_WORKERS 显式压低。
    // 之前硬编码 2 是旧 2 核服务器的遗留限制，会直接浪费新机器的一半以上吞吐。
    let workers = std::env::var("JM_AURA_WORKERS")
        .ok()
        .and_then(|x| x.parse::<usize>().ok())
        .or_else(|| std::thread::available_parallelism().ok().map(|x| x.get()))
        .unwrap_or(2)
        .clamp(1, 32);
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(workers)
        .enable_all()
        .build()
        .expect("tokio runtime")
        .block_on(async_main());
}

async fn async_main() {
    // Immediately purge transient burst allocations so high-concurrency peaks do not
    // become permanent RSS on small production hosts. 15 = mi_option_purge_delay.
    let purge_delay = std::env::var("MIMALLOC_PURGE_DELAY")
        .ok()
        .and_then(|x| x.parse::<i64>().ok())
        .unwrap_or(0)
        .clamp(0, 60_000);
    unsafe { libmimalloc_sys::mi_option_set(15, purge_delay) };
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();
    let store = state::Store::new();
    let stats = stats::Stats::new(&store);
    let st = AppState {
        store: store.clone(),
        jm: jm::Jm::new(),
        bika: bika::Bika::new(),
        copy: copy::Copy::new(),
        img: img::Img::new(),
        dl: download::Dl::new(),
        online: Arc::new(dashmap::DashMap::new()),
        stats,
    };
    st.stats.spawn_persist(store.clone());
    st.jm.warmup().await;
    st.dl.restore(&st.store);
    st.dl.spawn_cleanup();
    {
        let online = st.online.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(std::time::Duration::from_secs(60));
            loop {
                tick.tick().await;
                let cutoff = util::now() - 1800;
                online.retain(|_, v| *v > cutoff);
            }
        });
    }
    let app = build_app(st.clone());
    let port = std::env::var("JM_AURA_PORT")
        .ok()
        .or(std::env::var("PORT").ok())
        .unwrap_or("8000".into())
        .parse::<u16>()
        .unwrap_or(8000);
    let raw_host = std::env::var("JM_AURA_HOST").unwrap_or_else(|_| "0.0.0.0".into());
    let ip = raw_host.trim().parse::<std::net::IpAddr>().unwrap_or_else(|_| {
        tracing::warn!(host = %raw_host, "JM_AURA_HOST is not an IP literal, falling back to 0.0.0.0");
        std::net::IpAddr::from([0, 0, 0, 0])
    });
    let addr = std::net::SocketAddr::new(ip, port);
    tracing::info!(%addr,"jmaura-rs listening");
    let listener = tokio::net::TcpListener::bind(addr).await.unwrap();
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await
    .unwrap();
    st.store.flush_dirty();
    st.dl.persist(&st.store);
}

pub fn build_app(st: AppState) -> Router {
    let compress_predicate = SizeAbove::new(256)
        .and(NotForContentType::GRPC)
        .and(NotForContentType::IMAGES)
        .and(NotForContentType::const_new("application/zip"))
        .and(NotForContentType::const_new("application/epub+zip"))
        .and(NotForContentType::const_new("application/octet-stream"))
        .and(NotForContentType::const_new("text/plain"));
    Router::new()
        .route("/api/site/login", post(site_login))
        .route("/api/site/me", get(site_me))
        .route("/api/site/logout", post(site_logout))
        .route("/api/site/online", get(site_online))
        .route("/api/config", get(config_get).post(config_post))
        .route("/api/session/relogin", post(session_relogin))
        .route(
            "/api/credentials",
            get(credentials_get).delete(credentials_del),
        )
        .route(
            "/api/mcp",
            post(mcp_rpc)
                .get(mcp_method_not_allowed)
                .delete(mcp_method_not_allowed)
                .put(mcp_method_not_allowed)
                .patch(mcp_method_not_allowed),
        )
        .route("/api/mcp/info", get(mcp_info))
        .route(
            "/.well-known/oauth-authorization-server",
            get(oauth_metadata),
        )
        .route(
            "/.well-known/oauth-authorization-server/api/mcp",
            get(oauth_metadata),
        )
        .route("/.well-known/oauth-protected-resource", get(oauth_resource))
        .route(
            "/.well-known/oauth-protected-resource/api/mcp",
            get(oauth_resource),
        )
        .route("/api/mcp/oauth/register", post(oauth_register))
        .route("/api/mcp/oauth/authorize", get(oauth_authorize))
        .route("/api/mcp/oauth/confirm", post(oauth_confirm))
        .route("/api/mcp/oauth/token", post(oauth_token))
        .route("/api/announcement", get(announcement))
        .route("/api/content", get(content_blocks))
        .route("/api/content/{key}", get(content_block))
        .route("/api/sliverwhale/session", post(sw_login).delete(sw_logout))
        .route("/api/sliverwhale/stats", get(sw_stats))
        .route(
            "/api/sliverwhale/content",
            get(sw_content_list).post(sw_content_save),
        )
        .route("/api/sliverwhale/content/{key}", delete(sw_content_delete))
        .route("/api/client/manifest", get(client_manifest))
        .route("/api/client/auth/login", post(client_login))
        .route("/api/client/auth/refresh", post(client_refresh))
        .route("/api/client/auth/logout", post(client_logout))
        .route("/api/client/auth/me", get(client_me))
        .route("/api/client/auth/credentials", get(client_auth_credentials))
        .route(
            "/api/client/upstream-accounts",
            get(client_upstream_accounts),
        )
        .route(
            "/api/client/upstream-accounts/{source}",
            post(client_upstream_bind).delete(client_upstream_delete),
        )
        .route("/api/client/downloads/tasks", get(client_download_tasks))
        .route(
            "/api/client/downloads/tasks/{task_id}",
            get(client_download_task_get).delete(client_download_task_delete),
        )
        .route(
            "/api/client/downloads/tasks/{task_id}/file",
            get(client_download_file),
        )
        .route("/api/client/sync/history", get(client_sync_history_get))
        .route(
            "/api/client/sync/history/batch",
            post(client_sync_history_batch),
        )
        .route(
            "/api/client/sync/reader-settings",
            get(client_reader_settings_get).put(client_reader_settings_put),
        )
        .route("/api/client/ai/tools", get(client_ai_tools))
        .route("/api/polls", get(polls::polls_list))
        .route("/api/polls/{id}", get(polls::poll_get))
        .route("/api/polls/{id}/mine", get(polls::poll_mine))
        .route(
            "/api/polls/{id}/vote",
            post(polls::poll_vote).delete(polls::poll_unvote),
        )
        .route(
            "/api/sliverwhale/polls",
            get(polls::sw_polls_list).post(polls::sw_polls_save),
        )
        .route(
            "/api/sliverwhale/polls/{id}",
            delete(polls::sw_polls_delete),
        )
        .route("/api/afdian/sponsors", get(afdian_sponsors))
        .route(
            "/api/afdian/binding",
            get(afdian_binding_get).post(afdian_binding_post),
        )
        .route("/api/recommend", get(recommend_list).post(recommend_create))
        .route("/api/recommend/{id}", delete(recommend_delete))
        .route("/api/recommend/{id}/like", post(recommend_like))
        .route(
            "/api/recommend/{id}/comments",
            get(recommend_comments).post(recommend_comment_create),
        )
        .route(
            "/api/recommend/comments/{id}",
            delete(recommend_comment_delete),
        )
        .route("/api/promote", get(api_promote))
        .route("/api/favorites", get(legacy_favorites))
        .route("/api/favorite_folder", post(legacy_favorite_folder))
        .route("/api/latest", get(api_latest))
        .route(
            "/api/aura/library/history",
            get(aura_history_get).post(aura_history_post),
        )
        .route(
            "/api/aura/reader/settings",
            get(reader_settings_get).put(reader_settings_put),
        )
        .route("/api/image-proxy", get(image_proxy))
        .route("/api/image-proxy.jpg", get(image_proxy))
        .route(
            "/api/chapter_image/{photo_id}/{image_name}",
            get(chapter_image),
        )
        .route("/api/v2/{source}/capabilities", get(v2_caps))
        .route("/api/v2/{source}/auth/login", post(v2_auth_login))
        .route("/api/v2/{source}/auth/register", post(v2_register))
        .route(
            "/api/v2/{source}/auth/register/{task_id}",
            get(v2_register_status),
        )
        .route("/api/v2/{source}/auth/logout", post(v2_auth_logout))
        .route(
            "/api/v2/{source}/user/profile",
            get(v2_profile).put(v2_profile_update),
        )
        .route("/api/v2/{source}/user/checkin", post(v2_checkin))
        .route("/api/v2/{source}/user/password", put(v2_password))
        .route("/api/v2/{source}/user/avatar", put(v2_avatar))
        .route("/api/v2/{source}/categories", get(v2_categories))
        .route("/api/v2/{source}/search", get(v2_search))
        .route("/api/v2/{source}/leaderboard", get(v2_leaderboard))
        .route("/api/v2/{source}/random", get(v2_random))
        .route("/api/v2/{source}/daily", get(v2_daily))
        .route(
            "/api/v2/{source}/also_viewed/{comic_id}",
            get(v2_also_viewed),
        )
        .route("/api/v2/{source}/novels", get(v2_novels))
        .route("/api/v2/{source}/novel/search", get(v2_novel_search))
        .route("/api/v2/{source}/novel/{novel_id}", get(v2_novel))
        .route(
            "/api/v2/{source}/novel_chapter/{chapter_id}",
            get(v2_novel_chapter),
        )
        .route("/api/v2/{source}/novel_favorites", get(v2_novel_favorites))
        .route(
            "/api/v2/{source}/novel/{novel_id}/like",
            post(v2_novel_like),
        )
        .route(
            "/api/v2/{source}/novel/{novel_id}/favorite",
            post(v2_novel_toggle_favorite),
        )
        .route(
            "/api/v2/{source}/novel/{novel_id}/favorite_folder",
            post(v2_novel_favorite_folder),
        )
        .route(
            "/api/v2/{source}/novel/{novel_id}/comments",
            get(v2_novel_comments).post(v2_novel_send_comment),
        )
        .route("/api/v2/{source}/download/tasks", post(dl_create))
        .route(
            "/api/v2/{source}/download/tasks/{task_id}",
            get(dl_get).delete(dl_cancel),
        )
        .route(
            "/api/v2/{source}/download/tasks/{task_id}/download",
            get(dl_file),
        )
        .route(
            "/api/v2/{source}/novel/export/tasks",
            post(novel_export_create),
        )
        .route(
            "/api/v2/{source}/novel/export/tasks/{task_id}",
            get(novel_export_get).delete(novel_export_cancel),
        )
        .route(
            "/api/v2/{source}/novel/export/tasks/{task_id}/download",
            get(novel_export_file),
        )
        .route("/api/v2/cache/stats", get(cache_stats))
        .route("/api/v2/cache/cleanup", post(cache_cleanup))
        .route("/api/v2/{source}/filter", get(filter_get).put(filter_put))
        .route("/api/v2/{source}/filter/block", post(filter_block))
        .route("/api/v2/{source}/favorites", get(v2_favorites))
        .route(
            "/api/v2/{source}/comic/{comic_id}/comments",
            get(v2_comments).post(v2_send_comment),
        )
        .route(
            "/api/v2/{source}/comment/{comment_id}/like",
            post(v2_like_comment),
        )
        .route(
            "/api/v2/{source}/comic/{comic_id}/favorite",
            get(v2_favorite_state).post(v2_toggle_favorite),
        )
        .route(
            "/api/v2/{source}/comic/{comic_id}/like",
            post(v2_like_comic),
        )
        .route("/api/v2/{source}/comic/{comic_id}", get(v2_comic))
        .route("/api/v2/{source}/chapter/{chapter_id}", get(v2_chapter))
        .route("/admin", any(admin_honeypot))
        .route("/admin/login", any(admin_honeypot_login))
        .fallback(spa)
        .layer(CompressionLayer::new().compress_when(compress_predicate))
        .layer(middleware::from_fn_with_state(st.clone(), identity_mw))
        .with_state(st)
}
async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{header, Request, StatusCode};
    use image::ImageEncoder;
    use serde_json::Value;
    use std::net::{IpAddr, SocketAddr};
    use tower::ServiceExt;

    fn test_state() -> (AppState, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("jmaura-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = state::Store::with_dir(dir.clone());
        let stats = stats::Stats::new(&store);
        let mut dl = download::Dl::new();
        dl.dir = Arc::new(dir.join("downloads"));
        std::fs::create_dir_all(dl.dir.as_ref()).unwrap();
        let st = AppState {
            store,
            jm: jm::Jm::new(),
            bika: bika::Bika::new(),
            copy: copy::Copy::new(),
            img: img::Img::new(),
            dl,
            online: Arc::new(dashmap::DashMap::new()),
            stats,
        };
        (st, dir)
    }

    #[test]
    fn ssrf_ip_classification() {
        for blocked in [
            "127.0.0.1",
            "10.0.0.1",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "0.0.0.0",
            "::1",
            "fc00::1",
            "fe80::1",
            "::ffff:127.0.0.1",
            "::ffff:10.0.0.1",
        ] {
            let ip: IpAddr = blocked.parse().unwrap();
            assert!(!img::is_public_ip(ip), "expected blocked: {blocked}");
        }
        for allowed in [
            "1.1.1.1",
            "8.8.8.8",
            "104.16.132.229",
            "2606:4700:4700::1111",
        ] {
            let ip: IpAddr = allowed.parse().unwrap();
            assert!(img::is_public_ip(ip), "expected allowed: {allowed}");
        }
    }

    #[tokio::test]
    async fn ssrf_url_validation_and_proxy_endpoint() {
        for bad in [
            "http://127.0.0.1:8000/api/site/online",
            "http://localhost/secret",
            "http://169.254.169.254/latest/meta-data/",
            "http://[::1]:8000/",
            "http://user:pass@1.1.1.1/a.jpg",
            "file:///etc/passwd",
            "http://metadata.google.internal/",
        ] {
            assert!(
                img::validate_public_url(bad).await.is_err(),
                "expected url rejected: {bad}"
            );
        }
        assert!(img::validate_public_url("https://1.1.1.1/cover.jpg")
            .await
            .is_ok());

        let (st, dir) = test_state();
        let app = build_app(st);
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/image-proxy?url=http://127.0.0.1:18080/api/site/online")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            resp.headers()
                .get(header::CACHE_CONTROL)
                .and_then(|v| v.to_str().ok()),
            Some("no-store")
        );
        assert!(resp.headers().get(header::SET_COOKIE).is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn chapter_domain_allowlist() {
        assert!(api::is_allowed_jm_image_domain("cdn-msp.jmapiproxy1.cc"));
        assert!(api::is_allowed_jm_image_domain(
            "cdn-msp3.jmapinodeudzn.net"
        ));
        assert!(!api::is_allowed_jm_image_domain("cdn.evil.com"));
        assert!(!api::is_allowed_jm_image_domain("cdn-msp.evil.com"));
        assert!(!api::is_allowed_jm_image_domain(
            "cdn-msp.jmapiproxy1.cc/foo"
        ));
        assert!(!api::is_allowed_jm_image_domain("127.0.0.1"));
    }

    #[tokio::test]
    async fn api_404_spa_br_csp_and_online_isolation() {
        let (st, dir) = test_state();
        let app = build_app(st.clone());

        // Unknown /api/* returns 404 JSON instead of 200 HTML
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/nonexistent_endpoint")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);

        // SPA subroute serves precompressed .br and CSP without form-action
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/comic/12345")
                    .header(header::ACCEPT_ENCODING, "br, gzip")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            resp.headers()
                .get(header::CONTENT_ENCODING)
                .and_then(|v| v.to_str().ok()),
            Some("br")
        );
        let csp = resp
            .headers()
            .get(header::CONTENT_SECURITY_POLICY)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        assert!(
            !csp.contains("form-action"),
            "CSP should not contain form-action"
        );

        // Cookieless static/image requests must not pollute st.online or emit Set-Cookie
        let before = st.online.len();
        for _ in 0..20 {
            let r = app
                .clone()
                .oneshot(
                    Request::builder()
                        .uri("/assets/missing-check.js")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert!(r.headers().get(header::SET_COOKIE).is_none());
        }
        assert_eq!(st.online.len(), before);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn poll_vote_mine_unvote_and_public_shape() {
        let (st, dir) = test_state();
        st.store.update(
            "polls.json",
            serde_json::json!({"v":1,"polls":{}}),
            true,
            |doc| {
                doc.as_object_mut().unwrap().insert(
                    "polls".into(),
                    serde_json::json!({
                        "test-poll": {
                            "id":"test-poll",
                            "title":"测试投票",
                            "description":"",
                            "options":[
                                {"id":"o1","text":"A"},
                                {"id":"o2","text":"B"}
                            ],
                            "multiple":false,
                            "max_choices":1,
                            "experimental":true,
                            "enabled":true,
                            "created_at":1,
                            "updated_at":1,
                            "ends_at":0,
                            "votes":{"o1":0,"o2":0},
                            "voters":{}
                        }
                    }),
                );
            },
        );
        let app = build_app(st);
        let cookie = "jm_aura_gid=polltestguest";

        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/polls/test-poll/vote")
                    .header(header::COOKIE, cookie)
                    .header(header::CONTENT_TYPE, "application/json")
                    .extension(axum::extract::ConnectInfo(SocketAddr::from((
                        [127, 0, 0, 1],
                        12345,
                    ))))
                    .body(Body::from(r#"{"option_ids":["o1"]}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), 64 * 1024)
            .await
            .unwrap();
        let v: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            v.pointer("/data/poll/options/0/votes")
                .and_then(|x| x.as_i64()),
            Some(1)
        );
        assert!(
            v.pointer("/data/poll/voters").is_none(),
            "public poll must not expose voter keys"
        );

        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/polls/test-poll/mine")
                    .header(header::COOKIE, cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let body = axum::body::to_bytes(resp.into_body(), 64 * 1024)
            .await
            .unwrap();
        let v: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            v.pointer("/data/vote/options/0").and_then(|x| x.as_str()),
            Some("o1")
        );

        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri("/api/polls/test-poll/vote")
                    .header(header::COOKIE, cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), 64 * 1024)
            .await
            .unwrap();
        let v: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            v.pointer("/data/poll/options/0/votes")
                .and_then(|x| x.as_i64()),
            Some(0)
        );

        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/sliverwhale/polls")
                    .extension(axum::extract::ConnectInfo(SocketAddr::from((
                        [127, 0, 0, 1],
                        12345,
                    ))))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn session_index_and_cache_cleanup_auth() {
        let (st, dir) = test_state();
        let app = build_app(st.clone());

        // Anonymous cache_cleanup -> 401
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v2/cache/cleanup?keep_days=0")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

        // Create session -> O(1) lookup -> authenticated cache_cleanup clamps keep_days to >=1 for non-admin
        let sid = state::create_session(&st.store, "alice");
        assert_eq!(state::session_user(&st.store, &sid), "alice");
        assert_eq!(
            state::session_user(&state::Store::with_dir(dir.clone()), &sid),
            "alice"
        );

        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v2/cache/cleanup?keep_days=0")
                    .header(header::COOKIE, format!("jm_aura_sid={sid}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), 1024 * 64)
            .await
            .unwrap();
        let v: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            v.pointer("/data/keep_days").and_then(|x| x.as_i64()),
            Some(1)
        );

        // Delete session -> immediately invalidated
        state::delete_session(&st.store, &sid);
        assert_eq!(state::session_user(&st.store, &sid), "");
        assert_eq!(
            state::session_user(&state::Store::with_dir(dir.clone()), &sid),
            ""
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn oauth_app_scope_and_credentials_delivery() {
        use base64::Engine as _;
        use sha2::Digest as _;
        let (st, dir) = test_state();
        api::cred_set(&st, "alice", "jm-user", "jm-pass");
        let app = build_app(st.clone());
        let web_sid = state::create_session(&st.store, "alice");
        let verifier = "test-verifier-01234567890123456789012345678901234567890";
        let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(sha2::Sha256::digest(verifier.as_bytes()));
        let confirm_body = serde_json::json!({
            "response_type":"code",
            "client_id":"auraapp-official",
            "redirect_uri":"auraapp://oauth/callback",
            "state":"st",
            "scope":"app",
            "code_challenge":challenge,
            "code_challenge_method":"S256",
        });
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/mcp/oauth/confirm")
                    .header(header::AUTHORIZATION, format!("Bearer {web_sid}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::HOST, "web2.jmco.cc")
                    .extension(axum::extract::ConnectInfo(SocketAddr::from((
                        [127, 0, 0, 1],
                        12345,
                    ))))
                    .body(Body::from(serde_json::to_vec(&confirm_body).unwrap()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), 64 * 1024)
            .await
            .unwrap();
        let v: Value = serde_json::from_slice(&body).unwrap();
        let redirect = v.get("redirect").and_then(|x| x.as_str()).unwrap_or("");
        assert!(redirect.starts_with("auraapp://oauth/callback?code="));
        let url = url::Url::parse(redirect).unwrap();
        let code = url
            .query_pairs()
            .find(|(k, _)| k == "code")
            .map(|(_, v)| v.into_owned())
            .unwrap();

        let form = format!(
            "grant_type=authorization_code&code={}&redirect_uri={}&code_verifier={}",
            url::form_urlencoded::byte_serialize(code.as_bytes()).collect::<String>(),
            url::form_urlencoded::byte_serialize(b"auraapp://oauth/callback").collect::<String>(),
            verifier
        );
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/mcp/oauth/token")
                    .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .extension(axum::extract::ConnectInfo(SocketAddr::from((
                        [127, 0, 0, 1],
                        12345,
                    ))))
                    .body(Body::from(form))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), 64 * 1024)
            .await
            .unwrap();
        let v: Value = serde_json::from_slice(&body).unwrap();
        let access = v
            .get("accessToken")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string();
        assert!(!access.is_empty());
        let refresh = v
            .get("refreshToken")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string();
        assert!(!refresh.is_empty());
        assert_eq!(v.get("scope").and_then(|x| x.as_str()), Some("app"));

        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/client/auth/refresh")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        serde_json::to_vec(&serde_json::json!({"refreshToken":refresh})).unwrap(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), 64 * 1024)
            .await
            .unwrap();
        let refreshed: Value = serde_json::from_slice(&body).unwrap();
        let access = refreshed
            .pointer("/data/accessToken")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string();
        assert!(!access.is_empty());

        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/client/auth/credentials")
                    .header(header::AUTHORIZATION, format!("Bearer {access}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            resp.headers()
                .get(header::CACHE_CONTROL)
                .and_then(|x| x.to_str().ok()),
            Some("no-store")
        );
        let body = axum::body::to_bytes(resp.into_body(), 64 * 1024)
            .await
            .unwrap();
        let v: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            v.pointer("/data/jm/username").and_then(|x| x.as_str()),
            Some("jm-user")
        );
        assert_eq!(
            v.pointer("/data/jm/password").and_then(|x| x.as_str()),
            Some("jm-pass")
        );

        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/client/auth/credentials")
                    .header(header::AUTHORIZATION, format!("Bearer {web_sid}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn oauth_authorize_login_redirect_points_at_spa_page() {
        // Regression: an unauthenticated authorize request used to send the browser to
        // /login?next=/api/mcp/oauth/authorize... — but the login page navigates back with
        // React Router, a pure client-side jump that never reaches the server, so users
        // landed on the SPA fallback instead of the consent page. next must be the SPA route.
        let (st, dir) = test_state();
        let app = build_app(st.clone());
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/mcp/oauth/authorize?response_type=code&client_id=auraapp-official&redirect_uri=auraapp%3A%2F%2Foauth%2Fcallback&scope=app&state=x&code_challenge=c&code_challenge_method=S256")
                    .header(header::HOST, "web2.jmco.cc")
                    .extension(axum::extract::ConnectInfo(SocketAddr::from((
                        [127, 0, 0, 1],
                        12345,
                    ))))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::FOUND);
        let location = resp
            .headers()
            .get(header::LOCATION)
            .and_then(|x| x.to_str().ok())
            .unwrap_or("")
            .to_string();
        assert!(location.starts_with("/login?next="), "location: {location}");
        let next = location.trim_start_matches("/login?next=");
        let decoded: String = url::form_urlencoded::parse(next.as_bytes())
            .map(|(k, v)| if k.is_empty() { v.into_owned() } else { format!("{k}={v}") })
            .collect();
        let decoded = if decoded.is_empty() {
            percent_decode_once(next)
        } else {
            decoded
        };
        assert!(
            decoded.starts_with("/oauth/authorize?"),
            "decoded next should be the SPA consent page, got: {decoded}"
        );
        assert!(!decoded.starts_with("/api/"), "next must not be an API endpoint: {decoded}");
        let _ = std::fs::remove_dir_all(dir);
    }

    fn percent_decode_once(encoded: &str) -> String {
        let mut out = String::with_capacity(encoded.len());
        let bytes = encoded.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'%' && i + 2 < bytes.len() {
                if let Ok(hex) = u8::from_str_radix(&encoded[i + 1..i + 3], 16) {
                    out.push(hex as char);
                    i += 3;
                    continue;
                }
            }
            out.push(bytes[i] as char);
            i += 1;
        }
        out
    }

    #[test]
    fn content_disposition_rfc5987_utf8() {
        let cd = api::content_disposition_attachment("测试漫画-12345678.epub");
        assert!(cd.contains("filename=\""));
        assert!(cd.contains("filename*=UTF-8''"));
        assert!(axum::http::HeaderValue::from_str(&cd).is_ok());
    }

    #[tokio::test]
    async fn image_transform_coalesces_and_retries_after_failure() {
        let img = img::Img::new();
        let runs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let src = bytes::Bytes::new();
        let results = futures::future::join_all((0..100).map(|_| {
            let runs = runs.clone();
            img.transform("shared".into(), &src, move |_| {
                runs.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                Ok((vec![1], "image/jpeg".into()))
            })
        }))
        .await;
        assert!(results
            .iter()
            .all(|r| r.as_ref().unwrap().0.as_ref() == [1]));
        assert_eq!(runs.load(std::sync::atomic::Ordering::Relaxed), 1);
        assert!(img
            .transform("retry".into(), &src, |_| Err("failed".into()))
            .await
            .is_err());
        assert!(img
            .transform("retry".into(), &src, |_| Ok((vec![2], "image/png".into())))
            .await
            .is_ok());
    }

    #[test]
    fn rgb_descramble_and_thumb_pipeline() {
        let mut raw = Vec::new();
        let im = image::RgbImage::from_fn(100, 200, |x, y| {
            image::Rgb([(x % 256) as u8, (y % 256) as u8, 128])
        });
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut raw, 85)
            .write_image(im.as_raw(), 100, 200, image::ExtendedColorType::Rgb8)
            .unwrap();

        let (out, ct) = img::descramble(&raw, 10, false, 90).unwrap();
        assert_eq!(ct, "image/jpeg");
        assert_eq!(img::dimensions(&out), Some((100, 200)));

        let (th, th_ct) = img::thumb(&raw, 50).unwrap();
        assert_eq!(th_ct, "image/jpeg");
        assert_eq!(img::dimensions(&th), Some((50, 100)));
    }
}
