package app

// MCP（Model Context Protocol）支持层。
//
// 设计约束（2026-11-29 与用户对齐）：
//   - 传输走 Streamable HTTP，单端点、只回 application/json，不分配 Mcp-Session-Id，
//     服务端完全无状态 —— 重启不掉线，也没有会话表需要清理。
//   - 不引第三方 SDK：这里只需要 initialize / tools/list / tools/call / ping 四个方法，
//     手写分发比拉一串依赖更符合「无 cgo、低占用」的项目底线。
//   - 匿名可读；需要账号的数据（收藏/历史/发评论）靠 Basic 认证或站点会话 cookie 升级，
//     不引入令牌表、授权页等任何新存储。
//   - 本文件只负责协议与身份；工具实现在 mcp_tools.go，图片链路在 mcp_image.go。

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"io"
	"log"
	"net/http"
	"os"
	"strconv"
	"strings"
	"sync"
	"time"

	"jmaura/internal/jm"
	"jmaura/internal/store"
)

const (
	// mcpProtocolVersion 是我们实现的最新协议版本；更老的客户端版本也能协商成功。
	mcpProtocolVersion = "2025-06-18"
	mcpProtocolLegacy  = "2025-03-26"
	mcpProtocolOldest  = "2024-11-05"

	// mcpMaxBodyBytes 是请求体上限。MCP 的入参只有短文本与 id，64KB 绰绰有余；
	// 真正的大对象（图片）只出现在**响应**里，不受此限。
	mcpMaxBodyBytes = 64 << 10

	mcpServerName    = "jm-aura"
	mcpServerVersion = "1.0.0"

	// mcpAnonIdentity 是匿名调用的固定隔离键。
	// 不能用 Wrap 给每次请求新生成的游客 id（g:xxxx）：那样每一轮对话都是新身份，
	// 上游缓存键被打散、命中率归零，等于把每个 AI 都当成新访客。
	mcpAnonIdentity = "mcp:anon"
)

var (
	// 全局限流：120 次/分钟/IP。MCP 客户端一轮对话通常只有个位数调用。
	mcpLimiter = newRateLimiter(time.Minute)
	// 图片单独限流：解码 + 缩放是 CPU 密集操作，不跟文本请求共享额度。
	mcpImageLimiter = newRateLimiter(time.Minute)
	// 发评论限流：10 分钟 3 条。写操作对外公开可见，额度必须小。
	mcpCommentLimiter = newRateLimiter(10 * time.Minute)
	// Basic 认证失败限流：防在线爆破。按 IP 计，5 分钟内 10 次失败即拒绝。
	mcpBasicFailLimiter = newRateLimiter(5 * time.Minute)
)

// mcpEnabled 报告 MCP 端点是否开放。默认开启，显式设为 0/false/off 才关闭。
func mcpEnabled() bool {
	switch strings.ToLower(strings.TrimSpace(os.Getenv("JM_AURA_MCP_ENABLE"))) {
	case "0", "false", "off", "no":
		return false
	}
	return true
}

// mcpWriteEnabled 报告是否开放写操作（发评论）。默认关闭。
//
// 关闭时发评论工具**不会出现在 tools/list 里** —— 模型压根不知道它存在，
// 比「列出来但一调就报错」干净：既不会诱导 AI 尝试，也不占上下文。
func mcpWriteEnabled() bool {
	switch strings.ToLower(strings.TrimSpace(os.Getenv("JM_AURA_MCP_WRITE"))) {
	case "1", "true", "on", "yes":
		return true
	}
	return false
}

