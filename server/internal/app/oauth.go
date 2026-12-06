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
//
// 这两页是**站点之外唯一的对外 HTML**，所以样式必须与站点同一套语言：
// 墨韵纸感的暖色表面、衬线标题、4px 品牌渐变条、圆角卡片。
// 手写 HTML 而不是上模板：整页几百字节，引 html/template 只为拼一个表单不划算，
// 而且这里每个插值都过了 html.EscapeString，风险面比模板引擎更小。
//
// 颜色直接抄 frontend-react/src/theme.ts 的 M3 令牌（浅/深两套），
// 不引 CSS 变量之外的任何依赖 —— 这页要在任何 MCP 客户端的内置浏览器里跑起来。

const oauthPageCSS = `
:root{
  color-scheme:light dark;
  --surface:#F7EEDD;--paper:#F2E8D5;--on-surface:#221A14;--on-variant:#52443A;
  --outline:#D8C2B4;--primary:#825500;--on-primary:#FFFFFF;
  --error:#BA1A1A;--error-bg:#FFDAD6;--hover:rgba(34,26,20,.05);
  --brand:linear-gradient(135deg,#FFB74D 0%,#FB8C00 50%,#F4511E 100%);
  --serif:"Noto Serif SC","Source Han Serif SC","Songti SC",SimSun,Georgia,serif;
  --sans:'Inter','SF Pro Text',-apple-system,BlinkMacSystemFont,'Segoe UI','Noto Sans SC','PingFang SC','Microsoft YaHei',sans-serif;
}
@media (prefers-color-scheme:dark){
  :root{--surface:#1E1812;--paper:#241D16;--on-surface:#EDE0DC;--on-variant:#D0C3BB;
  --outline:#4E433B;--primary:#FFB74D;--on-primary:#4A2C00;
  --error:#F2B8B5;--error-bg:#4A1F1B;--hover:rgba(255,255,255,.06);}
}
*{box-sizing:border-box}
body{margin:0;min-height:100vh;display:flex;align-items:center;justify-content:center;
  padding:24px 18px;background:var(--surface);color:var(--on-surface);
  font:15px/1.6 var(--sans);
  background-image:radial-gradient(120% 80% at 50% 0%,rgba(251,140,0,.10),transparent 62%);}
.card{width:100%;max-width:420px;background:var(--paper);border:1px solid var(--outline);
  border-radius:28px;overflow:hidden;box-shadow:0 10px 30px rgba(0,0,0,.08)}
@media (prefers-color-scheme:dark){.card{box-shadow:0 10px 30px rgba(0,0,0,.5)}}
.stripe{height:4px;background:var(--brand)}
.body{padding:26px 24px 20px}
h1{margin:0;font-family:var(--serif);font-size:22px;font-weight:600;letter-spacing:.02em;text-align:center}
.sub{margin:5px 0 0;font-size:13.5px;color:var(--on-variant);text-align:center}
.who{margin:18px 0 0;padding:12px 14px;border-radius:16px;background:var(--hover);
  font-size:12.5px;line-height:1.75;color:var(--on-variant)}
.who b{color:var(--on-surface);font-weight:600;word-break:break-all}
.err{margin:16px 0 0;padding:11px 13px;border-radius:14px;background:var(--error-bg);
  color:var(--error);font-size:13px}
label{display:block;margin-top:14px;font-size:12.5px;color:var(--on-variant)}
input{display:block;width:100%;margin-top:6px;padding:12px 13px;font-size:15px;font-family:inherit;
  color:var(--on-surface);background:transparent;border:1px solid var(--outline);
  border-radius:14px;outline:none;-webkit-appearance:none;appearance:none}
input:focus{border-color:var(--primary);box-shadow:0 0 0 3px rgba(251,140,0,.20)}
button{width:100%;margin-top:20px;padding:13px;font-size:15px;font-weight:600;font-family:inherit;
  border:0;border-radius:16px;background:var(--primary);color:var(--on-primary);cursor:pointer}
button:hover{filter:brightness(1.06)}
button:active{filter:brightness(.96)}
.foot{margin:14px 0 0;font-size:11.5px;line-height:1.75;color:var(--on-variant);opacity:.92}
.foot+.foot{margin-top:8px}
.foot a{color:inherit}
`

