package app

// MCP 工具定义与实现。
//
// 输出风格：一律返回**紧凑 JSON 文本**，字段名短、不夹带 raw。
// 上游响应里那些 raw/badges/expinfo 对模型没有价值，却会成倍放大上下文与费用，
// 所以每个工具都做一次显式投影，而不是把 provider 的结果直接序列化出去。
//
// 图片工具单独放在 mcp_image.go：它是唯一会产生「图像内容块」的工具，
// 也是唯一需要解码 + 缩放（CPU 密集）的工具。

import (
	"context"
	"encoding/json"
	"fmt"
	"net/http"
	"net/url"
	"strconv"
	"strings"
	"time"

	"jmaura/internal/provider"
	"jmaura/internal/store"
)

// mcpTool 描述一个工具的元信息与执行体。
type mcpTool struct {
	Name        string
	Description string
	// Label 是给人类界面用的短标签（「搜索漫画」这类）。
	// 工具描述是写给模型看的长句，直接铺在页面上既占地方又难扫，所以单列一个短名。
	Label       string
	InputSchema map[string]any
	// RequireAuth 为真时，匿名调用直接得到一条「怎么登录」的提示，
	// 而不是一个看起来像上游故障的错误。
	RequireAuth bool
	// Write 为真时，只有 JM_AURA_MCP_WRITE 打开才会出现在 tools/list 里。
	Write bool
	Run   func(ctx context.Context, caller mcpCaller, r *http.Request, args mcpArgs) (mcpToolResult, error)
}

// —— 工具结果 ——

type mcpContent struct {
	Type     string `json:"type"`
	Text     string `json:"text,omitempty"`
	Data     string `json:"data,omitempty"`
	MimeType string `json:"mimeType,omitempty"`
}

type mcpToolResult struct {
	Content []mcpContent `json:"content"`
	IsError bool         `json:"isError,omitempty"`
}

// mcpJSONResult 把任意结构压成一段紧凑 JSON 文本内容。
func mcpJSONResult(v any) mcpToolResult {
	b, err := json.Marshal(v)
	if err != nil {
		return mcpErrorResult("结果序列化失败: " + err.Error())
	}
	return mcpToolResult{Content: []mcpContent{{Type: "text", Text: string(b)}}}
}

func mcpErrorResult(msg string) mcpToolResult {
	return mcpToolResult{IsError: true, Content: []mcpContent{{Type: "text", Text: msg}}}
}

// —— Schema 小工具 ——

func mcpSchema(props map[string]any, required ...string) map[string]any {
	s := map[string]any{"type": "object", "properties": props}
	if len(required) > 0 {
		s["required"] = required
	}
	return s
}

func mcpProp(typ, desc string) map[string]any {
	return map[string]any{"type": typ, "description": desc}
}

func mcpPropRange(typ, desc string, min, max int) map[string]any {
	return map[string]any{"type": typ, "description": desc, "minimum": min, "maximum": max}
}

func mcpSourceProp() map[string]any {
	return map[string]any{
		"type":        "string",
		"description": "内容源：jm（禁漫，默认）或 bika（哔咔）",
		"enum":        []string{"jm", "bika"},
	}
}

// 章节表的返回口径。默认 40 话：足够覆盖「刚开始读」和「找最新一话」两种需求，
// 又不会让上下文被一次详情调用吃掉。
const (
	mcpChapterDefaultReturn = 40
	mcpChapterMaxReturn     = 500
)

// mcpChapterLimit 解析 chapters 参数：0 表示不限（显式要求全部）。
func mcpChapterLimit(a mcpArgs, def int) int {
	if _, ok := a["chapters"]; !ok {
		return def
	}
	n := a.intOr("chapters", def)
	if n <= 0 {
		return 0
	}
	if n > mcpChapterMaxReturn {
		n = mcpChapterMaxReturn
	}
	return n
}

// mcpCoverProp 是列表类工具的 covers 参数。
//
// 默认给图而不是只给链接：模型只有真看到封面才分得清「这部是不是它」，纯 URL 只能靠标题猜。
// 但一页常有几十条结果，全给会把上下文塞满，所以默认只给前几张，并允许显式关掉。
func mcpCoverProp() map[string]any {
	return map[string]any{
		"type": "integer",
		"description": fmt.Sprintf(
			"附带前几条结果的封面图，默认 %d 张，0 表示只给链接。最多 %d 张。",
			mcpCoverDefaultCount, mcpCoverMaxCount),
		"minimum": 0,
		"maximum": mcpCoverMaxCount,
	}
}

// mcpResolveSource 归一化 source 参数并确认该源已注册。
func mcpResolveSource(raw string) (string, error) {
	s := strings.ToLower(strings.TrimSpace(raw))
	if s == "" {
		s = string(provider.SourceJM)
	}
	if !provider.Has(s) {
		return "", fmt.Errorf("不支持的内容源: %s", s)
	}
	return s, nil
}

// mcpBaseURL 还原外部可见的站点根地址，用于把相对路径变成可点击的绝对链接。
func mcpBaseURL(r *http.Request) string {
	scheme := "http"
	if xf := strings.TrimSpace(strings.ToLower(r.Header.Get("X-Forwarded-Proto"))); xf != "" {
		scheme = xf
	} else if r.TLS != nil {
		scheme = "https"
	}
	host := r.Host
	if host == "" {
		return ""
	}
	return scheme + "://" + host
}

// —— 投影：把 provider 的结构压成模型友好的形状 ——

func mcpCoverURL(r *http.Request, raw *string) string {
	if raw == nil || strings.TrimSpace(*raw) == "" {
		return ""
	}
	// 封面同样走上游图床，直链多半被 referer 拦；用站内代理并顺手要个 360px 宽的小图。
	return mcpBaseURL(r) + "/api/image-proxy?url=" + url.QueryEscape(*raw) + "&w=360"
}