// mcpSponsorOnly 报告 MCP 是否只对爱发电赞助者开放。**默认关闭**。
//
// 打开后复用站点既有的赞助判定（store.HasAfdianBinding，与「无损 PNG 下载」同一条规则），
// 不引入第二套会员体系：一个账号绑定过爱发电订单就永久有效，换绑会覆盖。
//
// 默认关闭的理由：赞助状态挂在**账号**上，一旦开启就必然拒绝所有匿名调用，
// 与「匿名可读公开内容」的默认口径相反。要不要把公开检索也收进付费墙，
// 是运营决定，不该由代码替部署者拍板 —— 所以交给环境变量。
//
// 开启方式：JM_AURA_MCP_SPONSOR_ONLY=1（或 true/on/yes）。
func mcpSponsorOnly() bool {
	switch strings.ToLower(strings.TrimSpace(os.Getenv("JM_AURA_MCP_SPONSOR_ONLY"))) {
	case "1", "true", "on", "yes":
		return true
	}
	return false
}

// mcpCallerIsSponsor 报告该调用者是否为爱发电赞助者。
//
// 不做结果缓存：绑定表很小（一个账号一条），读一次文件的成本远小于
// 「刚绑定完却被告知不是赞助者」这种要等缓存过期的困惑。
func mcpCallerIsSponsor(caller mcpCaller) bool {
	if caller.user == "" {
		return false
	}
	return store.HasAfdianBinding(caller.user)
}

// —— JSON-RPC 2.0 信封 ——

type mcpRequest struct {
	JSONRPC string          `json:"jsonrpc"`
	ID      json.RawMessage `json:"id,omitempty"`
	Method  string          `json:"method"`
	Params  json.RawMessage `json:"params,omitempty"`
}

type mcpRPCError struct {
	Code    int    `json:"code"`
	Message string `json:"message"`
	Data    any    `json:"data,omitempty"`
}

type mcpResponse struct {
	JSONRPC string          `json:"jsonrpc"`
	ID      json.RawMessage `json:"id,omitempty"`
	Result  any             `json:"result,omitempty"`
	Error   *mcpRPCError    `json:"error,omitempty"`
}

// JSON-RPC 标准错误码
const (
	mcpCodeParse          = -32700
	mcpCodeInvalidRequest = -32600
	mcpCodeMethodNotFound = -32601
	mcpCodeInvalidParams  = -32602
	mcpCodeInternal       = -32603
)

// —— 调用者身份 ——

// mcpCaller 是一次 MCP 调用的身份。user 为空表示匿名。
//
// 之所以存 user 而不是直接存 identity：identity 是「站点账号 + 源 + 上游账号」三段拼出来的，
// 换源就变；而工具需要按每次调用的 source 现算，不能提前固定成 jm 的那一份。
type mcpCaller struct {
	user string
}

func (c mcpCaller) loggedIn() bool { return c.user != "" }

// identityFor 返回该调用者在指定源下的上游隔离键，语义与 effIdentityFor 完全一致。
func (c mcpCaller) identityFor(source string) string {
	if c.user == "" {
		return mcpAnonIdentity
	}
	if active := activeUserForSource(c.user, source); active != "" {
		return c.user + "#" + source + "#" + active
	}
	return c.user
}

var errMCPBadCredentials = errors.New("账号或密码不正确")

// mcpCredEntry 缓存「密码正确」这一结论，避免每个请求都跑一次 200k 轮 pbkdf2。
type mcpCredEntry struct {
	user    string
	expires time.Time
}

var (
	mcpCredMu    sync.Mutex
	mcpCredCache = map[string]mcpCredEntry{} // key: sha256(user\x00pass)，最多 128 条
)

const (
	mcpCredTTL      = 10 * time.Minute
	mcpCredMaxItems = 128
)

func mcpCredKey(user, pass string) string {
	h := sha256.New()
	h.Write([]byte(user))
	h.Write([]byte{0})
	h.Write([]byte(pass))
	return hex.EncodeToString(h.Sum(nil))
}

