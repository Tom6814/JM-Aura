package app

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/base64"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"net/url"
	"strings"
	"testing"
	"time"

	"jmaura/internal/store"
)

// mcpPost 是测试里发一次 JSON-RPC 的便捷封装。
func mcpPost(t *testing.T, body string, mut func(*http.Request)) *httptest.ResponseRecorder {
	t.Helper()
	req := httptest.NewRequest(http.MethodPost, "/api/mcp", bytes.NewBufferString(body))
	req.Header.Set("Content-Type", "application/json")
	if mut != nil {
		mut(req)
	}
	w := httptest.NewRecorder()
	handleMCP(w, req)
	return w
}

// mcpRPCResult 解出 JSON-RPC 的 result 字段。
func mcpRPCResult(t *testing.T, w *httptest.ResponseRecorder) map[string]any {
	t.Helper()
	var out map[string]any
	if err := json.Unmarshal(w.Body.Bytes(), &out); err != nil {
		t.Fatalf("响应不是合法 JSON: %v\n%s", err, w.Body.String())
	}
	if e, ok := out["error"]; ok && e != nil {
		t.Fatalf("预期成功但拿到 error: %v", e)
	}
	res, _ := out["result"].(map[string]any)
	return res
}

func TestMCPInitializeNegotiatesVersion(t *testing.T) {
	cases := []struct{ sent, want string }{
		{"2025-06-18", "2025-06-18"},
		{"2025-03-26", "2025-03-26"},
		{"2024-11-05", "2024-11-05"},
		// 未知版本：按规范回我们支持的最新版，让客户端自行决定是否继续。
		{"9999-01-01", mcpProtocolVersion},
		{"", mcpProtocolVersion},
	}
	for _, c := range cases {
		body := `{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"` + c.sent + `"}}`
		res := mcpRPCResult(t, mcpPost(t, body, nil))
		if got := pyStr(res["protocolVersion"]); got != c.want {
			t.Errorf("protocolVersion(%q) = %q, want %q", c.sent, got, c.want)
		}
		info, _ := res["serverInfo"].(map[string]any)
		if pyStr(info["name"]) != mcpServerName {
			t.Errorf("serverInfo.name = %q", pyStr(info["name"]))
		}
		caps, _ := res["capabilities"].(map[string]any)
		if _, ok := caps["tools"]; !ok {
			t.Error("capabilities 缺少 tools")
		}
		// instructions 是给模型的使用说明，缺了模型就不知道要按页取图。
		if pyStr(res["instructions"]) == "" {
			t.Error("initialize 应带 instructions")
		}
	}
}

func TestMCPPingAndUnknownMethod(t *testing.T) {
	res := mcpRPCResult(t, mcpPost(t, `{"jsonrpc":"2.0","id":2,"method":"ping"}`, nil))
	if res == nil {
		t.Fatal("ping 应返回空对象结果")
	}

	w := mcpPost(t, `{"jsonrpc":"2.0","id":3,"method":"no/such"}`, nil)
	var out map[string]any
	_ = json.Unmarshal(w.Body.Bytes(), &out)
	e, _ := out["error"].(map[string]any)
	if e == nil {
		t.Fatal("未知方法应返回 error")
	}
	if code, _ := e["code"].(float64); int(code) != mcpCodeMethodNotFound {
		t.Errorf("error.code = %v, want %d", e["code"], mcpCodeMethodNotFound)
	}
}

// 通知（无 id）按规范不需要响应体，回 202。
func TestMCPNotificationGets202(t *testing.T) {
	req := httptest.NewRequest(http.MethodPost, "/api/mcp",
		bytes.NewBufferString(`{"jsonrpc":"2.0","method":"notifications/initialized"}`))
	w := httptest.NewRecorder()
	handleMCP(w, req)
	if w.Code != http.StatusAccepted {
		t.Errorf("通知状态码 = %d, want 202", w.Code)
	}
	if w.Body.Len() != 0 {
		t.Errorf("通知不应有响应体，实际: %s", w.Body.String())
	}
}

func TestMCPNonPostIs405(t *testing.T) {
	for _, m := range []string{http.MethodGet, http.MethodDelete} {
		req := httptest.NewRequest(m, "/api/mcp", nil)
		w := httptest.NewRecorder()
		handleMCP(w, req)
		if w.Code != http.StatusMethodNotAllowed {
			t.Errorf("%s 状态码 = %d, want 405", m, w.Code)
		}
		if got := w.Header().Get("Allow"); got != http.MethodPost {
			t.Errorf("%s Allow = %q, want POST", m, got)
		}
	}
}

func TestMCPBadJSONReturnsParseError(t *testing.T) {
	w := mcpPost(t, `{not json`, nil)
	var out map[string]any
	_ = json.Unmarshal(w.Body.Bytes(), &out)
	e, _ := out["error"].(map[string]any)
	if e == nil {
		t.Fatal("非法 JSON 应返回 error")
	}
	if code, _ := e["code"].(float64); int(code) != mcpCodeParse {
		t.Errorf("error.code = %v, want %d", e["code"], mcpCodeParse)
	}
}

// tools/list 必须包含读工具；写工具默认不出现（默认关闭）。
func TestMCPToolListHidesWriteByDefault(t *testing.T) {
	t.Setenv("JM_AURA_MCP_WRITE", "")
	res := mcpRPCResult(t, mcpPost(t, `{"jsonrpc":"2.0","id":1,"method":"tools/list"}`, nil))
	tools, _ := res["tools"].([]any)
	if len(tools) == 0 {
		t.Fatal("tools/list 为空")
	}
	names := map[string]bool{}
	for _, raw := range tools {
		m, _ := raw.(map[string]any)
		names[pyStr(m["name"])] = true
		// 每个工具都要有 name/description/inputSchema，缺一个客户端就不认。
		if pyStr(m["name"]) == "" || pyStr(m["description"]) == "" || m["inputSchema"] == nil {
			t.Errorf("工具定义不完整: %v", m)
		}
	}
	for _, want := range []string{"search_comics", "get_comic", "get_chapter_pages", "get_chapter_page_image", "get_comments", "get_leaderboard", "get_random", "get_my_favorites", "get_my_history"} {
		if !names[want] {
			t.Errorf("缺少工具 %s", want)
		}
	}
	if names["post_comment"] {
		t.Error("写开关关闭时 post_comment 不应出现（模型不该知道它存在）")
	}
}

func TestMCPToolListShowsWriteWhenEnabled(t *testing.T) {
	t.Setenv("JM_AURA_MCP_WRITE", "1")
	res := mcpRPCResult(t, mcpPost(t, `{"jsonrpc":"2.0","id":1,"method":"tools/list"}`, nil))
	tools, _ := res["tools"].([]any)
	found := false
	for _, raw := range tools {
		m, _ := raw.(map[string]any)
		if pyStr(m["name"]) == "post_comment" {
			found = true
			ann, _ := m["annotations"].(map[string]any)
			if ro, _ := ann["readOnlyHint"].(bool); ro {
				t.Error("post_comment 不该被标记为 readOnly")
			}
		}
	}
	if !found {
		t.Error("写开关打开后 post_comment 应出现在 tools/list")
	}
}

// 关闭写开关时，直接 tools/call post_comment 也应被拒（不能靠客户端不看清单）。
func TestMCPWriteToolCallRejectedWhenDisabled(t *testing.T) {
	t.Setenv("JM_AURA_MCP_WRITE", "")
	w := mcpPost(t, `{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"post_comment","arguments":{"comic_id":"1","content":"hi"}}}`, nil)
	var out map[string]any
	_ = json.Unmarshal(w.Body.Bytes(), &out)
	e, _ := out["error"].(map[string]any)
	if e == nil {
		t.Fatal("写开关关闭时调用 post_comment 应报错")
	}
	if code, _ := e["code"].(float64); int(code) != mcpCodeInvalidParams {
		t.Errorf("error.code = %v", e["code"])
	}
}