func mcpSummaryItem(r *http.Request, it v2ComicSummary, rank int) map[string]any {
	m := map[string]any{
		"comic_id": it.ComicID,
		"title":    it.Title,
	}
	if it.Author != nil && strings.TrimSpace(*it.Author) != "" {
		m["author"] = *it.Author
	}
	if len(it.Tags) > 0 {
		m["tags"] = it.Tags
	}
	if c := mcpCoverURL(r, it.CoverURL); c != "" {
		m["cover_url"] = c
	}
	if it.Views != nil {
		m["views"] = *it.Views
	}
	if it.Likes != nil {
		m["likes"] = *it.Likes
	}
	if rank > 0 {
		m["rank"] = rank
	}
	m["source"] = it.Source
	return m
}

// mcpMaskItems 套用该访客的内容屏蔽规则。
//
// 必须**新建切片**：provider 的结果可能是缓存里的共享切片，原地压缩会把缓存改坏
// （v2MaskList 用 items[:0] 是安全的，因为它是那次请求独占的切片；这里未必）。
func mcpMaskItems(caller mcpCaller, source string, out any) []v2ComicSummary {
	items, ok := out.([]v2ComicSummary)
	if !ok {
		return nil
	}
	visitor := caller.user
	if visitor == "" {
		visitor = "anon"
	}
	rules := maskRulesFor(visitor, source)
	if !rules.active() {
		return items
	}
	kept := make([]v2ComicSummary, 0, len(items))
	for _, it := range items {
		if rules.reason(it) == "" {
			kept = append(kept, it)
		}
	}
	return kept
}

func mcpSummaries(r *http.Request, caller mcpCaller, source string, out any, ranked bool) map[string]any {
	items := mcpMaskItems(caller, source, out)
	list := make([]map[string]any, 0, len(items))
	for i, it := range items {
		rank := 0
		if ranked {
			rank = i + 1
		}
		list = append(list, mcpSummaryItem(r, it, rank))
	}
	return map[string]any{"source": source, "count": len(list), "items": list}
}

// mcpWithCovers 把列表结果序列化，并在其后追加封面图像块。
//
// MCP 的 image 内容块没有标题，模型只能靠位置对齐，所以文本里要写明
// 「后面这几张依次是 items[0..n] 的封面」。取图失败只是少几张图，
// 绝不能让一次搜索因此失败 —— 封面是锦上添花。
func mcpWithCovers(ctx context.Context, res map[string]any, items []v2ComicSummary, covers int) mcpToolResult {
	if covers <= 0 || len(items) == 0 {
		return mcpJSONResult(res)
	}
	raw := mcpRawCovers(items, covers)
	if len(raw) == 0 {
		return mcpJSONResult(res)
	}
	imgs := mcpCoverContents(ctx, raw)
	if len(imgs) == 0 {
		return mcpJSONResult(res)
	}
	n := len(imgs)
	if n > len(items) {
		n = len(items)
	}
	res["cover_note"] = fmt.Sprintf("这条消息里附了 %d 张封面图，依次对应 items[0] 到 items[%d]。", n, n-1)
	out := mcpJSONResult(res)
	out.Content = append(out.Content, imgs...)
	return out
}

// —— 工具清单 ——

