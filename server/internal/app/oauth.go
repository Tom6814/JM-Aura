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
	"html"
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

// handleOAuthAuthorize 是登录 + 授权页。
//
// GET 出表单，POST 校验账号密码并发放授权码。表单是同源 POST，不依赖任何 cookie，
// 所以客户端所在的浏览器有没有登录过本站都不影响。
func handleOAuthAuthorize(w http.ResponseWriter, r *http.Request) {
	if !mcpEnabled() {
		httpDetail(w, http.StatusNotFound, "MCP disabled")
		return
	}
	// GET/POST 都要处理；别的动词一律 405。
	if r.Method != http.MethodGet && r.Method != http.MethodPost {
		w.Header().Set("Allow", "GET, POST")
		httpDetail(w, http.StatusMethodNotAllowed, "Method not allowed")
		return
	}
	p := oauthParamsOf(r)

	// 回调地址不合法就**绝不跳转**，只在本页报错：否则就是开放重定向 + 授权码外泄。
	if !oauthRedirectAllowed(p.redirectURI, r.Host) {
		oauthRenderError(w, http.StatusBadRequest,
			"回调地址不被允许",
			"客户端传来的 redirect_uri 不在白名单内，为安全起见本站不会跳转。"+
				"如果你在自建客户端里调试，可以用 JM_AURA_MCP_OAUTH_REDIRECT_HOSTS 追加域名。")
		return
	}
	if r.Form.Get("response_type") != "code" {
		oauthRenderError(w, http.StatusBadRequest, "不支持的授权类型",
			"本站只支持 response_type=code。")
		return
	}

	if r.Method == http.MethodGet {
		oauthRenderLogin(w, http.StatusOK, p, "", "")
		return
	}

	// POST：真校验账号密码。
	ctx := mcpWithAddrKey(r.Context(), remoteAddrKey(r))
	user, _, err := mcpVerifyAuraAccount(ctx, r.Form.Get("username"), r.Form.Get("password"))
	if err != nil {
		oauthRenderLogin(w, http.StatusUnauthorized, p, err.Error(), r.Form.Get("username"))
		return
	}
	// 账号对了但没绑定爱发电订单：在授权页就说清楚，不要发一个「能拿到但每次调用都被拒」
	// 的令牌 —— 那种失败对用户几乎无法自查。
	if mcpSponsorOnly() && !store.HasAfdianBinding(user) {
		oauthRenderError(w, http.StatusForbidden, "需要爱发电赞助",
			"MCP 是爱发电赞助者专享。请先用账号 "+user+" 登录站点，"+
				"在「设置 → 爱发电赞助」里绑定你的赞助订单号，然后回到这里重新授权。")
		return
	}

	// 手上正好有密码，顺手把上游会话补好，免得客户端刚授权就读不到收藏。
	mcpEnsureJMCookies(ctx, mcpCaller{user: user}, r.Form.Get("password"))

	code := oauthRandom(32)
	if code == "" {
		oauthRenderError(w, http.StatusInternalServerError, "生成授权码失败", "服务端随机源不可用，请重试。")
		return
	}
	oauthCodeMu.Lock()
	if len(oauthCodes) >= oauthCodeMax {
		// 先清过期的；仍满则整体丢弃 —— 授权码只活 5 分钟，丢一批最多少点一次授权。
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
		challenge: p.challenge,
		method:    p.method,
		redirect:  p.redirectURI,
		clientID:  p.clientID,
		expires:   time.Now().Add(oauthCodeTTL),
	}
	oauthCodeMu.Unlock()

	// 回跳时带上 iss（RFC 9207），客户端可据此防混流攻击。
	sep := "?"
	if strings.Contains(p.redirectURI, "?") {
		sep = "&"
	}
	loc := p.redirectURI + sep + "code=" + url.QueryEscape(code)
	if p.state != "" {
		loc += "&state=" + url.QueryEscape(p.state)
	}
	loc += "&iss=" + url.QueryEscape(oauthBaseURL(r))
	w.Header().Set("Cache-Control", "no-store")
	w.Header().Set("Referrer-Policy", "no-referrer")
	http.Redirect(w, r, loc, http.StatusFound)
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

// —— 页面渲染 ——

func oauthClientLabel(clientID string) string {
	if clientID == "" {
		return "一个 MCP 客户端"
	}
	if len(clientID) > 40 {
		clientID = clientID[:40] + "…"
	}
	return "「" + clientID + "」"
}

// oauthRenderLogin 输出登录页。手写 HTML 而不是上模板：整页几百字节，
// 引 html/template 只为拼一个表单不划算，而且这里每个插值都过了 html.EscapeString。
func oauthRenderLogin(w http.ResponseWriter, status int, p oauthAuthorizeParams, errMsg, username string) {
	host := ""
	if u, err := url.Parse(p.redirectURI); err == nil {
		host = u.Host
	}
	var b strings.Builder
	b.WriteString(`<!doctype html><html lang="zh-CN"><head><meta charset="utf-8">`)
	b.WriteString(`<meta name="viewport" content="width=device-width,initial-scale=1">`)
	b.WriteString(`<meta name="robots" content="noindex,nofollow">`)
	b.WriteString(`<title>授权登录 · JM-Aura</title><style>`)
	b.WriteString(`:root{color-scheme:light dark}`)
	b.WriteString(`*{box-sizing:border-box}`)
	b.WriteString(`body{margin:0;min-height:100vh;display:flex;align-items:center;justify-content:center;padding:24px;`)
	b.WriteString(`background:#F7F4FB;color:#1B1726;font:15px/1.6 -apple-system,BlinkMacSystemFont,"Segoe UI","PingFang SC","Microsoft YaHei",sans-serif}`)
	b.WriteString(`@media (prefers-color-scheme:dark){body{background:#131118;color:#EDE9F5}}`)
	b.WriteString(`.card{width:100%;max-width:370px;padding:28px;border-radius:16px;background:#fff;box-shadow:0 8px 32px rgba(0,0,0,.10)}`)
	b.WriteString(`@media (prefers-color-scheme:dark){.card{background:#1D1A26;box-shadow:0 8px 32px rgba(0,0,0,.5)}}`)
	b.WriteString(`h1{margin:0 0 6px;font-size:19px;font-weight:650;letter-spacing:.01em}`)
	b.WriteString(`.sub{margin:0 0 20px;font-size:13.5px;opacity:.72}`)
	b.WriteString(`label{display:block;margin-bottom:14px;font-size:13px;opacity:.8}`)
	b.WriteString(`input{display:block;width:100%;margin-top:6px;padding:11px 12px;font-size:15px;border-radius:10px;`)
	b.WriteString(`border:1px solid rgba(128,128,128,.35);background:transparent;color:inherit;outline:none}`)
	b.WriteString(`input:focus{border-color:#9B6BFF;box-shadow:0 0 0 3px rgba(155,107,255,.18)}`)
	b.WriteString(`button{width:100%;margin-top:6px;padding:12px;font-size:15px;font-weight:600;border:0;border-radius:10px;`)
	b.WriteString(`background:#7B4DFF;color:#fff;cursor:pointer}`)
	b.WriteString(`button:hover{background:#6B3DEB}`)
	b.WriteString(`.err{margin:0 0 16px;padding:10px 12px;border-radius:10px;font-size:13px;`)
	b.WriteString(`background:rgba(255,86,86,.12);color:#C62828}`)
	b.WriteString(`@media (prefers-color-scheme:dark){.err{color:#FF9B9B}}`)
	b.WriteString(`.foot{margin:18px 0 0;font-size:12px;line-height:1.65;opacity:.6}`)
	b.WriteString(`.foot+.foot{margin-top:8px}`)
	b.WriteString(`</style></head><body><main class="card">`)
	b.WriteString(`<h1>授权登录</h1><p class="sub">`)
	b.WriteString(html.EscapeString(oauthClientLabel(p.clientID)))
	b.WriteString(` 请求以你的 JM-Aura 账号身份访问`)
	if host != "" {
		b.WriteString(`<br>回跳至 <b>`)
		b.WriteString(html.EscapeString(host))
		b.WriteString(`</b>`)
	}
	b.WriteString(`</p>`)
	if errMsg != "" {
		b.WriteString(`<p class="err">`)
		b.WriteString(html.EscapeString(errMsg))
		b.WriteString(`</p>`)
	}
	b.WriteString(`<form method="post" action="/api/mcp/oauth/authorize">`)
	for _, kv := range [][2]string{
		{"response_type", "code"},
		{"client_id", p.clientID},
		{"redirect_uri", p.redirectURI},
		{"state", p.state},
		{"code_challenge", p.challenge},
		{"code_challenge_method", p.method},
		{"scope", p.scope},
	} {
		if kv[1] == "" {
			continue
		}
		b.WriteString(`<input type="hidden" name="`)
		b.WriteString(html.EscapeString(kv[0]))
		b.WriteString(`" value="`)
		b.WriteString(html.EscapeString(kv[1]))
		b.WriteString(`">`)
	}
	b.WriteString(`<label>账号<input name="username" value="`)
	b.WriteString(html.EscapeString(username))
	b.WriteString(`" autocomplete="username" autocapitalize="none" autocorrect="off" spellcheck="false" required autofocus></label>`)
	b.WriteString(`<label>密码<input name="password" type="password" autocomplete="current-password" required></label>`)
	b.WriteString(`<button type="submit">授权并继续</button></form>`)
	b.WriteString(`<p class="foot">这是 JM-Aura 自己的登录页。密码只用于校验是否本人，不会交给客户端。</p>`)
	b.WriteString(`<p class="foot">授权后该客户端可读取你的收藏与阅读历史；若站点开放写操作，也能以你的身份发表评论。</p>`)
	b.WriteString(`</main></body></html>`)

	w.Header().Set("Content-Type", "text/html; charset=utf-8")
	w.Header().Set("Cache-Control", "no-store")
	// 登录页不该被任何页面嵌入，也不该把带参数的地址通过 Referer 带给第三方。
	w.Header().Set("X-Frame-Options", "DENY")
	w.Header().Set("Referrer-Policy", "no-referrer")
	w.Header().Set("Content-Security-Policy", "default-src 'none'; style-src 'unsafe-inline'; form-action 'self'; frame-ancestors 'none'")
	w.Header().Set("X-Content-Type-Options", "nosniff")
	w.WriteHeader(status)
	_, _ = w.Write([]byte(b.String()))
}

func oauthRenderError(w http.ResponseWriter, status int, title, detail string) {
	var b strings.Builder
	b.WriteString(`<!doctype html><html lang="zh-CN"><head><meta charset="utf-8">`)
	b.WriteString(`<meta name="viewport" content="width=device-width,initial-scale=1">`)
	b.WriteString(`<meta name="robots" content="noindex,nofollow"><title>授权失败 · JM-Aura</title><style>`)
	b.WriteString(`body{margin:0;min-height:100vh;display:flex;align-items:center;justify-content:center;padding:24px;`)
	b.WriteString(`background:#F7F4FB;color:#1B1726;font:15px/1.7 -apple-system,BlinkMacSystemFont,"Segoe UI","PingFang SC",sans-serif}`)
	b.WriteString(`@media (prefers-color-scheme:dark){body{background:#131118;color:#EDE9F5}}`)
	b.WriteString(`.box{max-width:420px;padding:26px;border-radius:14px;background:#fff;box-shadow:0 8px 32px rgba(0,0,0,.10)}`)
	b.WriteString(`@media (prefers-color-scheme:dark){.box{background:#1D1A26}}`)
	b.WriteString(`h1{margin:0 0 10px;font-size:17px}p{margin:0;font-size:13.5px;opacity:.72}`)
	b.WriteString(`</style></head><body><div class="box"><h1>`)
	b.WriteString(html.EscapeString(title))
	b.WriteString(`</h1><p>`)
	b.WriteString(html.EscapeString(detail))
	b.WriteString(`</p></div></body></html>`)
	w.Header().Set("Content-Type", "text/html; charset=utf-8")
	w.Header().Set("Cache-Control", "no-store")
	w.Header().Set("Referrer-Policy", "no-referrer")
	w.Header().Set("X-Frame-Options", "DENY")
	w.WriteHeader(status)
	_, _ = w.Write([]byte(b.String()))
}

// oauthEndpointURL 拼出绝对地址；拿不到 host 时回落相对路径（页面自会处理）。
func oauthEndpointURL(r *http.Request, path string) string {
	if base := oauthBaseURL(r); base != "" {
		return base + path
	}
	return path
}