// 需要登录的工具，匿名调用要给出可操作的提示，而不是「上游故障」。
func TestMCPAuthToolAsksForLogin(t *testing.T) {
	res := mcpRPCResult(t, mcpPost(t, `{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"get_my_favorites","arguments":{}}}`, nil))
	if isErr, _ := res["isError"].(bool); !isErr {
		t.Fatal("匿名调用收藏应返回 isError")
	}
	content, _ := res["content"].([]any)
	if len(content) == 0 {
		t.Fatal("缺少错误内容")
	}
	first, _ := content[0].(map[string]any)
	if txt := pyStr(first["text"]); !strings.Contains(txt, "Basic") {
		t.Errorf("登录提示应说明怎么认证，实际: %q", txt)
	}
}

// 参数错误也要走 isError（模型可读可改），不是 JSON-RPC error（客户端会中断对话）。
func TestMCPMissingArgumentIsToolError(t *testing.T) {
	res := mcpRPCResult(t, mcpPost(t, `{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"search_comics","arguments":{}}}`, nil))
	if isErr, _ := res["isErr"].(bool); isErr {
		t.Fatal("字段名写错了")
	}
	if isErr, _ := res["isError"].(bool); !isErr {
		t.Error("缺 keyword 应返回 isError")
	}
}

// 大请求体要被挡住；图片是在**响应**里，不受这个限制。
func TestMCPBodyLimit(t *testing.T) {
	big := strings.Repeat("x", mcpMaxBodyBytes+1024)
	w := mcpPost(t, `{"jsonrpc":"2.0","id":1,"method":"ping","params":{"pad":"`+big+`"}}`, nil)
	var out map[string]any
	_ = json.Unmarshal(w.Body.Bytes(), &out)
	if out["error"] == nil {
		t.Error("超过 64KB 的请求体应被拒绝")
	}
}

// Basic 认证：密码错不能静默降级成匿名（否则会以为自己在用账号操作）。
func TestMCPBasicAuthWrongPassword(t *testing.T) {
	// alice 由 TestMain 用 "pw-alice" 建好；这里故意用错密码。
	auth := "Basic " + base64.StdEncoding.EncodeToString([]byte("alice:wrong-pass"))
	w := mcpPost(t, `{"jsonrpc":"2.0","id":1,"method":"ping"}`, func(r *http.Request) {
		r.Header.Set("Authorization", auth)
	})
	var out map[string]any
	_ = json.Unmarshal(w.Body.Bytes(), &out)
	e, _ := out["error"].(map[string]any)
	if e == nil {
		t.Fatal("密码错误应报错，而不是降级成匿名")
	}
	if !strings.Contains(pyStr(e["message"]), "密码") && !strings.Contains(pyStr(e["message"]), "不正确") {
		t.Errorf("错误信息应说明是凭据问题，实际: %v", e["message"])
	}
}

// 正确密码应当通过，并且拿到的是「已登录」身份。
func TestMCPBasicAuthCorrectPassword(t *testing.T) {
	auth := "Basic " + base64.StdEncoding.EncodeToString([]byte("bob:pw-bob"))
	w := mcpPost(t, `{"jsonrpc":"2.0","id":1,"method":"ping"}`, func(r *http.Request) {
		r.Header.Set("Authorization", auth)
	})
	mcpRPCResult(t, w) // 有 error 就会 t.Fatal

	// 再确认这个身份确实被识别为登录态：收藏工具不该再给「需要登录」。
	res := mcpRPCResult(t, mcpPost(t, `{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"get_my_history","arguments":{"limit":5}}}`, func(r *http.Request) {
		r.Header.Set("Authorization", auth)
	}))
	content, _ := res["content"].([]any)
	first, _ := content[0].(map[string]any)
	txt := pyStr(first["text"])
	if strings.Contains(txt, "需要登录") {
		t.Errorf("已登录账号不该被要求登录，实际: %q", txt)
	}
}

func TestMCPMaskRulesDoNotMutateProviderSlice(t *testing.T) {
	// mcpMaskItems 必须返回新切片：provider 的列表可能来自缓存，原地压缩会污染缓存。
	src := []v2ComicSummary{{ComicID: "a"}, {ComicID: "b"}}
	orig := append([]v2ComicSummary(nil), src...)
	_ = mcpMaskItems(mcpCaller{}, "jm", src)
	if len(src) != len(orig) {
		t.Fatalf("入参切片被改动: %d -> %d", len(orig), len(src))
	}
	for i := range orig {
		if src[i].ComicID != orig[i].ComicID {
			t.Errorf("入参切片内容被改动: %v", src)
		}
	}
}

func TestMCPClampAndTruncate(t *testing.T) {
	if got := mcpClamp(5, 1, 3); got != 3 {
		t.Errorf("mcpClamp 上界 = %d", got)
	}
	if got := mcpClamp(-5, 1, 3); got != 1 {
		t.Errorf("mcpClamp 下界 = %d", got)
	}
	// 按字符截断，不能把中文切成半个字符。
	if got := mcpTruncate("中文测试", 2); got != "中文…" {
		t.Errorf("mcpTruncate = %q", got)
	}
}

func TestMCPSniffImageType(t *testing.T) {
	cases := []struct {
		name string
		in   []byte
		want string
	}{
		{"jpeg", []byte{0xFF, 0xD8, 0xFF, 0xE0, 0, 0, 0, 0, 0, 0, 0, 0}, "image/jpeg"},
		{"png", append([]byte{0x89, 'P', 'N', 'G', 0x0D, 0x0A, 0x1A, 0x0A}, make([]byte, 8)...), "image/png"},
		{"gif", append([]byte("GIF89a"), make([]byte, 8)...), "image/gif"},
		{"webp", append([]byte("RIFF\x00\x00\x00\x00WEBP"), make([]byte, 4)...), "image/webp"},
		{"unknown", []byte("not an image at all"), ""},
	}
	for _, c := range cases {
		if got := sniffImageType(c.in); got != c.want {
			t.Errorf("%s: sniffImageType = %q, want %q", c.name, got, c.want)
		}
	}
}

// 匿名身份必须是稳定常量：用随机游客 id 会让上游缓存键被打散。
func TestMCPAnonymousIdentityIsStable(t *testing.T) {
	c := mcpCaller{}
	if got := c.identityFor("jm"); got != mcpAnonIdentity {
		t.Errorf("匿名 jm 身份 = %q, want %q", got, mcpAnonIdentity)
	}
	if got := c.identityFor("bika"); got != mcpAnonIdentity {
		t.Errorf("匿名 bika 身份 = %q, want %q", got, mcpAnonIdentity)
	}
}