func mcpToolDefs() []mcpTool {
	tools := []mcpTool{
		{
			Name:  "search_comics",
			Label: "搜索漫画",
			Description: "按关键词搜索漫画（标题/作者/标签）。返回作品 id、标题、作者、标签、封面。" +
				"默认会附带前几部作品的封面图（covers 控制张数，0 则只给链接）。" +
				"先用它找到 comic_id，再用 get_comic 看详情。",
			InputSchema: mcpSchema(map[string]any{
				"keyword": mcpProp("string", "搜索关键词"),
				"page":    mcpPropRange("integer", "页码，从 1 开始", 1, 100),
				"covers":  mcpCoverProp(),
				"source":  mcpSourceProp(),
			}, "keyword"),
			Run: mcpToolSearch,
		},
		{
			Name:  "get_comic",
			Label: "作品详情",
			Description: "读取一部作品的详情：标题、作者、简介、标签、完整章节表（含每话的 chapter_id），" +
				"并附上封面图。章节表是后续取图的入口。",
			InputSchema: mcpSchema(map[string]any{
				"comic_id": mcpProp("string", "作品 id（来自 search_comics 或 get_leaderboard）"),
				"covers":   mcpCoverProp(),
				"chapters": map[string]any{
					"type":        "integer",
					"description": "返回多少话章节，默认 40。0 表示全部返回（长连载上千话，慎用）。",
					"minimum":     0,
					"maximum":     mcpChapterMaxReturn,
				},
				"chapter_offset": map[string]any{
					"type":        "integer",
					"description": "章节起始偏移，默认 0。要看后面的章节就设成上一次返回的 chapter_next_offset。",
					"minimum":     0,
				},
				"source": mcpSourceProp(),
			}, "comic_id"),
			Run: mcpToolComic,
		},
		{
			Name:  "get_chapter_pages",
			Label: "章节页码清单",
			Description: "列出某一话的页码清单：总页数、每页序号、文件名、可直接打开的图片地址。" +
				"清单本身不含图；给 previews=1~3 会顺带把开头几页的画面作为图片返回，" +
				"用来判断画风够用了。要逐页看完整内容请用 get_chapter_page_image（一次一页）——" +
				"一章常有 80~130 页，不要一次性拉全。",
			InputSchema: mcpSchema(map[string]any{
				"chapter_id": mcpProp("string", "章节 id（来自 get_comic 的 chapters[].id）"),
				"previews": map[string]any{
					"type":        "integer",
					"description": "顺带取前几页的画面（每页一张图），默认 0 只给清单。判断画风时给 1~3 张就够。",
					"minimum":     0,
					"maximum":     mcpPreviewMaxCount,
				},
				"width":  mcpPropRange("integer", "预览图宽度，默认 720", 320, 1200),
				"source": mcpSourceProp(),
			}, "chapter_id"),
			Run: mcpToolChapterPages,
		},
		{
			Name:  "get_chapter_page_image",
			Label: "单页图片",
			Description: "取某一话的第 N 页。**图像内容块排在第一位**，可直接观看；其后才是元数据与图片地址。" +
				"一次只返回一页；想连看多页就多调几次。若你的客户端只显示文本、看不到画面，" +
				"说明它没有把图像块交给模型，请把地址交给用户自己打开。",
			InputSchema: mcpSchema(map[string]any{
				"chapter_id": mcpProp("string", "章节 id"),
				"page":       mcpPropRange("integer", "第几页，从 1 开始", 1, 5000),
				"width":      mcpPropRange("integer", "返回图片宽度（像素），默认 720。越大越清晰、上下文开销也越大", 320, 1200),
				"source":     mcpSourceProp(),
			}, "chapter_id", "page"),
			Run: mcpToolChapterImage,
		},
		{
			Name:        "get_comments",
			Label:       "读评论",
			Description: "读取一部作品的评论区（分页）。返回评论 id、昵称、正文、点赞数、时间。",
			InputSchema: mcpSchema(map[string]any{
				"comic_id": mcpProp("string", "作品 id"),
				"page":     mcpPropRange("integer", "页码，从 1 开始", 1, 200),
				"source":   mcpSourceProp(),
			}, "comic_id"),
			Run: mcpToolComments,
		},
		{
			Name:  "get_leaderboard",
			Label: "榜单",
			Description: "读取榜单。jm 支持分类 + 排序 + 分页；bika 是「时间段 × 浏览榜」。返回带名次的作品列表。" +
				"给了 tag 就改按标签搜索（上游榜单接口没有标签维度）：此时 category/period 不生效，" +
				"结果按今日热门排序，响应里会带 filtered_by_tag。",
			InputSchema: mcpSchema(map[string]any{
				"source":   mcpSourceProp(),
				"category": mcpProp("string", "jm：分类 id（默认 0=全部）；bika：榜单类型（目前只有 VC=浏览榜）"),
				"sort":     mcpProp("string", "jm 排序：tf（今日热门）、mv（最多浏览）、mr（最新）、mp（最多图片）"),
				"tag":      mcpProp("string", "jm 标签过滤"),
				"covers":   mcpCoverProp(),
				"period":   mcpProp("string", "bika 时间段：H24（24小时）、D7（7天）、D30（30天）"),
				"page":     mcpPropRange("integer", "页码，从 1 开始", 1, 100),
			}),
			Run: mcpToolLeaderboard,
		},
		{
			Name:        "get_random",
			Label:       "随机推荐",
			Description: "随机取一批作品（各源固定 10 本），适合「随便看看」或给用户推荐。",
			InputSchema: mcpSchema(map[string]any{
				"covers": mcpCoverProp(),
				"source": mcpSourceProp(),
			}),
			Run: mcpToolRandom,
		},
		{
			Name:        "get_my_favorites",
			Label:       "我的收藏",
			Description: "读取当前登录账号的云端收藏（分页）。需要登录。",
			InputSchema: mcpSchema(map[string]any{
				"source": mcpSourceProp(),
				"page":   mcpPropRange("integer", "页码，从 1 开始", 1, 200),
			}),
			RequireAuth: true,
			Run:         mcpToolFavorites,
		},
		{
			Name:        "get_my_history",
			Label:       "阅读历史",
			Description: "读取当前登录账号在本站的阅读历史（最近优先）。需要登录。",
			InputSchema: mcpSchema(map[string]any{
				"limit": mcpPropRange("integer", "返回条数，默认 20", 1, 100),
			}),
			RequireAuth: true,
			Run:         mcpToolHistory,
		},
		{
			Name:  "search_novels",
			Label: "搜索小说",
			Description: "按关键词搜索小说（标题/作者）。返回 novel_id、标题、作者、分类与封面，" +
				"默认附前几部作品的封面图（covers 控制张数）。" +
				"小说**只有 jm 源**；拿到 novel_id 后用 get_novel 看目录。",
			InputSchema: mcpSchema(map[string]any{
				"keyword": mcpProp("string", "搜索关键词"),
				"page":    mcpPropRange("integer", "页码，从 1 开始", 1, 100),
				"sort":    mcpProp("string", "排序：mr（最新，默认）、mv（最多浏览）、tf（今日热门）"),
				"covers":  mcpCoverProp(),
				"source":  mcpSourceProp(),
			}, "keyword"),
			Run: mcpToolNovelSearch,
		},
		{
			Name:  "get_novel",
			Label: "小说详情",
			Description: "读取一部小说的详情：标题、作者、简介、标签、收藏状态，以及章节目录" +
				"（含每话的 chapter_id，默认只回前 40 话，用 chapter_offset 翻页）。",
			InputSchema: mcpSchema(map[string]any{
				"novel_id": mcpProp("string", "小说 id（来自 search_novels）"),
				"covers":   mcpCoverProp(),
				"chapters": map[string]any{
					"type":        "integer",
					"description": "返回多少话章节，默认 40。0 表示全部。",
					"minimum":     0,
					"maximum":     mcpChapterMaxReturn,
				},
				"chapter_offset": map[string]any{
					"type":        "integer",
					"description": "章节起始偏移，默认 0。要看后面的章节就设成上一次返回的 chapter_next_offset。",
					"minimum":     0,
				},
				"source": mcpSourceProp(),
			}, "novel_id"),
			Run: mcpToolNovel,
		},
		{
			Name:  "get_novel_chapter",
			Label: "小说正文",
			Description: "读取小说某一话的正文，已剥掉 HTML 标签与内联样式，只给纯文本（段落用空行分隔）。" +
				"chapter_id 来自 get_novel 的 chapters[].chapter_id。单话过长时会截断并说明总长度。",
			InputSchema: mcpSchema(map[string]any{
				"chapter_id": mcpProp("string", "章节 id（来自 get_novel 的 chapters[].chapter_id）"),
				"lang":       mcpProp("string", "语言：tw（繁体，默认）或 cn（简体）"),
				"source":     mcpSourceProp(),
			}, "chapter_id"),
			Run: mcpToolNovelChapter,
		},
		{
			Name:        "get_my_novel_favorites",
			Label:       "我的小说收藏",
			Description: "读取当前登录账号的小说收藏（分页）。需要登录。小说只有 jm 源。",
			InputSchema: mcpSchema(map[string]any{
				"page":   mcpPropRange("integer", "页码，从 1 开始", 1, 200),
				"covers": mcpCoverProp(),
				"source": mcpSourceProp(),
			}),
			RequireAuth: true,
			Run:         mcpToolNovelFavorites,
		},
		{
			Name:        "get_novel_comments",
			Label:       "小说评论",
			Description: "读取一部小说的评论区（分页）：昵称、正文、点赞数、时间。",
			InputSchema: mcpSchema(map[string]any{
				"novel_id": mcpProp("string", "小说 id"),
				"page":     mcpPropRange("integer", "页码，从 1 开始", 1, 200),
				"source":   mcpSourceProp(),
			}, "novel_id"),
			Run: mcpToolNovelComments,
		},
		{
			Name:  "get_novel_list",
			Label: "小说列表",
			Description: "按排序浏览小说列表（相当于小说的榜单）：mr 最新、mv 最多浏览、tf 今日热门。" +
				"不知道搜什么时用它翻。",
			InputSchema: mcpSchema(map[string]any{
				"sort":   mcpProp("string", "排序：mr（最新，默认）、mv（最多浏览）、tf（今日热门）"),
				"page":   mcpPropRange("integer", "页码，从 1 开始", 1, 100),
				"covers": mcpCoverProp(),
				"source": mcpSourceProp(),
			}),
			Run: mcpToolNovelList,
		},
		{
			Name:        "get_random_novels",
			Label:       "随机小说",
			Description: "随机推荐若干部小说（每次不同），适合「随便看看」或给用户推荐。",
			InputSchema: mcpSchema(map[string]any{
				"covers": mcpCoverProp(),
				"source": mcpSourceProp(),
			}),
			Run: mcpToolNovelRandom,
		},
		{
			Name:  "post_novel_comment",
			Label: "发小说评论",
			Description: "以当前登录账号的身份，在某部小说下发一条评论。这是不可撤销的公开操作：" +
				"评论会立即出现在站点评论区，且无法通过本接口删除。发之前请向用户确认内容。",
			InputSchema: mcpSchema(map[string]any{
				"novel_id": mcpProp("string", "小说 id"),
				"content":  mcpProp("string", "评论正文（最多 500 字）"),
				"reply_to": mcpProp("string", "可选：回复某条评论的 cid"),
				"source":   mcpSourceProp(),
			}, "novel_id", "content"),
			RequireAuth: true,
			Write:       true,
			Run:         mcpToolPostNovelComment,
		},
		{
			Name:  "post_comment",
			Label: "发评论",
			Description: "以当前登录账号的身份，在某个作品下发一条评论。这是不可撤销的公开操作：" +
				"评论会立即出现在站点评论区，且无法通过本接口删除。发之前请向用户确认内容。",
			InputSchema: mcpSchema(map[string]any{
				"comic_id": mcpProp("string", "作品 id"),
				"content":  mcpProp("string", "评论正文"),
				"reply_to": mcpProp("string", "可选：回复某条评论的 id"),
				"source":   mcpSourceProp(),
			}, "comic_id", "content"),
			RequireAuth: true,
			Write:       true,
			Run:         mcpToolPostComment,
		},
	}
	return tools
}