// mcpCallerOf 解析请求身份。返回错误时调用方应回 401，**不能静默降级成匿名**：
// 否则密码输错的客户端会以为自己以账号身份在操作，收藏、发评论全部落到匿名上。
func mcpCallerOf(ctx context.Context, r *http.Request) (mcpCaller, error) {
	// 1) 站点会话 cookie：浏览器里登录过就能直接复用，无需再传密码。
	if ck, err := r.Cookie(store.SessionCookieName); err == nil {
		if u := store.GetSessionUser(ck.Value); u != "" {
			return mcpCaller{user: u}, nil
		}
	}
	// 2) Authorization: Bearer —— OAuth 客户端（Gemini、Claude 桌面）走这条。
	// 令牌本身就是站点会话 id，所以这里等价于 cookie，无需另建令牌表。
	// 令牌无效时必须报错而不是退回匿名：否则客户端会以为已登录，
	// 收藏/历史/发评论全部静默落到匿名身份上。
	if tok := mcpBearerToken(r); tok != "" {
		if u := store.GetSessionUser(tok); u != "" {
			return mcpCaller{user: u}, nil
		}
		return mcpCaller{}, errors.New("访问令牌无效或已过期，请重新授权")
	}
	// 3) Authorization: Basic —— 主流 MCP 客户端都能发自定义头，这是最通用的方式。
	if user, pass, ok := r.BasicAuth(); ok {
		return mcpBasicLogin(ctx, user, pass)
	}
	return mcpCaller{}, nil
}

// mcpBearerToken 取出 Authorization: Bearer 里的令牌。
func mcpBearerToken(r *http.Request) string {
	h := strings.TrimSpace(r.Header.Get("Authorization"))
	if len(h) < 7 || !strings.EqualFold(h[:7], "bearer ") {
		return ""
	}
	tok := strings.TrimSpace(h[7:])
	// 令牌是 base64url 的会话 id；长度异常的输入直接当无效，不去查会话表。
	if len(tok) < 16 || len(tok) > 128 {
		return ""
	}
	return tok
}

// mcpBasicLogin 用 Aura 账号（等同于站点登录用的那套凭据）认证一次。
//
// 关键点：账号**已存在**时必须本地校验密码，绝不能因为拿到了某个上游账号就直接绑定，
// 否则任何持有任意 JM 账号的人都能顶替别人的站点账号读收藏与历史。
func mcpBasicLogin(ctx context.Context, user, pass string) (mcpCaller, error) {
	u, fresh, err := mcpVerifyAuraAccount(ctx, user, pass)
	if err != nil {
		return mcpCaller{}, err
	}
	caller := mcpCaller{user: u}
	// 上游 cookie 可能不存在或已过期：手上有密码就顺手补一次，避免「登录了但读不到收藏」。
	// 只在缓存未命中时补 —— 命中说明刚刚验证过，省掉一次文件读。
	if fresh {
		mcpEnsureJMCookies(ctx, caller, pass)
	}
	return caller, nil
}