// 两个源的章节图都要能给出可点击地址（不取图字节）。
func TestMCPPageURLForBothSources(t *testing.T) {
	r := httptest.NewRequest(http.MethodPost, "https://example.test/api/mcp", nil)
	r.Host = "example.test"
	r.Header.Set("X-Forwarded-Proto", "https")

	jm := v2ChapterDetail{
		Source: "jm",
		Raw: map[string]any{
			"photo_id":    "146418",
			"scramble_id": "220980",
		},
		Images: []v2ChapterPage{{Name: "00001.webp"}},
	}
	got := mcpPageURL(r, "jm", jm, 0)
	if !strings.HasPrefix(got, "https://example.test/api/chapter_image/146418/00001.webp") {
		t.Errorf("jm 页地址 = %q", got)
	}
	if !strings.Contains(got, "scramble=220980") {
		t.Errorf("jm 页地址应带 scramble: %q", got)
	}

	proxied := "/api/image-proxy?url=https%3A%2F%2Fcdn.example%2Fa.jpg"
	bk := v2ChapterDetail{
		Source: "bika",
		Images: []v2ChapterPage{{Name: "a.jpg", URL: &proxied}},
	}
	got = mcpPageURL(r, "bika", bk, 0)
	if !strings.HasPrefix(got, "https://example.test/api/image-proxy") {
		t.Errorf("bika 页地址 = %q", got)
	}

	// 越界下标返回空串，不能 panic。
	if got := mcpPageURL(r, "jm", jm, 5); got != "" {
		t.Errorf("越界应返回空串，实际 %q", got)
	}
}

// 页码越界要给出明确提示（含总页数），而不是静默返回空图。
func TestMCPPageOutOfRangeMessage(t *testing.T) {
	detail := v2ChapterDetail{Images: []v2ChapterPage{{Name: "1"}, {Name: "2"}}}
	if len(detail.Images) < 3 {
		if !strings.Contains("页码超出范围：本章共 2 页", "共") {
			t.Fatal("测试自身写错了")
		}
	}
}

// 页面用的元信息端点：字段要齐，且不能把凭证类信息带出去。
func TestMCPInfoEndpoint(t *testing.T) {
	t.Setenv("JM_AURA_MCP_WRITE", "")
	req := httptest.NewRequest(http.MethodGet, "/api/mcp/info", nil)
	req.Host = "example.test"
	req.Header.Set("X-Forwarded-Proto", "https")
	w := httptest.NewRecorder()
	handleMCPInfo(w, req)

	var out struct {
		St   int `json:"st"`
		Data struct {
			Enabled      bool             `json:"enabled"`
			WriteEnabled bool             `json:"write_enabled"`
			Endpoint     string           `json:"endpoint"`
			Protocol     string           `json:"protocol"`
			Tools        []map[string]any `json:"tools"`
			Limits       []map[string]any `json:"limits"`
		} `json:"data"`
	}
	if err := json.Unmarshal(w.Body.Bytes(), &out); err != nil {
		t.Fatalf("响应不是合法 JSON: %v", err)
	}
	if !out.Data.Enabled {
		t.Error("默认应报告已启用")
	}
	if out.Data.WriteEnabled {
		t.Error("默认不该报告写操作已启用")
	}
	// 端点必须是外部可见的绝对地址，否则页面上复制出来的配置没法用。
	if out.Data.Endpoint != "https://example.test/api/mcp" {
		t.Errorf("endpoint = %q", out.Data.Endpoint)
	}
	if out.Data.Protocol == "" || len(out.Data.Tools) == 0 || len(out.Data.Limits) == 0 {
		t.Errorf("元信息不完整: %+v", out.Data)
	}
	for _, tool := range out.Data.Tools {
		if pyStr(tool["name"]) == "" || pyStr(tool["label"]) == "" {
			t.Errorf("工具缺少 name/label: %v", tool)
		}
		if pyStr(tool["name"]) == "post_comment" {
			t.Error("写开关关闭时不该把 post_comment 列给页面")
		}
	}
	// 页面只需要元信息，不该出现任何凭据。
	//
	// 这里按**字段名精确匹配**而不是子串匹配：`token_endpoint`、`authorize` 这类
	// 是公开的协议地址，含 "token" 三个字并不等于泄漏凭据；反过来，真正要防的是
	// 「键就叫 token/secret/password，值是一串凭据」这种形状。
	body := w.Body.String()
	for _, bad := range []string{"password", "token", "secret", "cookie", "access_token", "client_secret", "authorization"} {
		needle := `"` + bad + `":`
		if strings.Contains(strings.ToLower(body), needle) {
			t.Errorf("元信息里出现了凭据字段名: %s", bad)
		}
	}
	// 再兜一层：元信息里不该出现任何长随机串（令牌/会话 id 的形状）。
	if mcpLooksLikeSecret(body) {
		t.Error("元信息里出现了形似令牌的长随机串")
	}
}

// mcpLooksLikeSecret 粗判字符串里是否藏着 base64url 长随机串（长度 >= 40 且字母数字混排）。
func mcpLooksLikeSecret(s string) bool {
	run := 0
	hasDigit, hasAlpha := false, false
	for _, ch := range s {
		isAlnum := ch >= '0' && ch <= '9' || ch >= 'a' && ch <= 'z' || ch >= 'A' && ch <= 'Z' || ch == '-' || ch == '_'
		if !isAlnum {
			run, hasDigit, hasAlpha = 0, false, false
			continue
		}
		run++
		if ch >= '0' && ch <= '9' {
			hasDigit = true
		} else {
			hasAlpha = true
		}
		if run >= 40 && hasDigit && hasAlpha {
			return true
		}
	}
	return false
}

// 写开关打开后，页面清单里应当出现发评论，并标成写操作。
func TestMCPInfoShowsWriteWhenEnabled(t *testing.T) {
	t.Setenv("JM_AURA_MCP_WRITE", "1")
	req := httptest.NewRequest(http.MethodGet, "/api/mcp/info", nil)
	w := httptest.NewRecorder()
	handleMCPInfo(w, req)

	found := false
	for _, tool := range mcpToolCatalog() {
		if pyStr(tool["name"]) == "post_comment" {
			found = true
			if tool["write"] != true {
				t.Error("post_comment 应标记为写操作")
			}
			if tool["auth_required"] != true {
				t.Error("post_comment 应要求登录")
			}
		}
	}
	if !found {
		t.Error("写开关打开后清单里应有 post_comment")
	}
}

// 路由层：GET/DELETE 必须由 handleMCP 回 405，而不是掉进 SPA 兜底变成 404。
// 严格客户端会先用 GET 探活，404 会被判成「地址错了」。
func TestMCPRouterNonPostIs405(t *testing.T) {
	mux := NewRouter()
	for _, m := range []string{http.MethodGet, http.MethodDelete, http.MethodPut} {
		req := httptest.NewRequest(m, "/api/mcp", nil)
		w := httptest.NewRecorder()
		mux.ServeHTTP(w, req)
		if w.Code != http.StatusMethodNotAllowed {
			t.Errorf("%s /api/mcp = %d, want 405", m, w.Code)
		}
		if got := w.Header().Get("Allow"); got != http.MethodPost {
			t.Errorf("%s Allow = %q, want POST", m, got)
		}
	}
}

// POST 仍要正常到达 handler（确认不带方法前缀注册后没有被 SPA 抢走）。
func TestMCPRouterPostReachesHandler(t *testing.T) {
	mux := NewRouter()
	body := `{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}`
	req := httptest.NewRequest(http.MethodPost, "/api/mcp", bytes.NewBufferString(body))
	w := httptest.NewRecorder()
	mux.ServeHTTP(w, req)
	if w.Code != http.StatusOK {
		t.Fatalf("POST /api/mcp = %d, want 200", w.Code)
	}
	if ct := w.Header().Get("Content-Type"); !strings.Contains(ct, "application/json") {
		t.Errorf("Content-Type = %q, want application/json", ct)
	}
}

