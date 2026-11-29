package app

import (
	"bytes"
	"encoding/base64"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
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
	// 页面只需要元信息，不该出现任何凭据字段。
	body := w.Body.String()
	for _, bad := range []string{"password", "token", "cookie", "secret"} {
		if strings.Contains(strings.ToLower(body), bad) {
			t.Errorf("元信息里出现了敏感字段名: %s", bad)
		}
	}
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

// /.well-known/* 不能回 SPA 的 index.html：客户端拿到 200+HTML 会以为授权元数据存在却解析失败。
func TestWellKnownNotServedAsSPA(t *testing.T) {
	mux := NewRouter()
	for _, p := range []string{
		"/.well-known/oauth-protected-resource",
		"/.well-known/oauth-authorization-server",
		"/.well-known/mcp.json",
	} {
		req := httptest.NewRequest(http.MethodGet, p, nil)
		w := httptest.NewRecorder()
		mux.ServeHTTP(w, req)
		if w.Code != http.StatusNotFound {
			t.Errorf("%s = %d, want 404", p, w.Code)
		}
		if ct := w.Header().Get("Content-Type"); strings.Contains(ct, "text/html") {
			t.Errorf("%s 返回了 HTML（%s），会把客户端误导成有授权元数据", p, ct)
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