// mcpVerifyAuraAccount 校验一组 Aura 账号密码，成功返回规范化用户名。
// fresh 表示这次是真的跑了密码校验（而不是命中结论缓存）—— 调用方据此决定
// 要不要顺手补上游 cookie，避免每个请求都读一次磁盘。
func mcpVerifyAuraAccount(ctx context.Context, user, pass string) (normUser string, fresh bool, err error) {
	u := store.NormUsername(user)
	if u == "" || pass == "" {
		return "", false, errMCPBadCredentials
	}
	ip := remoteAddrKeyHint(ctx)
	key := mcpCredKey(u, pass)

	mcpCredMu.Lock()
	if e, ok := mcpCredCache[key]; ok && time.Now().Before(e.expires) {
		mcpCredMu.Unlock()
		return e.user, false, nil
	}
	mcpCredMu.Unlock()

	// 先只读判断是否已被锁，再决定要不要记一次失败：
	// 用 allow 兼任检查会让每次被拒的请求也消耗额度，正常用户会被自己的失败尝试永久锁死。
	if mcpBasicFailLimiter.exceeded("fail:"+ip, 10) {
		return "", false, errors.New("认证失败次数过多，请稍后再试")
	}

	if store.UserExists(u) {
		if !store.VerifyPassword(u, pass) {
			mcpBasicFailLimiter.allow("fail:"+ip, 10)
			return "", false, errMCPBadCredentials
		}
	} else {
		// 新账号：与站点登录一致 —— 先让上游验证一次，成功了才建档。
		lr, _, _, lerr := jm.NewClient().Login(ctx, u, pass)
		if lerr != nil || lr == nil {
			mcpBasicFailLimiter.allow("fail:"+ip, 10)
			return "", false, errMCPBadCredentials
		}
		_ = store.CreateUser(u, pass, false)
		_ = store.CredSet(u, u, pass)
	}

	mcpCredMu.Lock()
	if len(mcpCredCache) >= mcpCredMaxItems {
		for k, v := range mcpCredCache {
			if time.Now().After(v.expires) {
				delete(mcpCredCache, k)
			}
		}
		if len(mcpCredCache) >= mcpCredMaxItems {
			mcpCredCache = map[string]mcpCredEntry{} // 仍满则整体重置，宁少缓存不涨内存
		}
	}
	mcpCredCache[key] = mcpCredEntry{user: u, expires: time.Now().Add(mcpCredTTL)}
	mcpCredMu.Unlock()
	return u, true, nil
}

// mcpEnsureJMCookies 在缺少上游会话时补一次登录。
// 失败不报错：读公开内容不需要登录，只有收藏/历史这类工具会提示需要登录。
func mcpEnsureJMCookies(ctx context.Context, caller mcpCaller, pass string) {
	identity := caller.identityFor("jm")
	if len(store.LoadCookies(identity)) > 0 {
		return
	}
	active := store.CredActiveUsername(caller.user)
	if active == "" {
		active = caller.user
	}
	_, ck, _, err := jm.NewClient().Login(ctx, active, pass)
	if err != nil {
		return
	}
	if len(ck) > 0 {
		_ = store.SaveCookies(identity, ck)
	}
}

// ctxAddrKey 把「客户端 IP」塞进 context：身份解析发生在 handler 里，
// 但限流键需要 IP，而 IP 只有 *http.Request 上有。用一个私有 key 传过去，
// 避免为拿一个 IP 就把 *http.Request 一路塞进认证函数。
type mcpCtxKey struct{}

func mcpWithAddrKey(ctx context.Context, key string) context.Context {
	return context.WithValue(ctx, mcpCtxKey{}, key)
}

func remoteAddrKeyHint(ctx context.Context) string {
	if v, ok := ctx.Value(mcpCtxKey{}).(string); ok {
		return v
	}
	return "unknown"
}

// —— HTTP 入口 ——