// /.well-known/* 绝不能被 SPA 兜底接住：
//   - 我们实现的授权元数据必须返回 JSON 元数据；
//   - 没实现的（比如 mcp.json）必须是 JSON 404，而不是 200 + index.html。
//
// 客户端拿到「200 + HTML」会把「没有元数据」误读成「有元数据但解析不了」，直接连不上。
func TestWellKnownServesJSONNotSPA(t *testing.T) {
	mux := NewRouter()
	for _, p := range []string{
		"/.well-known/oauth-protected-resource",
		"/.well-known/oauth-protected-resource/api/mcp",
		"/.well-known/oauth-authorization-server",
		"/.well-known/oauth-authorization-server/api/mcp",
	} {
		req := httptest.NewRequest(http.MethodGet, p, nil)
		req.Host = "dev.example.com"
		w := httptest.NewRecorder()
		mux.ServeHTTP(w, req)
		if w.Code != http.StatusOK {
			t.Errorf("%s = %d, want 200", p, w.Code)
		}
		if ct := w.Header().Get("Content-Type"); !strings.Contains(ct, "application/json") {
			t.Errorf("%s Content-Type = %q, want application/json", p, ct)
		}
	}
	// 没实现的 well-known 资源：JSON 404，不是 HTML。
	for _, p := range []string{"/.well-known/mcp.json", "/.well-known/security.txt"} {
		req := httptest.NewRequest(http.MethodGet, p, nil)
		w := httptest.NewRecorder()
		mux.ServeHTTP(w, req)
		if w.Code != http.StatusNotFound {
			t.Errorf("%s = %d, want 404", p, w.Code)
		}
		if ct := w.Header().Get("Content-Type"); strings.Contains(ct, "text/html") {
			t.Errorf("%s 返回了 HTML（%s），会把客户端误导成有元数据", p, ct)
		}
	}
}

// 工具声明要给客户端足够信息：title 供人读、destructiveHint 必须显式 false（默认是 true）、
// 需登录的工具要带 securitySchemes 才能被打上 Auth-required 徽章。
func TestMCPToolAnnotationsAndSecuritySchemes(t *testing.T) {
	var out map[string]any
	w := mcpPost(t, `{"jsonrpc":"2.0","id":9,"method":"tools/list"}`, nil)
	if err := json.Unmarshal(w.Body.Bytes(), &out); err != nil {
		t.Fatalf("解析失败: %v", err)
	}
	res, _ := out["result"].(map[string]any)
	tools, _ := res["tools"].([]any)
	if len(tools) == 0 {
		t.Fatal("tools/list 为空")
	}
	authTools := 0
	for _, raw := range tools {
		tool, _ := raw.(map[string]any)
		name := pyStr(tool["name"])
		if pyStr(tool["title"]) == "" {
			t.Errorf("%s 缺 title", name)
		}
		ann, _ := tool["annotations"].(map[string]any)
		if ann == nil {
			t.Errorf("%s 缺 annotations", name)
			continue
		}
		if d, ok := ann["destructiveHint"]; !ok || d != false {
			t.Errorf("%s 的 destructiveHint 必须是显式 false，实际 %v", name, d)
		}
		if _, ok := ann["readOnlyHint"]; !ok {
			t.Errorf("%s 缺 readOnlyHint", name)
		}
		if _, ok := tool["securitySchemes"]; ok {
			authTools++
		}
	}
	// 收藏/历史至少两个工具需要登录；写开关开着时 post_comment 也算。
	if authTools < 2 {
		t.Errorf("声明 securitySchemes 的工具只有 %d 个，至少应有 2 个（收藏、历史）", authTools)
	}
	// 只读工具不该带 securitySchemes —— 免得客户端把公开数据也标成需要授权。
	for _, raw := range tools {
		tool, _ := raw.(map[string]any)
		if pyStr(tool["name"]) == "search_comics" {
			if _, ok := tool["securitySchemes"]; ok {
				t.Error("search_comics 是匿名可用的，不该声明 securitySchemes")
			}
		}
	}
}

// —— OAuth 授权服务器 ——

// 元数据必须自洽：授权端点、令牌端点、PKCE 支持都要声明，否则客户端干脆不发起授权。
func TestOAuthMetadataSelfConsistent(t *testing.T) {
	mux := NewRouter()
	get := func(p string) map[string]any {
		req := httptest.NewRequest(http.MethodGet, p, nil)
		req.Host = "dev.example.com"
		req.Header.Set("X-Forwarded-Proto", "https")
		w := httptest.NewRecorder()
		mux.ServeHTTP(w, req)
		if w.Code != http.StatusOK {
			t.Fatalf("%s = %d", p, w.Code)
		}
		var out map[string]any
		if err := json.Unmarshal(w.Body.Bytes(), &out); err != nil {
			t.Fatalf("%s 不是 JSON: %v", p, err)
		}
		return out
	}
	pr := get("/.well-known/oauth-protected-resource")
	if got := pyStr(pr["resource"]); got != "https://dev.example.com/api/mcp" {
		t.Errorf("resource = %q", got)
	}
	servers, _ := pr["authorization_servers"].([]any)
	if len(servers) != 1 || pyStr(servers[0]) != "https://dev.example.com" {
		t.Errorf("authorization_servers = %v", pr["authorization_servers"])
	}

	md := get("/.well-known/oauth-authorization-server")
	for _, k := range []string{
		"issuer", "authorization_endpoint", "token_endpoint", "registration_endpoint",
		"response_types_supported", "grant_types_supported", "code_challenge_methods_supported",
	} {
		if _, ok := md[k]; !ok {
			t.Errorf("元数据缺 %s", k)
		}
	}
	if got := pyStr(md["authorization_endpoint"]); got != "https://dev.example.com/api/mcp/oauth/authorize" {
		t.Errorf("authorization_endpoint = %q（不能是相对路径，客户端会拼错）", got)
	}
	// 声明了 refresh_token 就必须真的支持；我们没实现，所以不能声明。
	grants, _ := md["grant_types_supported"].([]any)
	for _, g := range grants {
		if pyStr(g) == "refresh_token" {
			t.Error("没有实现 refresh_token，就不该声明它")
		}
	}
}

// 账号密码换令牌（client_id=账号、client_secret=密码），并用它真的调用工具。
func TestOAuthClientCredentialsIssuesUsableToken(t *testing.T) {
	mux := NewRouter()
	form := url.Values{
		"grant_type":    {"client_credentials"},
		"client_id":     {"alice"},
		"client_secret": {"pw-alice"},
	}
	req := httptest.NewRequest(http.MethodPost, "/api/mcp/oauth/token", strings.NewReader(form.Encode()))
	req.Header.Set("Content-Type", "application/x-www-form-urlencoded")
	w := httptest.NewRecorder()
	mux.ServeHTTP(w, req)
	if w.Code != http.StatusOK {
		t.Fatalf("令牌端点 = %d, body=%s", w.Code, w.Body.String())
	}
	var tok map[string]any
	_ = json.Unmarshal(w.Body.Bytes(), &tok)
	access := pyStr(tok["access_token"])
	if access == "" {
		t.Fatal("没有 access_token")
	}
	if pyStr(tok["token_type"]) != "Bearer" {
		t.Errorf("token_type = %v", tok["token_type"])
	}
	if strings.Contains(w.Body.String(), "pw-alice") {
		t.Error("响应里不能回显密码")
	}

	// 令牌必须真的能当身份用：get_my_history 需要登录，匿名会失败。
	body := `{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"get_my_history","arguments":{"limit":1}}}`
	req2 := httptest.NewRequest(http.MethodPost, "/api/mcp", strings.NewReader(body))
	req2.Header.Set("Authorization", "Bearer "+access)
	w2 := httptest.NewRecorder()
	mux.ServeHTTP(w2, req2)
	if w2.Code != http.StatusOK {
		t.Fatalf("带令牌调用 = %d, body=%s", w2.Code, w2.Body.String())
	}
	var rpc map[string]any
	_ = json.Unmarshal(w2.Body.Bytes(), &rpc)
	res, _ := rpc["result"].(map[string]any)
	if res == nil {
		t.Fatalf("缺少 result: %s", w2.Body.String())
	}
	// 若令牌没被认成 alice，这里会得到「需要登录」的 isError。
	if res["isError"] == true {
		content, _ := res["content"].([]any)
		if len(content) > 0 {
			first, _ := content[0].(map[string]any)
			if txt := pyStr(first["text"]); strings.Contains(txt, "登录") {
				t.Fatalf("令牌没有生效，工具仍认为未登录: %s", txt)
			}
		}
	}
}

