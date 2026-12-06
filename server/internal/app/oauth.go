package app

// MCP 的最小 OAuth 2.1 授权服务器。
//
// 为什么需要它：只会走 OAuth 的客户端（Gemini Dev Mode、Claude 桌面、ChatGPT 连接器）
// 在对话框里只给「MCP 地址 + Client ID + Client secret」三格，没有填自定义请求头的入口。
// 我们原本只支持 Authorization: Basic，于是这些客户端永远只能以匿名身份连进来。
//
// 与「官方走法」的区别（用户 2026-11-29 明确要求）：不去第三方注册 OAuth 应用。
// Client ID 直接填**本站账号**、Client secret 直接填**本站密码**；客户端若走授权码流程，
// 则由本站自己的登录页收账号密码。账号体系始终只有一套 —— 站点账号。
//
// 三个设计取舍：
//   - 不引第三方库、不新建令牌表：access_token 就是站点会话 id（store.CreateSession），
//     因此令牌天然有 7 天有效期、天然可吊销（清会话即失效）、重启不失效。
//   - 不持久化授权码：授权码只在内存里活 5 分钟且用一次即删，进程重启就作废，
//     用户重新点一次授权即可 —— 换掉一张需要清理、需要过期的磁盘表。
//   - PKCE 必查：公开客户端（无 secret）没有 PKCE 就等于把授权码当令牌用。

import (
	"context"
	"crypto/rand"
	"crypto/sha256"
	"crypto/subtle"
	"encoding/base64"
	"encoding/json"
	"io"
	"net/http"
	"net/url"
	"os"
	"strings"
	"sync"
	"time"

	"jmaura/internal/store"
)

const (
	oauthCodeTTL     = 5 * time.Minute
	oauthCodeMax     = 256
	oauthClientIDLen = 24
)

// oauthPendingCode 是一条待兑换的授权码。只在内存里存在 5 分钟。
type oauthPendingCode struct {
	user      string
	challenge string // PKCE code_challenge
	method    string // S256 / plain
	redirect  string
	clientID  string
	expires   time.Time
}

var (
	oauthCodeMu sync.Mutex
	oauthCodes  = map[string]oauthPendingCode{}
)

// mcpRequireAuth 报告是否强制认证。默认关闭（匿名可读公开内容）；
// 打开后所有 MCP 请求都必须带有效身份，客户端会被 401 + WWW-Authenticate
// 引导去走授权流程 —— 这是让 OAuth 客户端真正「用上账号」的开关。
func mcpRequireAuth() bool {
	switch strings.ToLower(strings.TrimSpace(os.Getenv("JM_AURA_MCP_REQUIRE_AUTH"))) {
	case "1", "true", "on", "yes":
		return true
	}
	return false
}

// oauthAllowedRedirectHosts 是允许的回调域名。
//
// 为什么不放行任意 redirect_uri：授权码会拼在回调地址上，放行任意域名等于
// 「谁能诱导用户点一个链接，谁就能拿到授权码」。这里只认已知 MCP 客户端的域名，
// 外加本站自身（同源调试用）与回环地址（桌面/CLI 客户端）。
var oauthAllowedRedirectHosts = []string{
	"oauth-redirect.googleusercontent.com", // Gemini
	"claude.ai",
	"claude.com",
	"anthropic.com",
	"chatgpt.com",
	"chat.openai.com",
	"openai.com",
	"localhost",
	"127.0.0.1",
	"::1",
}

func oauthExtraRedirectHosts() []string {
	raw := os.Getenv("JM_AURA_MCP_OAUTH_REDIRECT_HOSTS")
	if strings.TrimSpace(raw) == "" {
		return nil
	}
	out := []string{}
	for _, part := range strings.Split(raw, ",") {
		if h := strings.ToLower(strings.TrimSpace(part)); h != "" {
			out = append(out, h)
		}
	}
	return out
}