// oauthPageCSSHeaders 是所有授权页共用的响应头。
//
// 关键点：**不要设 form-action**。
// 授权页的表单提交会 302 回客户端，而 Chrome 把「表单提交后的重定向」也纳入
// form-action 检查 —— 设成 'self' 时回跳 code.googleusercontent.com 会被直接拦掉，
// 现象是「点了登录没有任何反应」（控制台报 form-action 违规）。
// 这个教训是实测出来的，别为「看起来更严」把它加回来。
func oauthPageCSSHeaders(w http.ResponseWriter) {
	w.Header().Set("X-Frame-Options", "DENY")
	w.Header().Set("Referrer-Policy", "no-referrer")
	w.Header().Set("Content-Security-Policy",
		"default-src 'none'; style-src 'unsafe-inline'; img-src 'self' data:; base-uri 'none'; frame-ancestors 'none'")
	w.Header().Set("X-Content-Type-Options", "nosniff")
	w.Header().Set("Cache-Control", "no-store")
}

func oauthClientLabel(clientID string) string {
	if clientID == "" {
		return "一个 MCP 客户端"
	}
	if len(clientID) > 40 {
		clientID = clientID[:40] + "…"
	}
	return "「" + clientID + "」"
}

// oauthRenderLogin 输出登录 + 授权页。
func oauthRenderLogin(w http.ResponseWriter, status int, p oauthAuthorizeParams, errMsg, username string) {
	host := ""
	if u, err := url.Parse(p.redirectURI); err == nil {
		host = u.Host
	}
	var b strings.Builder
	b.WriteString(`<!doctype html><html lang="zh-CN"><head><meta charset="utf-8">`)
	b.WriteString(`<meta name="viewport" content="width=device-width,initial-scale=1,viewport-fit=cover">`)
	b.WriteString(`<meta name="color-scheme" content="light dark">`)
	b.WriteString(`<meta name="robots" content="noindex,nofollow">`)
	b.WriteString(`<title>授权登录 · JM-Aura</title><style>`)
	b.WriteString(oauthPageCSS)
	b.WriteString(`</style></head><body><main class="card"><div class="stripe"></div><div class="body">`)
	b.WriteString(`<h1>JM-Aura</h1><p class="sub">授权登录</p>`)
	b.WriteString(`<div class="who">`)
	b.WriteString(html.EscapeString(oauthClientLabel(p.clientID)))
	b.WriteString(` 请求以你的站点账号身份访问`)
	if host != "" {
		b.WriteString(`<br>授权后返回 <b>`)
		b.WriteString(html.EscapeString(host))
		b.WriteString(`</b>`)
	}
	b.WriteString(`</div>`)
	if errMsg != "" {
		b.WriteString(`<p class="err">`)
		b.WriteString(html.EscapeString(errMsg))
		b.WriteString(`</p>`)
	}
	// novalidate：不依赖浏览器原生校验气泡（各客户端内置浏览器表现不一），
	// 空值交给服务端回一句人话。
	b.WriteString(`<form method="post" action="/api/mcp/oauth/authorize" novalidate>`)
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
	b.WriteString(`<p class="foot">这是站点的登录页：密码只用于校验是否本人，不会交给客户端。</p>`)
	b.WriteString(`<p class="foot">授权后该客户端可读取你的收藏与阅读历史；若站点开放写操作，也能以你的身份发表评论。</p>`)
	b.WriteString(`</div></main></body></html>`)

	oauthPageCSSHeaders(w)
	w.Header().Set("Content-Type", "text/html; charset=utf-8")
	w.WriteHeader(status)
	_, _ = w.Write([]byte(b.String()))
}

// oauthRenderError 输出与授权页同款的错误页。
func oauthRenderError(w http.ResponseWriter, status int, title, detail string) {
	var b strings.Builder
	b.WriteString(`<!doctype html><html lang="zh-CN"><head><meta charset="utf-8">`)
	b.WriteString(`<meta name="viewport" content="width=device-width,initial-scale=1,viewport-fit=cover">`)
	b.WriteString(`<meta name="color-scheme" content="light dark">`)
	b.WriteString(`<meta name="robots" content="noindex,nofollow"><title>`)
	b.WriteString(html.EscapeString(title))
	b.WriteString(` · JM-Aura</title><style>`)
	b.WriteString(oauthPageCSS)
	b.WriteString(`</style></head><body><main class="card"><div class="stripe"></div><div class="body">`)
	b.WriteString(`<h1>`)
	b.WriteString(html.EscapeString(title))
	b.WriteString(`</h1><p class="sub">`)
	b.WriteString(html.EscapeString(detail))
	b.WriteString(`</p><p class="foot">可以直接关闭这个页面，回到你的 AI 客户端重试。</p>`)
	b.WriteString(`</div></main></body></html>`)

	oauthPageCSSHeaders(w)
	w.Header().Set("Content-Type", "text/html; charset=utf-8")
	w.WriteHeader(status)
	_, _ = w.Write([]byte(b.String()))
}

func oauthEndpointURL(r *http.Request, path string) string {
	if base := oauthBaseURL(r); base != "" {
		return base + path
	}
	return path
}