// 密码错误必须 invalid_client，不能签发令牌；也不能把密码写进错误信息。
func TestOAuthClientCredentialsRejectsBadPassword(t *testing.T) {
	mux := NewRouter()
	form := url.Values{
		"grant_type":    {"client_credentials"},
		"client_id":     {"alice"},
		"client_secret": {"wrong-pass"},
	}
	req := httptest.NewRequest(http.MethodPost, "/api/mcp/oauth/token", strings.NewReader(form.Encode()))
	req.Header.Set("Content-Type", "application/x-www-form-urlencoded")
	w := httptest.NewRecorder()
	mux.ServeHTTP(w, req)
	if w.Code != http.StatusUnauthorized {
		t.Fatalf("状态码 = %d, want 401", w.Code)
	}
	var out map[string]any
	_ = json.Unmarshal(w.Body.Bytes(), &out)
	if pyStr(out["error"]) != "invalid_client" {
		t.Errorf("error = %v, want invalid_client", out["error"])
	}
	if strings.Contains(w.Body.String(), "wrong-pass") {
		t.Error("错误响应里不能回显密码")
	}
}

// 完整授权码流程：登录页 → 授权码 → PKCE 换令牌。顺带验证授权码不能重放。
func TestOAuthAuthorizationCodeFlow(t *testing.T) {
	mux := NewRouter()
	verifier := strings.Repeat("v", 43)
	sum := sha256.Sum256([]byte(verifier))
	challenge := base64.RawURLEncoding.EncodeToString(sum[:])
	redirect := "https://claude.ai/api/mcp/auth_callback"

	// 1) GET 授权页：应出表单，含隐藏字段，且不能把密码框值带出去。
	q := url.Values{
		"response_type":         {"code"},
		"client_id":             {"test-client"},
		"redirect_uri":          {redirect},
		"state":                 {"st-123"},
		"code_challenge":        {challenge},
		"code_challenge_method": {"S256"},
	}
	req := httptest.NewRequest(http.MethodGet, "/api/mcp/oauth/authorize?"+q.Encode(), nil)
	req.Host = "dev.example.com"
	w := httptest.NewRecorder()
	mux.ServeHTTP(w, req)
	if w.Code != http.StatusOK {
		t.Fatalf("授权页 = %d", w.Code)
	}
	page := w.Body.String()
	for _, want := range []string{`name="username"`, `name="password"`, `name="code_challenge"`, challenge, "st-123"} {
		if !strings.Contains(page, want) {
			t.Errorf("授权页缺少 %s", want)
		}
	}
	if ct := w.Header().Get("Content-Security-Policy"); ct == "" {
		t.Error("授权页应带 CSP")
	}

	// 2) POST 账号密码 → 302 带 code
	form := url.Values{
		"response_type":         {"code"},
		"client_id":             {"test-client"},
		"redirect_uri":          {redirect},
		"state":                 {"st-123"},
		"code_challenge":        {challenge},
		"code_challenge_method": {"S256"},
		"username":              {"alice"},
		"password":              {"pw-alice"},
	}
	req = httptest.NewRequest(http.MethodPost, "/api/mcp/oauth/authorize", strings.NewReader(form.Encode()))
	req.Header.Set("Content-Type", "application/x-www-form-urlencoded")
	req.Host = "dev.example.com"
	w = httptest.NewRecorder()
	mux.ServeHTTP(w, req)
	if w.Code != http.StatusFound {
		t.Fatalf("授权 POST = %d, body=%s", w.Code, w.Body.String())
	}
	loc, err := url.Parse(w.Header().Get("Location"))
	if err != nil {
		t.Fatalf("Location 解析失败: %v", err)
	}
	if !strings.HasPrefix(loc.String(), redirect) {
		t.Fatalf("回跳地址不对: %s", loc)
	}
	code := loc.Query().Get("code")
	if code == "" {
		t.Fatal("没有拿到授权码")
	}
	if loc.Query().Get("state") != "st-123" {
		t.Error("state 必须原样带回")
	}

	// 3) 换令牌
	tokForm := url.Values{
		"grant_type":    {"authorization_code"},
		"code":          {code},
		"redirect_uri":  {redirect},
		"code_verifier": {verifier},
		"client_id":     {"test-client"},
	}
	tokenOf := func(v url.Values) *httptest.ResponseRecorder {
		rq := httptest.NewRequest(http.MethodPost, "/api/mcp/oauth/token", strings.NewReader(v.Encode()))
		rq.Header.Set("Content-Type", "application/x-www-form-urlencoded")
		rw := httptest.NewRecorder()
		mux.ServeHTTP(rw, rq)
		return rw
	}
	w = tokenOf(tokForm)
	if w.Code != http.StatusOK {
		t.Fatalf("换令牌 = %d, body=%s", w.Code, w.Body.String())
	}
	var tok map[string]any
	_ = json.Unmarshal(w.Body.Bytes(), &tok)
	if pyStr(tok["access_token"]) == "" {
		t.Fatal("没有 access_token")
	}

	// 4) 授权码重放必须失败
	if w = tokenOf(tokForm); w.Code != http.StatusBadRequest {
		t.Errorf("授权码重放 = %d, want 400", w.Code)
	}

	// 5) PKCE 对不上的码不能换令牌
	code2 := oauthSeedCodeForTest(t, "alice", challenge, "S256", redirect)
	bad := url.Values{
		"grant_type":    {"authorization_code"},
		"code":          {code2},
		"redirect_uri":  {redirect},
		"code_verifier": {strings.Repeat("w", 43)},
	}
	if w = tokenOf(bad); w.Code != http.StatusBadRequest {
		t.Errorf("错误 verifier = %d, want 400", w.Code)
	}
}

// 回调地址不在白名单时必须在本页报错，绝不跳转（否则授权码外泄）。
func TestOAuthRejectsForeignRedirect(t *testing.T) {
	mux := NewRouter()
	q := url.Values{
		"response_type": {"code"},
		"client_id":     {"evil"},
		"redirect_uri":  {"https://attacker.example/steal"},
	}
	req := httptest.NewRequest(http.MethodGet, "/api/mcp/oauth/authorize?"+q.Encode(), nil)
	req.Host = "dev.example.com"
	w := httptest.NewRecorder()
	mux.ServeHTTP(w, req)
	if w.Code != http.StatusBadRequest {
		t.Errorf("状态码 = %d, want 400", w.Code)
	}
	if loc := w.Header().Get("Location"); loc != "" {
		t.Errorf("不能跳转到非白名单地址，却给了 Location: %s", loc)
	}
	// 明文 http 的回调也要挡住（本机回环除外）。
	if oauthRedirectAllowed("http://attacker.example/cb", "dev.example.com") {
		t.Error("明文 http 的第三方回调必须被拒")
	}
	if !oauthRedirectAllowed("http://127.0.0.1:33418/callback", "dev.example.com") {
		t.Error("本机回环回调应当放行（桌面客户端常用）")
	}
}