// mcpToolList 返回 tools/list 的内容。写工具在开关关闭时直接不出现。
func mcpToolList() []map[string]any {
	write := mcpWriteEnabled()
	out := []map[string]any{}
	for _, t := range mcpToolDefs() {
		if t.Write && !write {
			continue
		}
		entry := map[string]any{
			"name": t.Name,
			// title 是 2025-06-18 起给**人**看的短名，客户端（Gemini、Claude 桌面）
			// 在工具列表里显示它而不是 name；缺了就只能露出 search_comics 这种下划线串。
			"title":       t.Label,
			"description": t.Description,
			"inputSchema": t.InputSchema,
			// 只读工具标记 readOnlyHint，客户端可据此决定是否免确认执行。
			// destructiveHint 显式给 false：规范里它的**默认值是 true**，不写会被
			// 客户端一律当成「可能删除数据」，发一条评论也弹危险确认。
			// openWorldHint 给 true：这些工具都要实时访问外部漫画站，不是纯本地计算。
			"annotations": map[string]any{
				"readOnlyHint":    !t.Write,
				"destructiveHint": false,
				"openWorldHint":   true,
			},
		}
		// 需要账号的工具声明认证方式（2025-06-18 的工具级 securitySchemes）。
		// 客户端据此打「Auth-required」徽章；缺了就只能等调用失败才知道要登录。
		if t.RequireAuth {
			entry["securitySchemes"] = []map[string]any{
				{"type": "http", "scheme": "basic"},
			}
		}
		out = append(out, entry)
	}
	return out
}