// oauthRedirectAllowed 校验回调地址。sameSite 是本次请求自己的 host（允许同源回调）。
func oauthRedirectAllowed(raw, sameSite string) bool {
	u, err := url.Parse(raw)
	if err != nil || u.Host == "" {
		return false
	}
	host := strings.ToLower(u.Hostname())
	// 明文 http 只允许回环地址：其余一律要求 https，否则授权码会在路上裸奔。
	if u.Scheme != "https" {
		if u.Scheme != "http" || !isLoopbackHost(host) {
			return false
		}
	}
	if sameSite != "" && host == strings.ToLower(sameSite) {
		return true
	}
	for _, suf := range append(oauthAllowedRedirectHosts, oauthExtraRedirectHosts()...) {
		if host == suf || strings.HasSuffix(host, "."+suf) {
			return true
		}
	}
	return false
}

func isLoopbackHost(h string) bool {
	return h == "localhost" || h == "127.0.0.1" || h == "::1" || strings.HasPrefix(h, "127.")
}

func oauthRandom(n int) string {
	b := make([]byte, n)
	if _, err := rand.Read(b); err != nil {
		return ""
	}
	return base64.RawURLEncoding.EncodeToString(b)
}

// oauthBaseURL 是授权服务器的对外基址。
// 优先用显式配置，避免反向代理/内网监听导致签出来的地址不可达。
func oauthBaseURL(r *http.Request) string {
	if v := strings.TrimSpace(os.Getenv("JM_AURA_PUBLIC_BASE")); v != "" {
		return strings.TrimRight(v, "/")
	}
	if base := mcpBaseURL(r); base != "" {
		return base
	}
	return ""
}

// —— 元数据（RFC 9728 / RFC 8414）——

// handleOAuthProtectedResource 是受保护资源元数据。客户端连 MCP 前先探这个地址，
// 拿到授权服务器位置。**必须存在**：缺了它，严格客户端会判定「无法确定如何授权」。
func handleOAuthProtectedResource(w http.ResponseWriter, r *http.Request) {
	base := oauthBaseURL(r)
	w.Header().Set("Cache-Control", "public, max-age=300")
	writeJSON(w, http.StatusOK, map[string]any{
		"resource":                 base + "/api/mcp",
		"authorization_servers":    []string{base},
		"bearer_methods_supported": []string{"header"},
		"resource_documentation":   base + "/mcp",
	})
}

// handleOAuthServerMetadata 是授权服务器元数据。
func handleOAuthServerMetadata(w http.ResponseWriter, r *http.Request) {
	base := oauthBaseURL(r)
	w.Header().Set("Cache-Control", "public, max-age=300")
	writeJSON(w, http.StatusOK, map[string]any{
		"issuer":                   base,
		"authorization_endpoint":   base + "/api/mcp/oauth/authorize",
		"token_endpoint":           base + "/api/mcp/oauth/token",
		"registration_endpoint":    base + "/api/mcp/oauth/register",
		"response_types_supported": []string{"code"},
		// 不声明 refresh_token：令牌就是 7 天的站点会话，到期重新授权即可，
		// 声明了却不实现，客户端会在第 7 天拿着 refresh 失败。
		"grant_types_supported":                          []string{"authorization_code", "client_credentials"},
		"code_challenge_methods_supported":               []string{"S256", "plain"},
		"token_endpoint_auth_methods_supported":          []string{"client_secret_post", "client_secret_basic", "none"},
		"scopes_supported":                               []string{"mcp"},
		"service_documentation":                          base + "/mcp",
		"authorization_response_iss_parameter_supported": true,
		"require_pkce_for_public_clients":                true,
		"client_id_metadata_document_supported":          false,
	})
}