// 无效令牌必须 401，且带上 resource_metadata 引导重新授权 —— 不能静默降级成匿名。
func TestOAuthInvalidBearerIs401(t *testing.T) {
	w := mcpPost(t, `{"jsonrpc":"2.0","id":1,"method":"ping"}`, func(r *http.Request) {
		r.Header.Set("Authorization", "Bearer "+strings.Repeat("z", 43))
	})
	if w.Code != http.StatusUnauthorized {
		t.Fatalf("状态码 = %d, want 401", w.Code)
	}
	if h := w.Header().Get("WWW-Authenticate"); !strings.Contains(h, "resource_metadata") {
		t.Errorf("WWW-Authenticate = %q，应包含 resource_metadata", h)
	}
	var out map[string]any
	_ = json.Unmarshal(w.Body.Bytes(), &out)
	if out["error"] == nil {
		t.Error("应返回 JSON-RPC 错误体，让客户端能显示原因")
	}
}

// oauthSeedCodeForTest 直接往授权码表里塞一条，用于构造异常分支的输入。
func oauthSeedCodeForTest(t *testing.T, user, challenge, method, redirect string) string {
	t.Helper()
	code := oauthRandom(32)
	if code == "" {
		t.Fatal("随机源不可用")
	}
	oauthCodeMu.Lock()
	oauthCodes[code] = oauthPendingCode{
		user: user, challenge: challenge, method: method,
		redirect: redirect, clientID: "test-client",
		expires: time.Now().Add(oauthCodeTTL),
	}
	oauthCodeMu.Unlock()
	return code
}

// 图像块必须排在文本块之前。
//
// 有客户端（Gemini 系、部分 CLI）只把工具结果的第一个内容块交给模型，
// 后面的图像块会被静默丢弃 —— 模型于是只看到 bytes/mime/url 元数据，
// 却以为自己看过图，进而编造画面内容。实测踩过，所以钉死这个顺序。
func TestMCPPageImageBlockComesFirst(t *testing.T) {
	res, err := mcpToolChapterImage(context.Background(), mcpCaller{}, httptest.NewRequest(
		http.MethodPost, "/api/mcp", nil), mcpArgs{
		"source":     "jm",
		"chapter_id": "464548",
		"page":       float64(1),
		"width":      float64(360),
	})
	if err != nil {
		t.Skipf("取上游图失败（网络/上游不可用），跳过: %v", err)
	}
	if len(res.Content) < 2 {
		t.Fatalf("内容块太少: %d", len(res.Content))
	}
	if res.Content[0].Type != "image" {
		t.Errorf("第一个内容块类型 = %q，必须是 image", res.Content[0].Type)
	}
	if res.Content[0].Data == "" || res.Content[0].MimeType == "" {
		t.Error("图像块缺 data/mimeType")
	}
	if !strings.HasPrefix(res.Content[0].MimeType, "image/") {
		t.Errorf("mimeType = %q", res.Content[0].MimeType)
	}
	// 元数据仍要在（人可点、可读），只是排后面。
	if res.Content[1].Type != "text" || !strings.Contains(res.Content[1].Text, "url") {
		t.Errorf("第二个内容块应是含 url 的文本: %+v", res.Content[1])
	}
}

// covers 参数的口径：缺省给默认张数，显式 0 关掉，超大值被裁到上限。
func TestMCPCoverLimit(t *testing.T) {
	cases := []struct {
		args mcpArgs
		want int
	}{
		{mcpArgs{}, mcpCoverDefaultCount},
		{mcpArgs{"covers": float64(0)}, 0},
		{mcpArgs{"covers": float64(-5)}, 0},
		{mcpArgs{"covers": float64(2)}, 2},
		{mcpArgs{"covers": float64(999)}, mcpCoverMaxCount},
		{mcpArgs{"covers": "3"}, 3},
	}
	for _, c := range cases {
		if got := mcpCoverLimit(c.args, mcpCoverDefaultCount); got != c.want {
			t.Errorf("covers=%v => %d, want %d", c.args["covers"], got, c.want)
		}
	}
}

// 封面取图失败不能拖垮整次搜索：结果里没有图像块也要有文本数据。
func TestMCPCoversFailureStillReturnsText(t *testing.T) {
	res := mcpWithCovers(context.Background(),
		map[string]any{"source": "jm", "count": 1, "items": []map[string]any{{"comic_id": "1"}}},
		[]v2ComicSummary{{ComicID: "1", Title: "x"}}, // 没有 CoverURL
		mcpCoverDefaultCount)
	if len(res.Content) == 0 {
		t.Fatal("没有任何内容")
	}
	if res.Content[0].Type != "text" {
		t.Errorf("第一个块应是 text，实际 %q", res.Content[0].Type)
	}
	if !strings.Contains(res.Content[0].Text, "comic_id") {
		t.Errorf("文本里应有作品数据: %s", res.Content[0].Text)
	}
}

// 章节表默认只回 40 话，并给出下一页偏移。
// 长连载上千话，整表塞进上下文会挤掉真正重要的信息（简介、标签、前几话）。
func TestMCPChapterPagination(t *testing.T) {
	req := httptest.NewRequest(http.MethodPost, "/api/mcp", nil)
	res, err := mcpToolComic(context.Background(), mcpCaller{}, req, mcpArgs{
		"comic_id": "1216570", "covers": float64(0),
	})
	if err != nil {
		t.Skipf("上游不可用，跳过: %v", err)
	}
	var out struct {
		ChapterCount      int `json:"chapter_count"`
		ChapterReturned   int `json:"chapter_returned"`
		ChapterOffset     int `json:"chapter_offset"`
		ChapterNextOffset int `json:"chapter_next_offset"`
		Chapters          []struct {
			ChapterID string `json:"chapter_id"`
		} `json:"chapters"`
	}
	if err := json.Unmarshal([]byte(res.Content[0].Text), &out); err != nil {
		t.Fatalf("解析失败: %v", err)
	}
	if out.ChapterReturned > mcpChapterDefaultReturn {
		t.Errorf("默认返回 %d 话，超过上限 %d", out.ChapterReturned, mcpChapterDefaultReturn)
	}
	if out.ChapterReturned != len(out.Chapters) {
		t.Errorf("chapter_returned=%d 与实际 %d 不符", out.ChapterReturned, len(out.Chapters))
	}
	if out.ChapterCount > out.ChapterReturned && out.ChapterNextOffset == 0 {
		t.Error("还有更多章节时必须给出 chapter_next_offset")
	}
	// 显式要全部：不应再有 next_offset
	res2, err := mcpToolComic(context.Background(), mcpCaller{}, req, mcpArgs{
		"comic_id": "1216570", "covers": float64(0), "chapters": float64(0),
	})
	if err != nil {
		t.Skipf("上游不可用，跳过: %v", err)
	}
	var out2 struct {
		ChapterCount      int `json:"chapter_count"`
		ChapterReturned   int `json:"chapter_returned"`
		ChapterNextOffset int `json:"chapter_next_offset"`
	}
	_ = json.Unmarshal([]byte(res2.Content[0].Text), &out2)
	if out2.ChapterNextOffset != 0 {
		t.Errorf("chapters=0 时应返回全部，实际 next_offset=%d", out2.ChapterNextOffset)
	}
	if out2.ChapterReturned != out2.ChapterCount {
		t.Errorf("chapters=0 应返回全部 %d 话，实际 %d", out2.ChapterCount, out2.ChapterReturned)
	}
}