func mcpFindTool(name string) *mcpTool {
	write := mcpWriteEnabled()
	for _, t := range mcpToolDefs() {
		if t.Name != name {
			continue
		}
		if t.Write && !write {
			return nil // 关闭时连「存在」都不承认
		}
		copied := t
		return &copied
	}
	return nil
}

// mcpToolCall 处理 tools/call。
func mcpToolCall(ctx context.Context, caller mcpCaller, r *http.Request, params json.RawMessage) (any, *mcpRPCError) {
	var p struct {
		Name      string  `json:"name"`
		Arguments mcpArgs `json:"arguments"`
	}
	if err := json.Unmarshal(params, &p); err != nil {
		return nil, &mcpRPCError{Code: mcpCodeInvalidParams, Message: "tools/call 参数格式错误"}
	}
	tool := mcpFindTool(strings.TrimSpace(p.Name))
	if tool == nil {
		return nil, &mcpRPCError{Code: mcpCodeInvalidParams, Message: "未知或未启用的工具: " + p.Name}
	}
	if tool.RequireAuth && !caller.loggedIn() {
		return mcpErrorResult("该工具需要登录。请在请求头带上 Authorization: Basic base64(账号:密码)，" +
			"或直接带上站点 cookie jm_aura_sid。匿名只能读取公开内容。"), nil
	}
	// 工具执行失败一律走 isError（模型可读、可自我修正），不用 JSON-RPC error：
	// 后者在多数客户端里会被当成「连接/协议故障」直接中断对话。
	res, err := tool.Run(ctx, caller, r, p.Arguments)
	if err != nil {
		return mcpErrorResult(err.Error()), nil
	}
	return res, nil
}

// —— 各工具实现 ——

func mcpProvider(source string) (provider.Provider, error) {
	p, err := provider.For(source)
	if err != nil {
		return nil, fmt.Errorf("不支持的内容源: %s", source)
	}
	return p, nil
}

func mcpToolSearch(ctx context.Context, caller mcpCaller, r *http.Request, args mcpArgs) (mcpToolResult, error) {
	source, err := mcpResolveSource(args.str("source"))
	if err != nil {
		return mcpToolResult{}, err
	}
	kw := args.str("keyword")
	if kw == "" {
		return mcpToolResult{}, fmt.Errorf("keyword 不能为空")
	}
	page := mcpClamp(args.intOr("page", 1), 1, 100)
	p, err := mcpProvider(source)
	if err != nil {
		return mcpToolResult{}, err
	}
	out, err := p.Search(ctx, caller.identityFor(source), kw, page)
	if err != nil {
		return mcpToolResult{}, err
	}
	res := mcpSummaries(r, caller, source, out, false)
	res["keyword"] = kw
	res["page"] = page
	return mcpWithCovers(ctx, res, mcpMaskItems(caller, source, out), mcpCoverLimit(args, mcpCoverDefaultCount)), nil
}

func mcpToolComic(ctx context.Context, caller mcpCaller, r *http.Request, args mcpArgs) (mcpToolResult, error) {
	source, err := mcpResolveSource(args.str("source"))
	if err != nil {
		return mcpToolResult{}, err
	}
	id := args.str("comic_id")
	if id == "" {
		return mcpToolResult{}, fmt.Errorf("comic_id 不能为空")
	}
	p, err := mcpProvider(source)
	if err != nil {
		return mcpToolResult{}, err
	}
	out, err := p.ComicDetail(ctx, caller.identityFor(source), id)
	if err != nil {
		return mcpToolResult{}, err
	}
	detail, ok := out.(v2ComicDetail)
	if !ok {
		return mcpToolResult{}, fmt.Errorf("详情格式异常")
	}

	// 命中内容屏蔽规则时，只回「被屏蔽」与原因，不把标题/简介/章节表带出去，
	// 与前端详情页的遮挡行为保持一致。
	visitor := caller.user
	if visitor == "" {
		visitor = "anon"
	}
	rules := maskRulesFor(visitor, source)
	if rules.active() {
		if reason := rules.reason(v2ComicSummary{
			ComicID: detail.ComicID, Title: detail.Title, Author: detail.Author, Tags: detail.Tags,
		}); reason != "" {
			return mcpJSONResult(map[string]any{
				"source": source, "comic_id": detail.ComicID,
				"masked": true, "masked_reason": reason,
			}), nil
		}
	}

	m := map[string]any{
		"source":        source,
		"comic_id":      detail.ComicID,
		"title":         detail.Title,
		"is_favorite":   detail.IsFavorite,
		"chapter_count": len(detail.Chapters),
	}
	if detail.Author != nil {
		m["author"] = *detail.Author
	}
	if detail.Description != nil {
		m["description"] = mcpTruncate(*detail.Description, 4000)
	}
	if len(detail.Tags) > 0 {
		m["tags"] = detail.Tags
	}
	if c := mcpCoverURL(r, detail.CoverURL); c != "" {
		m["cover_url"] = c
	}
	// 章节表默认只回前 40 话。
	//
	// 长连载有上千话，整表塞进上下文一次就是几十万字符 —— 模型读不完也记不住，
	// 还把它真正需要的信息（简介、标签、前几话）挤到几乎看不见的位置。
	// 但「只给一部分」必须显式交代总数与下一页入口，否则模型会以为这就是全部。
	all := detail.Chapters
	offset := args.intOr("chapter_offset", 0)
	if offset < 0 {
		offset = 0
	}
	limit := mcpChapterLimit(args, mcpChapterDefaultReturn)
	window := all
	if offset < len(window) {
		window = window[offset:]
	} else {
		window = nil
	}
	if limit > 0 && len(window) > limit {
		window = window[:limit]
	}
	chapters := make([]map[string]any, 0, len(window))
	for _, ch := range window {
		chapters = append(chapters, map[string]any{
			"chapter_id": ch.ID,
			"title":      ch.Title,
			"order":      ch.Order,
		})
	}
	m["chapter_offset"] = offset
	m["chapter_returned"] = len(chapters)
	if next := offset + len(chapters); next < len(all) {
		m["chapter_next_offset"] = next
		m["chapter_hint"] = fmt.Sprintf(
			"章节表共 %d 话，这里只给了第 %d~%d 话。要看后面的，把 chapter_offset 设为 %d 再调一次。",
			len(all), offset+1, next, next)
	}
	m["chapters"] = chapters

	// 详情页也有封面：同样按「要图片不要链接」处理，默认附带。
	if mcpCoverLimit(args, 1) > 0 && detail.CoverURL != nil {
		if imgs := mcpCoverContents(ctx, []string{strings.TrimSpace(*detail.CoverURL)}); len(imgs) > 0 {
			m["cover_note"] = "这条消息里附了 1 张封面图（本条作品的封面）。"
			out := mcpJSONResult(m)
			out.Content = append(out.Content, imgs...)
			return out, nil
		}
	}
	return mcpJSONResult(m), nil
}