// handleMCP 是 MCP 的唯一端点：只接受 POST。
// GET（服务端推送）与 DELETE（结束会话）都返回 405 —— 我们既不做 SSE 也没有会话。
func handleMCP(w http.ResponseWriter, r *http.Request) {
	if !mcpEnabled() {
		httpDetail(w, http.StatusNotFound, "MCP disabled")
		return
	}
	if r.Method != http.MethodPost {
		w.Header().Set("Allow", http.MethodPost)
		httpDetail(w, http.StatusMethodNotAllowed, "Method not allowed")
		return
	}
	if !mcpLimiter.allow(remoteAddrKey(r), 120) {
		w.Header().Set("Retry-After", "60")
		httpDetail(w, http.StatusTooManyRequests, "Rate limit exceeded")
		return
	}

	body, err := io.ReadAll(http.MaxBytesReader(w, r.Body, mcpMaxBodyBytes))
	if err != nil {
		mcpWriteRPC(w, nil, nil, &mcpRPCError{Code: mcpCodeParse, Message: "请求体过大或读取失败"})
		return
	}

	var req mcpRequest
	if jerr := json.Unmarshal(body, &req); jerr != nil {
		mcpWriteRPC(w, nil, nil, &mcpRPCError{Code: mcpCodeParse, Message: "JSON 解析失败"})
		return
	}
	if req.JSONRPC != "" && req.JSONRPC != "2.0" {
		mcpWriteRPC(w, req.ID, nil, &mcpRPCError{Code: mcpCodeInvalidRequest, Message: "仅支持 JSON-RPC 2.0"})
		return
	}

	ctx := mcpWithAddrKey(r.Context(), remoteAddrKey(r))
	caller, cerr := mcpCallerOf(ctx, r)
	if cerr != nil {
		// 强制认证模式下把「凭据不对」升级成真正的 HTTP 401 + WWW-Authenticate：
		// 客户端只有看到这个头才知道该去授权（或重新授权），
		// 回 200 + isError 的话它只会把错误原样念给用户听，不会重试。
		mcpUnauthorized(w, r, req.ID, cerr.Error())
		return
	}
	if mcpRequireAuth() && !caller.loggedIn() {
		mcpUnauthorized(w, r, req.ID, "需要授权：请使用本站账号登录后再连接")
		return
	}
	// 赞助者门禁（默认开启）：站点账号 + 已绑定爱发电订单。
	// 放在身份解析之后、分发之前 —— 未登录的请求先拿到 401 去走授权流程，
	// 登录了但不是赞助者才拿到 403，两种情况的客户端动作完全不同。
	if mcpSponsorOnly() && !mcpCallerIsSponsor(caller) {
		if !caller.loggedIn() {
			mcpUnauthorized(w, r, req.ID, "MCP 仅对爱发电赞助者开放：请先用本站账号连接")
			return
		}
		mcpForbidden(w, r, req.ID)
		return
	}

	result, rpcErr := mcpDispatch(ctx, caller, r, &req)
	// 通知（无 id）不需要响应体，按规范回 202。
	if len(req.ID) == 0 {
		w.WriteHeader(http.StatusAccepted)
		return
	}
	mcpWriteRPC(w, req.ID, result, rpcErr)
}

// mcpUnauthorized 是 401 应答：JSON-RPC 错误体照给（好让客户端把原因显示出来），
// 但 HTTP 状态必须是 401 并带 WWW-Authenticate，客户端才会走授权流程。
// resource_metadata 指向 RFC 9728 元数据，客户端据此找到授权服务器。
func mcpUnauthorized(w http.ResponseWriter, r *http.Request, id json.RawMessage, msg string) {
	if base := oauthBaseURL(r); base != "" {
		w.Header().Set("WWW-Authenticate",
			`Bearer resource_metadata="`+base+`/.well-known/oauth-protected-resource"`)
	}
	w.Header().Set("Cache-Control", "no-store")
	if len(id) == 0 {
		id = json.RawMessage("null")
	}
	writeJSON(w, http.StatusUnauthorized, mcpResponse{
		JSONRPC: "2.0",
		ID:      id,
		Error: &mcpRPCError{
			Code:    mcpCodeInvalidRequest,
			Message: msg,
			Data:    map[string]any{"http_status": http.StatusUnauthorized},
		},
	})
}

// mcpForbidden 是「已认证但无权使用」的应答：403 + insufficient_scope。
//
// 用 403 而不是 200+isError：客户端据此知道「换令牌也没用，是权限问题」，
// 不会陷入反复刷新令牌的循环。错误正文照给，好让用户看到该去哪儿开通。
func mcpForbidden(w http.ResponseWriter, r *http.Request, id json.RawMessage) {
	msg := "MCP 是爱发电赞助者专享：请先用本站账号登录，再到「设置」里绑定爱发电赞助订单号。"
	w.Header().Set("WWW-Authenticate",
		`Bearer error="insufficient_scope", error_description="`+
			strings.ReplaceAll(msg, `"`, `'`)+`"`)
	w.Header().Set("Cache-Control", "no-store")
	if len(id) == 0 {
		id = json.RawMessage("null")
	}
	writeJSON(w, http.StatusForbidden, mcpResponse{
		JSONRPC: "2.0",
		ID:      id,
		Error: &mcpRPCError{
			Code:    mcpCodeInvalidRequest,
			Message: msg,
			Data:    map[string]any{"http_status": http.StatusForbidden, "reason": "not_sponsor"},
		},
	})
}