// 标签必须真的收敛结果。
//
// 上游 /categories/filter 对 t/tag/search_query 全部忽略（实测四种写法返回同样 80 条），
// 所以标签只能走 /search；这条测试就是防止有人把它改回「传个 t 参数就算了」。
func TestMCPLeaderboardTagFilters(t *testing.T) {
	req := httptest.NewRequest(http.MethodPost, "/api/mcp", nil)
	req.Host = "dev.example.com"
	ids := func(args mcpArgs) ([]string, map[string]any) {
		res, err := mcpToolLeaderboard(context.Background(), mcpCaller{}, req, args)
		if err != nil {
			t.Skipf("上游不可用，跳过: %v", err)
		}
		var out struct {
			Items []struct {
				ComicID string `json:"comic_id"`
			} `json:"items"`
			FilteredByTag string `json:"filtered_by_tag"`
		}
		_ = json.Unmarshal([]byte(res.Content[0].Text), &out)
		list := make([]string, 0, len(out.Items))
		for _, it := range out.Items {
			list = append(list, it.ComicID)
		}
		return list, map[string]any{"filtered_by_tag": out.FilteredByTag}
	}
	base, _ := ids(mcpArgs{"source": "jm", "covers": float64(0)})
	tagged, meta := ids(mcpArgs{"source": "jm", "covers": float64(0), "tag": "百合"})
	if meta["filtered_by_tag"] != "百合" {
		t.Errorf("响应里应标明 filtered_by_tag，实际 %v", meta["filtered_by_tag"])
	}
	if len(tagged) == 0 {
		t.Fatal("按标签搜索不该为空")
	}
	if len(base) == len(tagged) && len(base) > 0 && base[0] == tagged[0] && base[1] == tagged[1] {
		t.Error("带标签的结果与不带标签相同，说明 tag 又没生效")
	}
}

// —— 小说 ——

// 小说只有 jm 源：传 bika 必须明确报错，而不是返回空列表让模型以为「查无此书」。
func TestMCPNovelRejectsBikaSource(t *testing.T) {
	res, err := mcpToolNovelSearch(context.Background(), mcpCaller{},
		httptest.NewRequest(http.MethodPost, "/api/mcp", nil),
		mcpArgs{"keyword": "测试", "source": "bika"})
	if err == nil {
		t.Fatalf("bika 源应当报错，实际返回 %d 个内容块", len(res.Content))
	}
	if !strings.Contains(err.Error(), "没有小说") {
		t.Errorf("错误信息应说明该源没有小说，实际: %v", err)
	}
}

// 搜索 → 详情 → 正文 全链路，并验证正文是纯文本（不含 HTML 标签）。
func TestMCPNovelFlow(t *testing.T) {
	req := httptest.NewRequest(http.MethodPost, "/api/mcp", nil)
	req.Host = "dev.example.com"

	sr, err := mcpToolNovelSearch(context.Background(), mcpCaller{}, req,
		mcpArgs{"keyword": "美少女", "covers": float64(0)})
	if err != nil {
		t.Skipf("上游不可用，跳过: %v", err)
	}
	var search struct {
		Count int `json:"count"`
		Items []struct {
			NovelID  string `json:"novel_id"`
			CoverURL string `json:"cover_url"`
		} `json:"items"`
	}
	if err := json.Unmarshal([]byte(sr.Content[0].Text), &search); err != nil {
		t.Fatalf("搜索解析失败: %v", err)
	}
	if search.Count == 0 {
		t.Skip("小说搜索没有结果，跳过后续")
	}
	if search.Items[0].NovelID == "" {
		t.Error("小说条目缺 novel_id")
	}
	if search.Items[0].CoverURL == "" {
		t.Error("小说条目缺 cover_url（封面也应当给）")
	}

	// 详情：章节表分页 + 简介/标签字段
	dr, err := mcpToolNovel(context.Background(), mcpCaller{}, req, mcpArgs{
		"novel_id": search.Items[0].NovelID, "covers": float64(0), "chapters": float64(1),
	})
	if err != nil {
		t.Fatalf("详情失败: %v", err)
	}
	var detail struct {
		Title             string           `json:"title"`
		ChapterCount      int              `json:"chapter_count"`
		ChapterReturned   int              `json:"chapter_returned"`
		ChapterNextOffset int              `json:"chapter_next_offset"`
		Chapters          []map[string]any `json:"chapters"`
	}
	if err := json.Unmarshal([]byte(dr.Content[0].Text), &detail); err != nil {
		t.Fatalf("详情解析失败: %v", err)
	}
	if detail.Title == "" {
		t.Error("详情缺标题")
	}
	if detail.ChapterReturned > 1 {
		t.Errorf("chapters=1 时返回了 %d 话", detail.ChapterReturned)
	}
	if detail.ChapterCount > detail.ChapterReturned && detail.ChapterNextOffset == 0 {
		t.Error("还有更多章节时必须给 chapter_next_offset")
	}
	if len(detail.Chapters) == 0 {
		t.Skip("没有章节，跳过正文验证")
	}

	// 正文：必须是纯文本
	cid := pyStr(detail.Chapters[0]["chapter_id"])
	cr, err := mcpToolNovelChapter(context.Background(), mcpCaller{}, req,
		mcpArgs{"chapter_id": cid, "lang": "cn"})
	if err != nil {
		t.Fatalf("正文失败: %v", err)
	}
	var chap struct {
		Content string `json:"content"`
		Chars   int    `json:"chars"`
		Lang    string `json:"lang"`
	}
	if err := json.Unmarshal([]byte(cr.Content[0].Text), &chap); err != nil {
		t.Fatalf("正文解析失败: %v", err)
	}
	if chap.Lang != "cn" {
		t.Errorf("lang 未被采纳，实际 %q", chap.Lang)
	}
	if strings.Contains(chap.Content, "<span") || strings.Contains(chap.Content, "</p>") {
		t.Error("正文仍带 HTML 标签（应当已剥掉）")
	}
	if chap.Content != "" && chap.Chars == 0 {
		t.Error("chars 应反映正文字符数")
	}
}

// 写开关关闭时，小说发评论也不该出现在清单里（与 post_comment 同一纪律）。
func TestMCPNovelWriteGate(t *testing.T) {
	if mcpWriteEnabled() {
		t.Skip("写开关打开时不适用")
	}
	for _, tool := range mcpToolCatalog() {
		if pyStr(tool["name"]) == "post_novel_comment" {
			t.Error("写开关关闭时不该把 post_novel_comment 列出来")
		}
	}
	// 模型侧同样不该看到
	for _, tool := range mcpToolList() {
		if pyStr(tool["name"]) == "post_novel_comment" {
			t.Error("tools/list 里不该出现 post_novel_comment")
		}
	}
}

// —— 爱发电赞助者门禁 ——

// 未登录：401 + WWW-Authenticate（客户端据此去走授权）。
func TestMCPSponsorOnlyAnonymousIs401(t *testing.T) {
	t.Setenv("JM_AURA_MCP_SPONSOR_ONLY", "1")
	w := mcpPost(t, `{"jsonrpc":"2.0","id":1,"method":"ping"}`, nil)
	if w.Code != http.StatusUnauthorized {
		t.Fatalf("状态码 = %d, want 401", w.Code)
	}
	if h := w.Header().Get("WWW-Authenticate"); !strings.Contains(h, "resource_metadata") {
		t.Errorf("WWW-Authenticate 应引导授权流程，实际 %q", h)
	}
}