func mcpToolChapterPages(ctx context.Context, caller mcpCaller, r *http.Request, args mcpArgs) (mcpToolResult, error) {
	source, err := mcpResolveSource(args.str("source"))
	if err != nil {
		return mcpToolResult{}, err
	}
	id := args.str("chapter_id")
	if id == "" {
		return mcpToolResult{}, fmt.Errorf("chapter_id 不能为空")
	}
	detail, err := mcpChapterDetail(ctx, caller, source, id)
	if err != nil {
		return mcpToolResult{}, err
	}
	pages := make([]map[string]any, 0, len(detail.Images))
	for i, img := range detail.Images {
		item := map[string]any{"page": i + 1, "name": img.Name}
		if u := mcpPageURL(r, source, detail, i); u != "" {
			item["url"] = u
		}
		pages = append(pages, item)
	}
	res := map[string]any{
		"source":     source,
		"chapter_id": id,
		"count":      len(pages),
		"pages":      pages,
		"hint":       "取画面请用 get_chapter_page_image（一次一页）。",
	}
	if detail.Title != nil {
		res["title"] = *detail.Title
	}

	// 预览页：清单是「有什么」，预览图是「长什么样」。默认不取（一章常有上百页，
	// 全塞进去等于把上下文打爆），但不需要额外调用就能看一眼开头几页。
	want := mcpClamp(args.intOr("previews", 0), 0, mcpPreviewMaxCount)
	if len(pages) > 0 && want > len(pages) {
		want = len(pages)
	}
	if want <= 0 {
		return mcpJSONResult(res), nil
	}
	width := mcpClamp(args.intOr("width", mcpImageDefaultWidth), mcpImageMinWidth, mcpImageMaxWidth)
	imgs := make([]mcpContent, 0, want)
	for i := 1; i <= want; i++ {
		if !mcpImageLimiter.allow(remoteAddrKey(r), 30) {
			break // 预览是附赠，额度用完就少给几张，不影响清单
		}
		data, mime, ferr := mcpChapterPageImage(ctx, caller, source, id, i, width)
		if ferr != nil || len(data) == 0 {
			continue
		}
		imgs = append(imgs, mcpContent{Type: "image", Data: mcpBase64(data), MimeType: mime})
	}
	out := mcpJSONResult(res)
	if len(imgs) > 0 {
		res["preview_note"] = fmt.Sprintf("这条消息里附了前 %d 页的画面，依次是第 1 到第 %d 页。", len(imgs), len(imgs))
		out = mcpJSONResult(res)
		// 图像排在文本之后没关系：清单本身是这些工具的主要产出；
		// 但如果客户端只取第一个块，我们退化成「只有清单」，不会误导。
		out.Content = append(out.Content, imgs...)
	}
	return out, nil
}

func mcpToolChapterImage(ctx context.Context, caller mcpCaller, r *http.Request, args mcpArgs) (mcpToolResult, error) {
	source, err := mcpResolveSource(args.str("source"))
	if err != nil {
		return mcpToolResult{}, err
	}
	id := args.str("chapter_id")
	if id == "" {
		return mcpToolResult{}, fmt.Errorf("chapter_id 不能为空")
	}
	page := args.intOr("page", 0)
	if page < 1 {
		return mcpToolResult{}, fmt.Errorf("page 必须从 1 开始")
	}
	width := mcpClamp(args.intOr("width", mcpImageDefaultWidth), mcpImageMinWidth, mcpImageMaxWidth)

	if !mcpImageLimiter.allow(remoteAddrKey(r), 30) {
		return mcpToolResult{}, fmt.Errorf("取图过于频繁，请稍后再试")
	}

	data, mime, err := mcpChapterPageImage(ctx, caller, source, id, page, width)
	if err != nil {
		return mcpToolResult{}, err
	}

	// 「两者都给」，但**图像必须排第一**：
	// 有些客户端（Gemini 系、部分 CLI）只把工具结果的第一个块交给模型，
	// 排在后面的图像块会被静默丢弃 —— 模型于是只看到一行「bytes/mime/url」元数据，
	// 却以为自己看过图（实测过：Gemini 会据此编造画面内容）。
	// 元数据文本仍有价值（页号、地址、可点击链接），所以放在图像之后而不是删掉。
	content := []mcpContent{{
		Type:     "image",
		Data:     mcpBase64(data),
		MimeType: mime,
	}}
	text := fmt.Sprintf(`{"source":"%s","chapter_id":"%s","page":%d,"width":%d,"mime":"%s","bytes":%d}`,
		source, id, page, width, mime, len(data))
	if u := mcpChapterPageURL(r, caller, source, id, page); u != "" {
		var payload map[string]any
		if json.Unmarshal([]byte(text), &payload) == nil {
			payload["url"] = u
			if b, merr := json.Marshal(payload); merr == nil {
				text = string(b)
			}
		}
	}
	content = append(content, mcpContent{Type: "text", Text: text})
	return mcpToolResult{Content: content}, nil
}

