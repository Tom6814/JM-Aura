mod admin;
mod bika;
mod download;
mod img;
mod jm;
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
use tower_http::compression::CompressionLayer;

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() {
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
        img: img::Img::new(),
        dl: download::Dl::new(),
        online: Arc::new(dashmap::DashMap::new()),
        stats,
    };
    st.stats.spawn_persist(store.clone());
    st.jm.warmup().await;
    st.dl.restore(&st.store);
    st.dl.spawn_cleanup();
    let app = Router::new()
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
            post(v2_toggle_favorite),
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
        .layer(CompressionLayer::new())
        .layer(middleware::from_fn_with_state(st.clone(), identity_mw))
        .with_state(st.clone());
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
