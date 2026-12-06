package app

import (
	"embed"
	"io/fs"
	"net/http"
	"path"
	"strings"
)

//go:embed all:webdist
var webDistFS embed.FS

func route(mux *http.ServeMux, method, pattern string, h http.HandlerFunc) {
	mux.HandleFunc(method+" "+pattern, h)
}

// NewRouter wires every endpoint. Legacy paths mirror backend/main.py
// decorators one-to-one; aura extension routes use fresh RESTful paths;
// v2 provider routes mirror the /api/v2 surface exactly.
func NewRouter() *http.ServeMux {
	mux := http.NewServeMux()

	route(mux, http.MethodPost, "/api/site/login", handleSiteLogin)
	route(mux, http.MethodPost, "/api/site/logout", handleSiteLogout)
	route(mux, http.MethodGet, "/api/site/me", handleSiteMe)
	route(mux, http.MethodGet, "/api/site/online", handleSiteOnline)

	route(mux, http.MethodGet, "/api/aura/library/history", handleAuraHistoryGet)
	route(mux, http.MethodPost, "/api/aura/library/history", handleAuraHistoryPost)
	route(mux, http.MethodGet, "/api/aura/reader/settings", handleAuraReaderSettingsGet)
	route(mux, http.MethodPut, "/api/aura/reader/settings", handleAuraReaderSettingsPut)

	route(mux, http.MethodGet, "/api/recommend", handleRecommendList)
	route(mux, http.MethodPost, "/api/recommend", handleRecommendCreate)
	route(mux, http.MethodDelete, "/api/recommend/{id}", handleRecommendDelete)
	route(mux, http.MethodPost, "/api/recommend/{id}/like", handleRecommendLike)
	route(mux, http.MethodGet, "/api/recommend/{id}/comments", handleRecommendComments)
	route(mux, http.MethodPost, "/api/recommend/{id}/comments", handleRecommendCommentCreate)
	route(mux, http.MethodDelete, "/api/recommend/comments/{id}", handleRecommendCommentDelete)

	route(mux, http.MethodPost, "/api/config", handleConfigPost)
	route(mux, http.MethodGet, "/api/config", handleConfigGet)
	route(mux, http.MethodGet, "/api/announcement", handleAnnouncementGet)
	route(mux, http.MethodGet, "/api/credentials", handleCredentialsGet)
	route(mux, http.MethodDelete, "/api/credentials", handleCredentialsDelete)
	route(mux, http.MethodPost, "/api/session/relogin", handleSessionRelogin)

	route(mux, http.MethodGet, "/api/promote", handlePromote)
	route(mux, http.MethodGet, "/api/afdian/sponsors", handleAfdianSponsors)
	route(mux, http.MethodGet, "/api/afdian/binding", handleAfdianBindingGet)
	route(mux, http.MethodPost, "/api/afdian/binding", handleAfdianBindingPost)
	route(mux, http.MethodGet, "/api/latest", handleLatest)
	route(mux, http.MethodGet, "/api/favorites", handleFavorites)
	route(mux, http.MethodPost, "/api/favorite_folder", handleFavoriteFolder)

	route(mux, http.MethodGet, "/api/image-proxy", handleImageProxy)
	route(mux, http.MethodGet, "/api/chapter_image/{photo_id}/{image_name}", handleChapterImage)

	route(mux, http.MethodPost, "/api/v2/{source}/auth/login", handleV2Login)
	route(mux, http.MethodPost, "/api/v2/{source}/auth/logout", handleV2Logout)
	route(mux, http.MethodPost, "/api/v2/{source}/auth/register", handleV2Register)
	route(mux, http.MethodGet, "/api/v2/{source}/auth/register/{task_id}", handleV2RegisterStatus)
	route(mux, http.MethodGet, "/api/v2/{source}/capabilities", handleV2Capabilities)
	route(mux, http.MethodGet, "/api/v2/{source}/user/profile", handleV2ProfileGet)
	route(mux, http.MethodPost, "/api/v2/{source}/user/checkin", handleV2Checkin)
	route(mux, http.MethodPut, "/api/v2/{source}/user/profile", handleV2ProfileUpdate)
	route(mux, http.MethodPut, "/api/v2/{source}/user/password", handleV2PasswordUpdate)
	route(mux, http.MethodPut, "/api/v2/{source}/user/avatar", handleV2AvatarUpdate)
	route(mux, http.MethodGet, "/api/v2/{source}/categories", handleV2Categories)
	route(mux, http.MethodGet, "/api/v2/{source}/filter", handleV2FilterGet)
	route(mux, http.MethodPut, "/api/v2/{source}/filter", handleV2FilterPut)
	route(mux, http.MethodPost, "/api/v2/{source}/filter/block", handleV2FilterBlock)
	route(mux, http.MethodGet, "/api/v2/{source}/search", handleV2Search)
	route(mux, http.MethodGet, "/api/v2/{source}/leaderboard", handleV2Leaderboard)
	route(mux, http.MethodGet, "/api/v2/{source}/random", handleV2Random)
	route(mux, http.MethodGet, "/api/v2/{source}/daily", handleV2Daily)
	route(mux, http.MethodGet, "/api/v2/{source}/also_viewed/{comic_id}", handleV2AlsoViewed)
	route(mux, http.MethodGet, "/api/v2/{source}/comic/{comic_id}", handleV2ComicDetail)
	route(mux, http.MethodGet, "/api/v2/{source}/chapter/{chapter_id}", handleV2ChapterDetail)
	route(mux, http.MethodGet, "/api/v2/{source}/comic/{comic_id}/comments", handleV2Comments)
	route(mux, http.MethodPost, "/api/v2/{source}/comic/{comic_id}/comments", handleV2SendComment)
	route(mux, http.MethodPost, "/api/v2/{source}/comment/{comment_id}/like", handleV2LikeComment)
	route(mux, http.MethodGet, "/api/v2/{source}/favorites", handleV2Favorites)
	route(mux, http.MethodPost, "/api/v2/{source}/comic/{comic_id}/favorite", handleV2ToggleFavorite)
	route(mux, http.MethodPost, "/api/v2/{source}/comic/{comic_id}/like", handleV2LikeComic)

	route(mux, http.MethodGet, "/api/v2/{source}/novels", handleV2NovelList)
	route(mux, http.MethodGet, "/api/v2/{source}/novel/search", handleV2NovelSearch)
	route(mux, http.MethodGet, "/api/v2/{source}/novel_favorites", handleV2NovelFavorites)
	route(mux, http.MethodGet, "/api/v2/{source}/novel/{novel_id}", handleV2NovelDetail)
	route(mux, http.MethodGet, "/api/v2/{source}/novel_chapter/{chapter_id}", handleV2NovelChapter)
	route(mux, http.MethodPost, "/api/v2/{source}/novel/{novel_id}/favorite", handleV2NovelToggleFavorite)
	route(mux, http.MethodPost, "/api/v2/{source}/novel/{novel_id}/favorite_folder", handleV2NovelFavoriteFolder)
	route(mux, http.MethodPost, "/api/v2/{source}/novel/{novel_id}/like", handleV2NovelLike)
	route(mux, http.MethodGet, "/api/v2/{source}/novel/{novel_id}/comments", handleV2NovelComments)
	route(mux, http.MethodPost, "/api/v2/{source}/novel/{novel_id}/comments", handleV2NovelSendComment)

	route(mux, http.MethodPost, "/api/v2/{source}/download/tasks", handleV2CreateDownloadTask)
	route(mux, http.MethodGet, "/api/v2/{source}/download/tasks/{task_id}", handleV2GetDownloadTask)
	route(mux, http.MethodDelete, "/api/v2/{source}/download/tasks/{task_id}", handleV2CancelDownloadTask)
	route(mux, http.MethodGet, "/api/v2/{source}/download/tasks/{task_id}/download", handleV2DownloadTaskZip)

	route(mux, http.MethodPost, "/api/v2/{source}/novel/export/tasks", handleV2NovelExport)
	route(mux, http.MethodGet, "/api/v2/{source}/novel/export/tasks/{task_id}", handleV2GetNovelExport)
	route(mux, http.MethodDelete, "/api/v2/{source}/novel/export/tasks/{task_id}", handleV2CancelNovelExport)
	route(mux, http.MethodGet, "/api/v2/{source}/novel/export/tasks/{task_id}/download", handleV2NovelExportDownload)

	route(mux, http.MethodPost, "/api/v2/cache/cleanup", handleV2CacheCleanup)
	route(mux, http.MethodGet, "/api/v2/cache/stats", handleV2CacheStats)

	// MCP 端点：只接受 POST（Streamable HTTP，无 SSE、无会话）。
	// GET/DELETE 在 handler 内部回 405，这里不额外注册，避免被 SPA 兜底吞掉。
	// MCP 端点必须**所有方法**都注册到 handleMCP。只注册 POST 时，GET/DELETE 会落到
	// "/" 的 SPA 兜底变成 404 —— 而 MCP 规范要求「不提供 SSE 流」时明确回 405 + Allow: POST。
	// 严格客户端（Gemini Dev Mode、部分 IDE 插件）会先用 GET 探活，404 会被判成
	// 「地址写错」，直接连不上。方法判断交给 handleMCP 自己做。
	// （不能写成无方法前缀的 "/api/mcp"：Go 的 mux 会判它与 "GET /" 优先级冲突而 panic。）
	for _, m := range []string{
		http.MethodPost, http.MethodGet, http.MethodDelete, http.MethodPut, http.MethodPatch,
	} {
		route(mux, m, "/api/mcp", handleMCP)
	}
	// 供前端「MCP 接口」页读取端点与工具清单（只读元信息，不含任何凭据）。
	route(mux, http.MethodGet, "/api/mcp/info", handleMCPInfo)

	// OAuth 2.1 授权服务器（让只会走 OAuth 的客户端能用本站账号登录）。
	// well-known 元数据必须能被匿名 GET：客户端在拿到任何令牌之前就要探这两个地址。
	// 带 /api/mcp 后缀的形式是 RFC 9728 对「资源路径」的写法，两种都供上，
	// 因为不同客户端挑选哪一个是各家实现细节。
	route(mux, http.MethodGet, "/.well-known/oauth-protected-resource", handleOAuthProtectedResource)
	route(mux, http.MethodGet, "/.well-known/oauth-protected-resource/api/mcp", handleOAuthProtectedResource)
	route(mux, http.MethodGet, "/.well-known/oauth-authorization-server", handleOAuthServerMetadata)
	route(mux, http.MethodGet, "/.well-known/oauth-authorization-server/api/mcp", handleOAuthServerMetadata)
	// 授权入口只做「把人送到站内授权页」：GET 重定向，不渲染任何 HTML。
	// 发码由站内页面调 /api/mcp/oauth/confirm 完成（JSON）。
	route(mux, http.MethodGet, "/api/mcp/oauth/authorize", handleOAuthAuthorize)
	route(mux, http.MethodPost, "/api/mcp/oauth/confirm", handleOAuthConfirm)
	route(mux, http.MethodPost, "/api/mcp/oauth/token", handleOAuthToken)
	route(mux, http.MethodPost, "/api/mcp/oauth/register", handleOAuthRegister)

	registerSPA(mux)
	return mux
}