func mcpToolComments(ctx context.Context, caller mcpCaller, r *http.Request, args mcpArgs) (mcpToolResult, error) {
	source, err := mcpResolveSource(args.str("source"))
	if err != nil {
		return mcpToolResult{}, err
	}
	id := args.str("comic_id")
	if id == "" {
		return mcpToolResult{}, fmt.Errorf("comic_id 不能为空")
	}
	page := mcpClamp(args.intOr("page", 1), 1, 200)
	identity := caller.identityFor(source)

	var payload any
	if source == string(provider.SourceBika) {
		data, berr := bikaComments(ctx, identity, id, page)
		if berr != nil {
			return mcpToolResult{}, berr
		}
		payload = data
	} else {
		q := url.Values{}
		q.Set("mode", "manhua")
		q.Set("aid", id)
		q.Set("page", strconv.Itoa(page))
		ctx2, cancel := context.WithTimeout(ctx, 15*time.Second)
		defer cancel()
		res, aerr := apiClient().APIGet(ctx2, "/forum", q, store.LoadCookies(identity))
		if aerr != nil {
			return mcpToolResult{}, aerr
		}
		payload = sanitizeCommentPayload(decodeAny(res.Data))
	}

	comments := mcpProjectComments(payload)
	return mcpJSONResult(map[string]any{
		"source":   source,
		"comic_id": id,
		"page":     page,
		"count":    len(comments),
		"comments": comments,
	}), nil
}

func mcpToolLeaderboard(ctx context.Context, caller mcpCaller, r *http.Request, args mcpArgs) (mcpToolResult, error) {
	source, err := mcpResolveSource(args.str("source"))
	if err != nil {
		return mcpToolResult{}, err
	}
	p, err := mcpProvider(source)
	if err != nil {
		return mcpToolResult{}, err
	}
	q := provider.LeaderboardQuery{
		Category: args.str("category"),
		Sort:     args.str("sort"),
		Tag:      args.str("tag"),
		Period:   args.str("period"),
		Page:     mcpClamp(args.intOr("page", 1), 1, 100),
	}
	out, err := p.Leaderboard(ctx, caller.identityFor(source), q)
	if err != nil {
		return mcpToolResult{}, err
	}
	res := mcpSummaries(r, caller, source, out, true)
	res["category"] = q.Category
	if q.Sort != "" {
		res["sort"] = q.Sort
	}
	if q.Period != "" {
		res["period"] = q.Period
	}
	res["page"] = q.Page
	// 标签筛选实际是「委托给搜索」实现的（两个上游的榜单接口都没有标签维度）。
	// 必须显式告诉模型当前是按标签收敛的结果，否则它会把「结果变少」当成故障；
	// 同时说明分类在这种情况下不生效，免得它以为做了 标签∩分类 的二维筛选。
	if q.Tag != "" {
		res["filtered_by_tag"] = q.Tag
		res["note"] = "这是按标签搜索的结果（榜单接口本身不支持标签）。" +
			"标签与分类不能叠加：有标签时 category 参数被忽略。"
		delete(res, "category")
	}
	return mcpWithCovers(ctx, res, mcpMaskItems(caller, source, out), mcpCoverLimit(args, mcpCoverDefaultCount)), nil
}

func mcpToolRandom(ctx context.Context, caller mcpCaller, r *http.Request, args mcpArgs) (mcpToolResult, error) {
	source, err := mcpResolveSource(args.str("source"))
	if err != nil {
		return mcpToolResult{}, err
	}
	p, err := mcpProvider(source)
	if err != nil {
		return mcpToolResult{}, err
	}
	out, err := p.Random(ctx, caller.identityFor(source))
	if err != nil {
		return mcpToolResult{}, err
	}
	return mcpWithCovers(ctx, mcpSummaries(r, caller, source, out, false),
		mcpMaskItems(caller, source, out), mcpCoverLimit(args, mcpCoverDefaultCount)), nil
}

func mcpToolFavorites(ctx context.Context, caller mcpCaller, r *http.Request, args mcpArgs) (mcpToolResult, error) {
	source, err := mcpResolveSource(args.str("source"))
	if err != nil {
		return mcpToolResult{}, err
	}
	page := mcpClamp(args.intOr("page", 1), 1, 200)
	identity := caller.identityFor(source)

	if source == string(provider.SourceBika) {
		data, berr := bikaFavoriteList(ctx, identity, page)
		if berr != nil {
			return mcpToolResult{}, berr
		}
		return mcpJSONResult(mcpProjectPage(r, caller, source, data)), nil
	}

	if len(store.LoadCookies(identity)) == 0 {
		return mcpToolResult{}, fmt.Errorf("当前账号还没有可用的 JM 登录态，请用 Basic 认证重新提供账号密码以刷新")
	}
	ctx2, cancel := context.WithTimeout(ctx, 15*time.Second)
	defer cancel()
	res, aerr := apiClient().APIGet(ctx2, "/favorite", favoriteQuery(page, "0"), store.LoadCookies(identity))
	if aerr != nil {
		return mcpToolResult{}, aerr
	}
	data := adaptFavorites(decodeAny(res.Data))
	items := []v2ComicSummary{}
	if content, okc := data["content"].([]map[string]any); okc {
		for _, it := range content {
			if pyStr(it["album_id"]) == "" {
				continue
			}
			items = append(items, v2SummaryFromAdapt(it, false))
		}
	}
	filtered := mcpMaskItems(caller, source, items)
	list := make([]map[string]any, 0, len(filtered))
	for _, it := range filtered {
		list = append(list, mcpSummaryItem(r, it, 0))
	}
	return mcpJSONResult(map[string]any{
		"source": source, "page": page, "count": len(list), "items": list,
	}), nil
}