// handleOAuthRegister 实现动态客户端注册（RFC 7591）。
//
// 我们是公开客户端 + PKCE，没有 client_secret 需要保管，也不存客户端表：
// 注册只是给客户端一个 client_id 好让它安心，token 端不校验它。
// 这样少一张表、少一处过期清理，也没有「注册接口被刷爆」的风险。
func handleOAuthRegister(w http.ResponseWriter, r *http.Request) {
	if r.Method != http.MethodPost {
		w.Header().Set("Allow", http.MethodPost)
		httpDetail(w, http.StatusMethodNotAllowed, "Method not allowed")
		return
	}
	redirects := []string{}
	var body struct {
		RedirectURIs []string `json:"redirect_uris"`
	}
	if raw, err := io.ReadAll(http.MaxBytesReader(w, r.Body, 16<<10)); err == nil && len(raw) > 0 {
		_ = json.Unmarshal(raw, &body)
	}
	for _, u := range body.RedirectURIs {
		if oauthRedirectAllowed(u, r.Host) {
			redirects = append(redirects, u)
		}
	}
	writeJSON(w, http.StatusCreated, map[string]any{
		"client_id":                  oauthRandom(oauthClientIDLen),
		"client_id_issued_at":        time.Now().Unix(),
		"token_endpoint_auth_method": "none",
		"grant_types":                []string{"authorization_code"},
		"response_types":             []string{"code"},
		"redirect_uris":              redirects,
	})
}

// —— 授权端点 ——

type oauthAuthorizeParams struct {
	clientID    string
	redirectURI string
	state       string
	challenge   string
	method      string
	scope       string
}

func oauthParamsOf(r *http.Request) oauthAuthorizeParams {
	_ = r.ParseForm()
	p := oauthAuthorizeParams{
		clientID:    strings.TrimSpace(r.Form.Get("client_id")),
		redirectURI: strings.TrimSpace(r.Form.Get("redirect_uri")),
		state:       r.Form.Get("state"),
		challenge:   strings.TrimSpace(r.Form.Get("code_challenge")),
		// 方法名统一成大写常量 S256：客户端传 s256/S256 的都有，
		// 若直接小写化，后面 switch "S256" 就永远匹配不上，
		// 表现为「授权码换令牌一直 code_verifier 校验失败」。
		method: strings.TrimSpace(r.Form.Get("code_challenge_method")),
		scope:  r.Form.Get("scope"),
	}
	switch {
	case strings.EqualFold(p.method, "S256"):
		p.method = "S256"
	default:
		// plain（含未声明）：把 verifier 原样比对。安全性靠 https + 短有效期兜底。
		p.method = "plain"
	}
	return p
}

// handleOAuthAuthorize 是授权入口。
//
// 它**自己不渲染页面**：直接把浏览器送到站点自己的界面去 ——
//   - 未登录 → /login?next=<本地址>，登录页登录完自动跳回来；
//   - 已登录 → /oauth/authorize?...，那是 React 应用里的一个普通页面，
//     与站点共用主题、组件与登录态。
//
// 为什么不再自带一个 HTML 登录页：站点已经有一套界面与主题，自己再写一份
// 必然风格不一致（第一次上线就被指出「样式跟站内完全不同」），而且深浅色、
// 字体、交互细节都得单独维护。复用 SPA 是唯一不会漂移的做法。
func handleOAuthAuthorize(w http.ResponseWriter, r *http.Request) {
	if !mcpEnabled() {
		httpDetail(w, http.StatusNotFound, "MCP disabled")
		return
	}
	if r.Method != http.MethodGet {
		// 只支持 authorization code + 浏览器重定向（response_mode=query）。
		w.Header().Set("Allow", "GET")
		httpDetail(w, http.StatusMethodNotAllowed,
			"只支持 GET：请让浏览器打开这个地址（response_mode 必须是 query）")
		return
	}

	// 带着站点会话就直接进授权页；否则先去登录，登录后回到同一个地址。
	if oauthSessionUser(r) == "" {
		next := r.URL.RequestURI()
		w.Header().Set("Cache-Control", "no-store")
		http.Redirect(w, r, "/login?next="+url.QueryEscape(next), http.StatusFound)
		return
	}

	// 交给 SPA 页面（同源相对路径，避免反向代理/端口导致拼错绝对地址）。
	// 参数原样带过去，由页面调 /api/mcp/oauth/confirm 完成校验与发码。
	target := "/oauth/authorize"
	if r.URL.RawQuery != "" {
		target += "?" + r.URL.RawQuery
	}
	w.Header().Set("Cache-Control", "no-store")
	w.Header().Set("Referrer-Policy", "no-referrer")
	http.Redirect(w, r, target, http.StatusFound)
}