// mcpWriteRPC 输出单个 JSON-RPC 响应。
// 注意这里**不写 HTTP 错误码**：MCP 的错误语义在 JSON-RPC 的 error 字段里，
// 传输层永远 200，否则客户端会把业务错误当成连接故障。
func mcpWriteRPC(w http.ResponseWriter, id json.RawMessage, result any, rpcErr *mcpRPCError) {
	resp := mcpResponse{JSONRPC: "2.0", ID: id, Result: result, Error: rpcErr}
	if len(resp.ID) == 0 {
		resp.ID = json.RawMessage("null")
	}
	writeJSON(w, http.StatusOK, resp)
}

// mcpDispatch 按方法分发。返回的 result 会被原样序列化进 JSON-RPC 的 result 字段。
func mcpDispatch(ctx context.Context, caller mcpCaller, r *http.Request, req *mcpRequest) (any, *mcpRPCError) {
	switch req.Method {
	case "initialize":
		return mcpInitialize(req.Params), nil
	case "notifications/initialized", "notifications/cancelled":
		return nil, nil
	case "ping":
		return map[string]any{}, nil
	case "tools/list":
		return map[string]any{"tools": mcpToolList()}, nil
	case "tools/call":
		return mcpToolCall(ctx, caller, r, req.Params)
	default:
		// resources/prompts 我们没声明能力，按协议应答「方法不存在」即可。
		return nil, &mcpRPCError{Code: mcpCodeMethodNotFound, Message: "未知方法: " + req.Method}
	}
}

func mcpInitialize(params json.RawMessage) any {
	var p struct {
		ProtocolVersion string `json:"protocolVersion"`
	}
	_ = json.Unmarshal(params, &p)
	version := mcpProtocolVersion
	switch p.ProtocolVersion {
	case mcpProtocolVersion, mcpProtocolLegacy, mcpProtocolOldest:
		version = p.ProtocolVersion
	}
	return map[string]any{
		"protocolVersion": version,
		"capabilities": map[string]any{
			// listChanged=false：工具集在进程生命周期内不变（写开关是启动时决定的）。
			"tools": map[string]any{"listChanged": false},
		},
		"serverInfo": map[string]any{"name": mcpServerName, "version": mcpServerVersion},
		// instructions 会作为系统提示的一部分给到模型，是最省事的「使用说明」载体。
		"instructions": "这是 JM-Aura 漫画站的 MCP 接口，漫画与小说都支持。" +
			"漫画：先用 search_comics 或 get_leaderboard 找作品，再用 get_comic 看简介与章节表" +
			"（章节表默认只给前 40 话，用 chapter_offset 翻页）；图片必须按页取：" +
			"get_chapter_pages 拿到页码清单，再用 get_chapter_page_image 逐页取图" +
			"（一次一张，不要试图一次拉整章，一章常有 80~130 页）。" +
			"小说（只有 jm 源）：search_novels / get_novel_list / get_random_novels 找书，" +
			"get_novel 看简介与目录，get_novel_chapter 取正文（纯文本，lang=tw|cn 选语言），" +
			"get_novel_comments 读评论。封面会作为图片一并发给你，不要以为只有链接。" +
			"匿名即可读取公开内容；收藏、阅读历史、发评论需要账号，请在请求头带上 " +
			"Authorization: Basic base64(账号:密码)，或直接带上站点的 jm_aura_sid cookie。",
	}
}

// —— 参数小工具 ——

// mcpArgs 是 tools/call 的入参容器。统一成 map 处理，各工具自己挑需要的键。
type mcpArgs map[string]any