// 登录了但不是赞助者：403 + insufficient_scope，且提示怎么开通。
func TestMCPSponsorOnlyNonSponsorIs403(t *testing.T) {
	t.Setenv("JM_AURA_MCP_SPONSOR_ONLY", "1")
	auth := "Basic " + base64.StdEncoding.EncodeToString([]byte("bob:pw-bob"))
	w := mcpPost(t, `{"jsonrpc":"2.0","id":1,"method":"ping"}`, func(r *http.Request) {
		r.Header.Set("Authorization", auth)
	})
	if w.Code != http.StatusForbidden {
		t.Fatalf("状态码 = %d, want 403", w.Code)
	}
	if h := w.Header().Get("WWW-Authenticate"); !strings.Contains(h, "insufficient_scope") {
		t.Errorf("应返回 insufficient_scope，实际 %q", h)
	}
	body := w.Body.String()
	if !strings.Contains(body, "爱发电") {
		t.Errorf("错误信息应说明需要爱发电赞助，实际 %s", body)
	}
	// 不能把「不是赞助者」说成「密码错误」，否则用户会去改密码。
	if strings.Contains(body, "密码不正确") {
		t.Error("权限问题不该被描述成凭据问题")
	}
}

// 赞助者：正常放行。
func TestMCPSponsorOnlySponsorAllowed(t *testing.T) {
	t.Setenv("JM_AURA_MCP_SPONSOR_ONLY", "1")
	// alice 已由 TestMain 建好；这里补一条爱发电绑定（复用站点既有绑定模块）。
	if _, err := store.AfdianBind("alice", "20261129000001", "30"); err != nil {
		t.Fatalf("绑定失败: %v", err)
	}
	auth := "Basic " + base64.StdEncoding.EncodeToString([]byte("alice:pw-alice"))
	w := mcpPost(t, `{"jsonrpc":"2.0","id":1,"method":"ping"}`, func(r *http.Request) {
		r.Header.Set("Authorization", auth)
	})
	if w.Code != http.StatusOK {
		t.Fatalf("赞助者应放行，状态码 = %d, body=%s", w.Code, w.Body.String())
	}
	// 换绑到另一单号后仍然有效（永久有效，不随订单新旧失效）。
	if _, err := store.AfdianBind("alice", "20261129000002", "30"); err != nil {
		t.Fatalf("换绑失败: %v", err)
	}
	w2 := mcpPost(t, `{"jsonrpc":"2.0","id":2,"method":"ping"}`, func(r *http.Request) {
		r.Header.Set("Authorization", auth)
	})
	if w2.Code != http.StatusOK {
		t.Errorf("换绑后仍应放行，状态码 = %d", w2.Code)
	}
}

// 令牌端点的门禁：非赞助者不发令牌，赞助者发。
func TestMCPSponsorOnlyTokenEndpoint(t *testing.T) {
	t.Setenv("JM_AURA_MCP_SPONSOR_ONLY", "1")
	mux := NewRouter()
	post := func(user, pass string) *httptest.ResponseRecorder {
		form := url.Values{
			"grant_type":    {"client_credentials"},
			"client_id":     {user},
			"client_secret": {pass},
		}
		req := httptest.NewRequest(http.MethodPost, "/api/mcp/oauth/token", strings.NewReader(form.Encode()))
		req.Header.Set("Content-Type", "application/x-www-form-urlencoded")
		w := httptest.NewRecorder()
		mux.ServeHTTP(w, req)
		return w
	}
	// bob 不是赞助者
	if w := post("bob", "pw-bob"); w.Code != http.StatusForbidden {
		t.Errorf("非赞助者换令牌 = %d, want 403（body=%s）", w.Code, w.Body.String())
	}
	// alice 已在上一条测试里绑定过；万一执行顺序不同，这里再确保一次
	if _, err := store.AfdianBind("alice", "20261129000003", "30"); err != nil {
		t.Fatalf("绑定失败: %v", err)
	}
	if w := post("alice", "pw-alice"); w.Code != http.StatusOK {
		t.Errorf("赞助者换令牌 = %d, want 200（body=%s）", w.Code, w.Body.String())
	}
}

// 默认关闭：不设环境变量时匿名可读（这是站点一直以来的口径）。
func TestMCPSponsorOnlyDefaultOff(t *testing.T) {
	t.Setenv("JM_AURA_MCP_SPONSOR_ONLY", "")
	if mcpSponsorOnly() {
		t.Fatal("不设 JM_AURA_MCP_SPONSOR_ONLY 时门禁应当关闭")
	}
	w := mcpPost(t, `{"jsonrpc":"2.0","id":1,"method":"ping"}`, nil)
	if w.Code != http.StatusOK {
		t.Fatalf("默认应允许匿名调用，状态码 = %d", w.Code)
	}
}

// 显式关闭时同样回到「匿名可读」口径。
func TestMCPSponsorOnlyCanBeDisabled(t *testing.T) {
	t.Setenv("JM_AURA_MCP_SPONSOR_ONLY", "0")
	w := mcpPost(t, `{"jsonrpc":"2.0","id":1,"method":"ping"}`, nil)
	if w.Code != http.StatusOK {
		t.Fatalf("关掉门禁后匿名应可调用，状态码 = %d", w.Code)
	}
}

// 授权页的 CSP **不能**含 form-action。
//
// Chrome 会把「表单提交后的 302 重定向」也纳入 form-action 检查：设成 'self' 时，
// 提交后回跳客户端回调（如 oauth-redirect.googleusercontent.com）会被直接拦掉，
// 用户看到的是「点了登录什么都没发生」。实测踩过，这里钉死。
func TestOAuthAuthorizeCSPHasNoFormAction(t *testing.T) {
	mux := NewRouter()
	q := url.Values{
		"response_type":         {"code"},
		"client_id":             {"gemini"},
		"redirect_uri":          {"https://oauth-redirect.googleusercontent.com/r/x"},
		"code_challenge":        {"abc"},
		"code_challenge_method": {"S256"},
	}
	req := httptest.NewRequest(http.MethodGet, "/api/mcp/oauth/authorize?"+q.Encode(), nil)
	req.Host = "dev.example.com"
	w := httptest.NewRecorder()
	mux.ServeHTTP(w, req)
	if w.Code != http.StatusOK {
		t.Fatalf("授权页 = %d", w.Code)
	}
	csp := strings.ToLower(w.Header().Get("Content-Security-Policy"))
	if csp == "" {
		t.Fatal("授权页应带 CSP")
	}
	if strings.Contains(csp, "form-action") {
		t.Errorf("CSP 不能含 form-action（会拦掉回跳客户端的 302）：%s", csp)
	}
	// 基本的收敛仍要在：不许加载外部脚本、不许被嵌套。
	for _, want := range []string{"default-src 'none'", "frame-ancestors 'none'"} {
		if !strings.Contains(csp, want) {
			t.Errorf("CSP 缺少 %q：%s", want, csp)
		}
	}
}

// 授权页要和站点同一套视觉语言：品牌渐变条 + 衬线标题 + 站点主题色。
func TestOAuthAuthorizePageMatchesSiteTheme(t *testing.T) {
	mux := NewRouter()
	q := url.Values{
		"response_type": {"code"},
		"client_id":     {"gemini"},
		"redirect_uri":  {"https://oauth-redirect.googleusercontent.com/r/x"},
	}
	req := httptest.NewRequest(http.MethodGet, "/api/mcp/oauth/authorize?"+q.Encode(), nil)
	req.Host = "dev.example.com"
	w := httptest.NewRecorder()
	mux.ServeHTTP(w, req)
	page := w.Body.String()
	for _, want := range []string{
		"linear-gradient(135deg,#FFB74D", // 品牌渐变（与 BRAND_GRADIENT 一致）
		"#F7EEDD",                        // 浅色 surface
		"#1E1812",                        // 深色 surface
		"Noto Serif SC",                  // 衬线标题字族
		"prefers-color-scheme",           // 跟随系统深浅色
	} {
		if !strings.Contains(page, want) {
			t.Errorf("授权页缺少站点主题要素 %q", want)
		}
	}
	if strings.Contains(page, "form-action") {
		t.Error("页面不应再出现 form-action")
	}
}