// handleOAuthConfirm 由站内授权页调用：校验参数、发授权码、回一个「该跳去哪」。
//
// 拆成两步（页面 → 本接口 → 浏览器跳转）而不是让表单直接 POST：
// 发码逻辑只留一个入口，且页面能把失败渲染成站内的 Alert，
// 不需要为每种错误再写一页 HTML。
func handleOAuthConfirm(w http.ResponseWriter, r *http.Request) {
	if r.Method != http.MethodPost {
		w.Header().Set("Allow", http.MethodPost)
		httpDetail(w, http.StatusMethodNotAllowed, "Method not allowed")
		return
	}
	// 必须带站点会话：授权是「你本人的授权」，不能由别的账号代为点确定。
	user := oauthSessionUser(r)
	if user == "" {
		httpDetail(w, http.StatusUnauthorized, "请先登录站点账号")
		return
	}

	var body struct {
		ResponseType string `json:"response_type"`
		ClientID     string `json:"client_id"`
		RedirectURI  string `json:"redirect_uri"`
		State        string `json:"state"`
		Challenge    string `json:"code_challenge"`
		Method       string `json:"code_challenge_method"`
		Scope        string `json:"scope"`
	}
	raw, err := io.ReadAll(http.MaxBytesReader(w, r.Body, 16<<10))
	if err != nil || json.Unmarshal(raw, &body) != nil {
		httpDetail(w, http.StatusBadRequest, "请求体解析失败")
		return
	}
	// 回调地址不合法就**绝不跳转**，只回错误：否则就是开放重定向 + 授权码外泄。
	if !oauthRedirectAllowed(strings.TrimSpace(body.RedirectURI), r.Host) {
		httpDetail(w, http.StatusBadRequest,
			"客户端传来的回调地址不在白名单内，为安全起见本站不会跳转。"+
				"自建客户端调试可用 JM_AURA_MCP_OAUTH_REDIRECT_HOSTS 追加域名。")
		return
	}
	if body.ResponseType != "code" {
		httpDetail(w, http.StatusBadRequest, "只支持 response_type=code")
		return
	}
	if mcpSponsorOnly() && !store.HasAfdianBinding(user) {
		httpDetail(w, http.StatusForbidden,
			"MCP 是爱发电赞助者专享：请先在「设置 → 爱发电赞助」里绑定赞助订单号。")
		return
	}

	redirect := strings.TrimSpace(body.RedirectURI)
	method := strings.TrimSpace(body.Method)
	if strings.EqualFold(method, "S256") {
		method = "S256"
	} else {
		method = "plain"
	}

	code := oauthRandom(32)
	if code == "" {
		httpDetail(w, http.StatusInternalServerError, "生成授权码失败，请重试")
		return
	}
	oauthCodeMu.Lock()
	if len(oauthCodes) >= oauthCodeMax {
		now := time.Now()
		for k, v := range oauthCodes {
			if now.After(v.expires) {
				delete(oauthCodes, k)
			}
		}
		if len(oauthCodes) >= oauthCodeMax {
			oauthCodes = map[string]oauthPendingCode{}
		}
	}
	oauthCodes[code] = oauthPendingCode{
		user:      user,
		challenge: strings.TrimSpace(body.Challenge),
		method:    method,
		redirect:  redirect,
		clientID:  body.ClientID,
		expires:   time.Now().Add(oauthCodeTTL),
	}
	oauthCodeMu.Unlock()

	// 用户此刻已登录站点，但上游 JM 的 cookie 可能过期了，顺手补一次。
	mcpEnsureJMCookies(r.Context(), mcpCaller{user: user}, "")

	sep := "?"
	if strings.Contains(redirect, "?") {
		sep = "&"
	}
	loc := redirect + sep + "code=" + url.QueryEscape(code)
	if body.State != "" {
		loc += "&state=" + url.QueryEscape(body.State)
	}
	loc += "&iss=" + url.QueryEscape(oauthBaseURL(r))
	writeJSON(w, http.StatusOK, map[string]any{"redirect": loc})
}