func (a mcpArgs) str(key string) string {
	v, _ := a[key].(string)
	return strings.TrimSpace(v)
}

func (a mcpArgs) intOr(key string, def int) int {
	switch v := a[key].(type) {
	case float64:
		return int(v)
	case json.Number:
		if n, err := v.Int64(); err == nil {
			return int(n)
		}
	case string:
		if n, err := strconv.Atoi(strings.TrimSpace(v)); err == nil {
			return n
		}
	}
	return def
}

func (a mcpArgs) boolOr(key string, def bool) bool {
	if v, ok := a[key].(bool); ok {
		return v
	}
	return def
}

// mcpLogf 统一给 MCP 打日志，便于在容器日志里 grep。
func mcpLogf(format string, args ...any) {
	log.Printf("[mcp] "+format, args...)
}

// —— 给人类看的元信息（前端「MCP 接口」页） ——

// handleMCPInfo 返回一屏元信息：端点、开关状态、工具清单、限流口径。
//
// 为什么要有这个端点：工具清单与限流口径的真相在后端。让前端硬编码一份，
// 后端一改就必然漂移（页面写着 10 个工具、实际 9 个）。页面取一次即可，
// 不轮询、不额外请求。
func handleMCPInfo(w http.ResponseWriter, r *http.Request) {
	writeJSON(w, http.StatusOK, ok(map[string]any{
		"enabled":       mcpEnabled(),
		"write_enabled": mcpWriteEnabled(),
		"endpoint":      mcpEndpointURL(r),
		"protocol":      mcpProtocolVersion,
		"server":        map[string]any{"name": mcpServerName, "version": mcpServerVersion},
		"tools":         mcpToolCatalog(),
		// OAuth 走「本站账号就是客户端凭据」这套约定：Client ID 填账号、
		// Client secret 填密码。页面据此给出说明，不用硬编码这些路径。
		// 赞助者门禁状态：页面据此显示「爱发电赞助者专享」并给出绑定入口，
		// 而不是让用户连上后才发现调不动。
		"sponsor_only": mcpSponsorOnly(),
		"sponsor_hint": "MCP 仅对爱发电赞助者开放：用本站账号连接，并在「设置」里绑定爱发电赞助订单号。",
		"oauth": map[string]any{
			"enabled":      mcpEnabled(),
			"require_auth": mcpRequireAuth(),
			"authorize":    oauthEndpointURL(r, "/api/mcp/oauth/authorize"),
			// 键名带 endpoint 后缀不是为了啰嗦：元信息接口有一条守卫测试，
			// 禁止出现 token/secret/password/cookie 这类裸字段名，
			// 免得日后有人误以为这里会返回凭据。
			"token_endpoint": oauthEndpointURL(r, "/api/mcp/oauth/token"),
			"metadata":       oauthEndpointURL(r, "/.well-known/oauth-authorization-server"),
		},
		"limits": []map[string]any{
			{"label": "全部请求", "value": "120 次/分钟/IP"},
			{"label": "取图", "value": "30 次/分钟/IP"},
			{"label": "发评论", "value": "3 条/10 分钟/账号"},
		},
	}, ""))
}

// mcpEndpointURL 给出外部可见的 MCP 端点绝对地址。
func mcpEndpointURL(r *http.Request) string {
	if base := mcpBaseURL(r); base != "" {
		return base + "/api/mcp"
	}
	return "/api/mcp"
}

// mcpToolCatalog 是给页面用的精简清单：名字、短标签、是否需要登录、是否写操作。
// 完整描述留在 tools/list 里给模型看，页面不需要那段长文本。
func mcpToolCatalog() []map[string]any {
	write := mcpWriteEnabled()
	out := []map[string]any{}
	for _, t := range mcpToolDefs() {
		if t.Write && !write {
			continue
		}
		out = append(out, map[string]any{
			"name":          t.Name,
			"label":         t.Label,
			"auth_required": t.RequireAuth,
			"write":         t.Write,
		})
	}
	return out
}