// registerSPA serves the embedded frontend: real files win, extension-less
// paths fall back to index.html (history-mode routing), unknown assets 404.
func registerSPA(mux *http.ServeMux) {
	sub, serr := fs.Sub(webDistFS, "webdist")
	if serr != nil {
		panic(serr)
	}
	index, ierr := fs.ReadFile(sub, "index.html")
	if ierr != nil {
		panic(ierr)
	}
	files := http.FileServer(http.FS(sub))
	writeIndex := func(w http.ResponseWriter) {
		w.Header().Set("Content-Type", "text/html; charset=utf-8")
		w.Header().Set("Cache-Control", "no-cache")
		w.WriteHeader(http.StatusOK)
		_, _ = w.Write(index)
	}
	mux.HandleFunc("GET /", func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path == "/" {
			writeIndex(w)
			return
		}
		if strings.HasPrefix(r.URL.Path, "/api/") {
			httpDetail(w, http.StatusNotFound, "Not Found")
			return
		}
		// /.well-known/* 是给机器看的协议元数据（RFC 8615），绝不能回 SPA 的 index.html：
		// MCP 客户端会探测 oauth-protected-resource / oauth-authorization-server 来判断
		// 是否需要授权，拿到 200 + HTML 会把「没有元数据」误读成「有元数据但解析不了」。
		// 我们不支持 OAuth，明确回 404 JSON，客户端才会按「无需授权」继续匿名连接。
		if strings.HasPrefix(r.URL.Path, "/.well-known/") {
			httpDetail(w, http.StatusNotFound, "No such well-known resource")
			return
		}
		p := strings.TrimPrefix(path.Clean(r.URL.Path), "/")
		if p == "" || strings.HasPrefix(p, "..") {
			httpDetail(w, http.StatusNotFound, "Not Found")
			return
		}
		if st, statErr := fs.Stat(sub, p); statErr == nil && !st.IsDir() {
			if strings.HasPrefix(p, "assets/") {
				w.Header().Set("Cache-Control", "public, max-age=31536000, immutable")
			}
			// 命中构建期生成的 .br / .gz 就直接下发，省掉运行时压缩
			if servePrecompressed(w, r, sub, p) {
				return
			}
			files.ServeHTTP(w, r)
			return
		}
		if !strings.Contains(path.Base(p), ".") {
			writeIndex(w)
			return
		}
		httpDetail(w, http.StatusNotFound, "Not Found")
	})
}