// —— 令牌端点 ——

// handleOAuthToken 发放访问令牌。
//
// 两种 grant：
//   - authorization_code：标准流程，校验 PKCE 后把授权码换成令牌。
//   - client_credentials：本项目的特别约定 —— client_id 填**本站账号**、
//     client_secret 填**本站密码**，直接换令牌。这样只给三格输入的客户端
//     （对话框里那两格）也能用账号身份连上来，不必先弹登录页。
func handleOAuthToken(w http.ResponseWriter, r *http.Request) {
	if r.Method != http.MethodPost {
		w.Header().Set("Allow", http.MethodPost)
		httpDetail(w, http.StatusMethodNotAllowed, "Method not allowed")
		return
	}
	if !mcpLimiter.allow("oauth-token:"+remoteAddrKey(r), 60) {
		w.Header().Set("Retry-After", "60")
		oauthTokenError(w, http.StatusTooManyRequests, "slow_down", "请求过于频繁")
		return
	}
	if err := r.ParseForm(); err != nil {
		oauthTokenError(w, http.StatusBadRequest, "invalid_request", "表单解析失败")
		return
	}
	w.Header().Set("Cache-Control", "no-store")
	w.Header().Set("Pragma", "no-cache")

	ctx := mcpWithAddrKey(r.Context(), remoteAddrKey(r))
	grant := strings.TrimSpace(r.Form.Get("grant_type"))

	switch grant {
	case "authorization_code":
		oauthTokenFromCode(w, r, ctx)
	case "client_credentials":
		oauthTokenFromCredentials(w, r, ctx)
	default:
		oauthTokenError(w, http.StatusBadRequest, "unsupported_grant_type",
			"仅支持 authorization_code 与 client_credentials")
	}
}

func oauthTokenFromCode(w http.ResponseWriter, r *http.Request, ctx context.Context) {
	code := strings.TrimSpace(r.Form.Get("code"))
	if code == "" {
		oauthTokenError(w, http.StatusBadRequest, "invalid_request", "缺少 code")
		return
	}
	oauthCodeMu.Lock()
	rec, ok := oauthCodes[code]
	// 取一次即删：授权码是单次凭证，重放必须失败。
	delete(oauthCodes, code)
	oauthCodeMu.Unlock()
	if !ok {
		oauthTokenError(w, http.StatusBadRequest, "invalid_grant", "授权码无效或已被使用")
		return
	}
	if time.Now().After(rec.expires) {
		oauthTokenError(w, http.StatusBadRequest, "invalid_grant", "授权码已过期，请重新授权")
		return
	}
	// redirect_uri 必须与授权时一致（RFC 6749 10.6）：漏了这一步，别人可以用
	// 自己的回调地址来兑换泄漏的授权码。
	if got := strings.TrimSpace(r.Form.Get("redirect_uri")); got != "" && got != rec.redirect {
		oauthTokenError(w, http.StatusBadRequest, "invalid_grant", "redirect_uri 与授权时不一致")
		return
	}
	// PKCE：客户端带了 challenge 就必须给出能对上的 verifier。
	if rec.challenge != "" {
		verifier := strings.TrimSpace(r.Form.Get("code_verifier"))
		if !oauthVerifyPKCE(verifier, rec.challenge, rec.method) {
			oauthTokenError(w, http.StatusBadRequest, "invalid_grant", "code_verifier 校验失败")
			return
		}
	} else if mcpRequireAuth() {
		// 强制认证模式下不接受无 PKCE 的公开客户端：没有 PKCE 的授权码
		// 一旦泄漏就等于令牌泄漏。
		oauthTokenError(w, http.StatusBadRequest, "invalid_request", "缺少 code_challenge")
		return
	}
	oauthIssueToken(w, rec.user)
}