func mcpToolHistory(ctx context.Context, caller mcpCaller, r *http.Request, args mcpArgs) (mcpToolResult, error) {
	limit := mcpClamp(args.intOr("limit", 20), 1, 100)
	raw := store.AuraListHistory(caller.user, limit)
	items := make([]map[string]any, 0, len(raw))
	for _, it := range raw {
		m := map[string]any{}
		for _, k := range []string{"photo_id", "title", "album_title", "source", "type", "page_index", "timestamp"} {
			if v, ok := it[k]; ok {
				m[k] = v
			}
		}
		items = append(items, m)
	}
	return mcpJSONResult(map[string]any{
		"user": caller.user, "count": len(items), "items": items,
	}), nil
}

func mcpToolPostComment(ctx context.Context, caller mcpCaller, r *http.Request, args mcpArgs) (mcpToolResult, error) {
	source, err := mcpResolveSource(args.str("source"))
	if err != nil {
		return mcpToolResult{}, err
	}
	id := args.str("comic_id")
	content := strings.TrimSpace(args.str("content"))
	if id == "" || content == "" {
		return mcpToolResult{}, fmt.Errorf("comic_id 与 content 都不能为空")
	}
	if n := len([]rune(content)); n > 500 {
		return mcpToolResult{}, fmt.Errorf("评论过长（%d 字），上限 500 字", n)
	}
	if !mcpCommentLimiter.allow("user:"+caller.user, 3) {
		return mcpToolResult{}, fmt.Errorf("发评论过于频繁（10 分钟最多 3 条），请稍后再试")
	}
	replyTo := args.str("reply_to")
	identity := caller.identityFor(source)

	var err2 error
	if source == string(provider.SourceBika) {
		_, err2 = bikaSendComment(ctx, identity, id, content, replyTo)
	} else {
		form := url.Values{}
		form.Set("comment", content)
		form.Set("aid", id)
		if replyTo != "" {
			form.Set("comment_id", replyTo)
		}
		ctx2, cancel := context.WithTimeout(ctx, 20*time.Second)
		defer cancel()
		_, err2 = apiClient().APIPost(ctx2, "/comment", form, store.LoadCookies(identity))
	}

	// 审计：发评论是不可撤销的公开动作，必须留下「谁、在哪、什么时候、结果如何」。
	mcpAudit("post_comment user=%s source=%s comic=%s reply=%s chars=%d err=%v",
		caller.user, source, id, replyTo, len([]rune(content)), err2)
	if err2 != nil {
		return mcpToolResult{}, fmt.Errorf("发送失败: %v", apiErrMsg(err2))
	}
	return mcpJSONResult(map[string]any{
		"ok": true, "source": source, "comic_id": id, "chars": len([]rune(content)),
		"note": "评论已发送并公开可见。",
	}), nil
}

// —— 投影辅助 ——

// mcpProjectComments 把上游评论压成 {cid, nickname, content, likes, time, reply_to}。
// 上游每条评论有十几个字段（徽章、等级、经验、头像路径……），对模型全是噪音。
func mcpProjectComments(payload any) []map[string]any {
	out := []map[string]any{}
	root, _ := payload.(map[string]any)
	if root == nil {
		return out
	}
	// JM 的接口把评论放在 data.list；bika 的既有适配层直接给 list。
	listOwner := root
	if inner, ok := root["data"].(map[string]any); ok {
		listOwner = inner
	}
	list, _ := listOwner["list"].([]any)
	for _, v := range list {
		item, _ := v.(map[string]any)
		if item == nil {
			continue
		}
		m := map[string]any{
			"cid":      pyStr(item["CID"]),
			"nickname": firstNonEmpty(pyStr(item["nickname"]), pyStr(item["name"])),
			"content":  mcpTruncate(pyStr(item["content"]), 1000),
		}
		if lk := pyStr(item["likes"]); lk != "" && lk != "0" {
			m["likes"] = lk
		}
		if t := pyStr(item["addtime"]); t != "" {
			m["time"] = t
		}
		if p := pyStr(item["parent_CID"]); p != "" && p != "0" {
			m["reply_to"] = p
		}
		out = append(out, m)
	}
	return out
}

// mcpProjectPage 处理「{items, folders, pages}」这类分页结果。
func mcpProjectPage(r *http.Request, caller mcpCaller, source string, data any) map[string]any {
	m, _ := data.(map[string]any)
	items, _ := m["items"].([]v2ComicSummary)
	filtered := mcpMaskItems(caller, source, items)
	list := make([]map[string]any, 0, len(filtered))
	for _, it := range filtered {
		list = append(list, mcpSummaryItem(r, it, 0))
	}
	out := map[string]any{"source": source, "count": len(list), "items": list}
	if p, ok := m["pages"]; ok {
		out["pages"] = p
	}
	return out
}

func firstNonEmpty(vals ...string) string {
	for _, v := range vals {
		if strings.TrimSpace(v) != "" {
			return v
		}
	}
	return ""
}

// mcpTruncate 按「字符」截断（不是字节），避免把中文切成乱码。
func mcpTruncate(s string, max int) string {
	rs := []rune(s)
	if len(rs) <= max {
		return s
	}
	return string(rs[:max]) + "…"
}

func mcpClamp(v, lo, hi int) int {
	if v < lo {
		return lo
	}
	if v > hi {
		return hi
	}
	return v
}