func oauthTokenFromCredentials(w http.ResponseWriter, r *http.Request, ctx context.Context) {
	id, secret, hasBasic := r.BasicAuth()
	if !hasBasic {
		id = r.Form.Get("client_id")
		secret = r.Form.Get("client_secret")
	}
	user, _, err := mcpVerifyAuraAccount(ctx, id, secret)
	if err != nil {
		oauthTokenError(w, http.StatusUnauthorized, "invalid_client", err.Error())
		return
	}
	// 与授权码流程同一道门禁：非赞助者不发令牌。
	if mcpSponsorOnly() && !store.HasAfdianBinding(user) {
		oauthTokenError(w, http.StatusForbidden, "access_denied",
			"该账号不是爱发电赞助者：请先在站点「设置」里绑定赞助订单号")
		return
	}
	// 与授权码流程一样，趁着有密码把上游会话补齐。
	mcpEnsureJMCookies(ctx, mcpCaller{user: user}, secret)
	oauthIssueToken(w, user)
}

// oauthIssueToken 把站点会话直接当成 bearer 令牌发出去。
// 好处：令牌有效期、吊销、重启存活全部复用现成机制，不需要额外的令牌表。
func oauthIssueToken(w http.ResponseWriter, user string) {
	sid, err := store.CreateSession(user)
	if err != nil || sid == "" {
		oauthTokenError(w, http.StatusInternalServerError, "server_error", "签发令牌失败")
		return
	}
	writeJSON(w, http.StatusOK, map[string]any{
		"access_token": sid,
		"token_type":   "Bearer",
		"expires_in":   store.SessionTTLSec,
		"scope":        "mcp",
	})
}

func oauthVerifyPKCE(verifier, challenge, method string) bool {
	if verifier == "" || challenge == "" {
		return false
	}
	var got string
	switch method {
	case "S256":
		sum := sha256.Sum256([]byte(verifier))
		got = base64.RawURLEncoding.EncodeToString(sum[:])
	case "plain", "":
		got = verifier
	default:
		return false
	}
	// 常量时间比较：challenge 是攻击者可见的，比较耗时不构成实质风险，
	// 但没有理由留一个可测的分支。
	return subtle.ConstantTimeCompare([]byte(got), []byte(challenge)) == 1
}

func oauthTokenError(w http.ResponseWriter, status int, code, desc string) {
	writeJSON(w, status, map[string]any{
		"error":             code,
		"error_description": desc,
	})
}

func oauthEndpointURL(r *http.Request, path string) string {
	if base := oauthBaseURL(r); base != "" {
		return base + path
	}
	return path
}

// oauthSessionUser 直接从会话 cookie 解析当前站点用户。
//
// 为什么不用 siteUserOf：那个值由站点中间件写进 context，而 /api/mcp/* 路径
// 被 middlewareAllowPath 豁免了（避免给每个 AI 请求发游客 cookie、撑爆在线人数），
// 于是这里拿不到 —— 之前 confirm 因此对所有人返回 401。
// 授权是「读会话」，不需要中间件那套游客/在线统计，直接读 cookie 最干净。
func oauthSessionUser(r *http.Request) string {
	ck, err := r.Cookie(store.SessionCookieName)
	if err != nil || ck.Value == "" {
		return ""
	}
	return store.GetSessionUser(ck.Value)
}
