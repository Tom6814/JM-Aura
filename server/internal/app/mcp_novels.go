package app

// MCP 的小说工具。
//
// 为什么单列一个文件：小说是**纯文本**链路，与漫画完全不同 —— 不需要取图、
// 不需要反置乱、不需要「一页一张」地省上下文。硬塞进 mcp_tools.go 只会让两者的
// 边界变糊（比如有人给小说工具加个 width 参数）。
//
// 与本项目其他小说功能的边界：
//   - 网页端（/novel、阅读器）走 /api/v2/{source}/novel* 这几条 REST 路由；
//   - 这里是给 AI 用的同一份数据，只是加了「按话取正文、剥掉 HTML」的投影。
//
// 只有 jm 有小说。哔咔没有小说接口，所以这四个工具**只认 source=jm**，
// 传 bika 会明确报「该源没有小说」，而不是返回空列表让模型以为「查无此书」。

import (
	"context"
	"fmt"
	"math/rand"
	"net/http"
	"net/url"
	"strings"
	"time"

	"jmaura/internal/store"
)

const (
	// mcpNovelChapterMaxChars 是单话正文的返回上限。
	// JM 小说一话常见 5~15KB 纯文本，长的一话能到几十万字符；一次全塞进上下文
	// 既读不完也会把前后信息挤掉。超限时截断并显式告知总长度与续读方式。
	mcpNovelChapterMaxChars = 60000
)

// mcpNovelSourceCheck 确认该内容源有小说。只有 jm 有。
func mcpNovelSourceCheck(source string) error {
	if source != "jm" {
		return fmt.Errorf("内容源 %s 没有小说（小说只有 jm 源）", source)
	}
	return nil
}

// mcpNovelItem 把上游小说条目压成模型友好的形状。
func mcpNovelItem(r *http.Request, it map[string]any) map[string]any {
	m := map[string]any{
		"novel_id": pyStr(it["novel_id"]),
		"title":    pyStr(it["title"]),
	}
	if a := authorText(it["author"]); a != "" {
		m["author"] = a
	}
	if c := strings.TrimSpace(pyStr(it["category"])); c != "" {
		m["category"] = c
	}
	// 封面走站内代理，并默认给 360px 的小图（与漫画一致）。
	if img := strings.TrimSpace(pyStr(it["image"])); img != "" {
		m["cover_url"] = mcpBaseURL(r) + "/api/image-proxy?url=" + url.QueryEscape(img) + "&w=360"
	}
	return m
}

// mcpToolNovelSearch 按关键词搜索小说。
func mcpToolNovelSearch(ctx context.Context, caller mcpCaller, r *http.Request, args mcpArgs) (mcpToolResult, error) {
	source, err := mcpResolveSource(args.str("source"))
	if err != nil {
		return mcpToolResult{}, err
	}
	if err := mcpNovelSourceCheck(source); err != nil {
		return mcpToolResult{}, err
	}
	kw := args.str("keyword")
	if kw == "" {
		return mcpToolResult{}, fmt.Errorf("keyword 不能为空")
	}
	page := mcpClamp(args.intOr("page", 1), 1, 100)
	order := args.str("sort")
	if order == "" {
		order = "mr"
	}
	res, err := apiClient().NovelSearch(ctx, kw, page, order, store.LoadCookies(caller.identityFor(source)))
	if err != nil {
		return mcpToolResult{}, err
	}
	raw := decodeAny(res.Data)
	items := adaptNovelList(raw)
	list := make([]map[string]any, 0, len(items))
	covers := []string{}
	limit := mcpCoverLimit(args, mcpCoverDefaultCount)
	for _, it := range items {
		if pyStr(it["novel_id"]) == "" {
			continue
		}
		list = append(list, mcpNovelItem(r, it))
		if len(covers) < limit {
			covers = append(covers, strings.TrimSpace(pyStr(it["image"])))
		}
	}
	out := map[string]any{"source": source, "keyword": kw, "page": page, "count": len(list), "items": list}
	if rm := rawMap(raw); rm != nil {
		if t := toInt(rm["total"]); t > 0 {
			out["total"] = t
		}
		// 上游有时把「关键词更像作品名」的情况做成跳转，模型拿到这个 id 才能继续。
		if aid := strings.TrimSpace(pyStr(rm["redirect_aid"])); aid != "" {
			out["redirect_comic_id"] = aid
		}
	}
	if len(list) == 0 {
		out["hint"] = "没有匹配的小说。小说只有 jm 源；关键词可换作者名或作品名里的词。"
	}
	return mcpWithCoverURLs(ctx, out, covers), nil
}

// mcpToolNovel 读小说详情 + 章节表（默认 40 话，可翻页）。
func mcpToolNovel(ctx context.Context, caller mcpCaller, r *http.Request, args mcpArgs) (mcpToolResult, error) {
	source, err := mcpResolveSource(args.str("source"))
	if err != nil {
		return mcpToolResult{}, err
	}
	if err := mcpNovelSourceCheck(source); err != nil {
		return mcpToolResult{}, err
	}
	nid := args.str("novel_id")
	if nid == "" {
		return mcpToolResult{}, fmt.Errorf("novel_id 不能为空")
	}
	res, err := apiClient().NovelDetail(ctx, nid, store.LoadCookies(caller.identityFor(source)))
	if err != nil {
		return mcpToolResult{}, err
	}
	d := adaptNovelDetail(decodeRawMap(res.Data))

	all := []v2NovelChapterSummary{}
	if eps, ok := d["chapter_list"].([]map[string]any); ok {
		for idx, ep := range eps {
			cid := pyStr(ep["id"])
			if cid == "" {
				continue
			}
			all = append(all, v2NovelChapterSummary{ID: cid, Title: pyStr(ep["title"]), Order: idx})
		}
	}

	// 章节表分页口径与漫画一致：默认 40，显式 0 才要全部。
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

	out := map[string]any{
		"source":           source,
		"novel_id":         nid,
		"title":            pyStr(d["title"]),
		"chapter_count":    len(all),
		"chapter_offset":   offset,
		"chapter_returned": len(chapters),
		"chapters":         chapters,
	}
	if a := authorText(d["author"]); a != "" {
		out["author"] = a
	}
	if desc := strings.TrimSpace(pyStr(d["description"])); desc != "" {
		out["description"] = mcpTruncate(desc, 4000)
	}
	if tags, ok := d["tags"].([]string); ok && len(tags) > 0 {
		out["tags"] = tags
	}
	if isFav, ok := d["is_favorite"].(*bool); ok && isFav != nil {
		out["is_favorite"] = *isFav
	}
	if next := offset + len(chapters); next < len(all) {
		out["chapter_next_offset"] = next
		out["chapter_hint"] = fmt.Sprintf(
			"章节表共 %d 话，这里只给了第 %d~%d 话。要看后面的，把 chapter_offset 设为 %d 再调一次。",
			len(all), offset+1, next, next)
	}
	if len(all) == 0 {
		out["hint"] = "这部小说没有返回章节目录，可能已被下架或需要登录。"
	}

	covers := []string{}
	if mcpCoverLimit(args, 1) > 0 {
		covers = append(covers, strings.TrimSpace(pyStr(d["image"])))
	}
	return mcpWithCoverURLs(ctx, out, covers), nil
}

// mcpToolNovelChapter 取一话正文（纯文本）。
func mcpToolNovelChapter(ctx context.Context, caller mcpCaller, r *http.Request, args mcpArgs) (mcpToolResult, error) {
	source, err := mcpResolveSource(args.str("source"))
	if err != nil {
		return mcpToolResult{}, err
	}
	if err := mcpNovelSourceCheck(source); err != nil {
		return mcpToolResult{}, err
	}
	cid := args.str("chapter_id")
	if cid == "" {
		return mcpToolResult{}, fmt.Errorf("chapter_id 不能为空")
	}
	lang := args.str("lang")
	switch lang {
	case "tw", "cn":
	default:
		lang = "tw" // 与网页端一致：上游默认繁体
	}
	res, err := apiClient().NovelChapter(ctx, cid, lang, store.LoadCookies(caller.identityFor(source)))
	if err != nil {
		return mcpToolResult{}, err
	}
	d := adaptNovelChapter(decodeRawMap(res.Data))
	// 上游给的是带内联样式的 HTML；模型读 HTML 标签纯属浪费 token，
	// 复用导出 txt/epub 那套规整逻辑，段落之间保留空行。
	text := novelHTMLToText(pyStr(d["content"]))

	out := map[string]any{
		"source":     source,
		"chapter_id": pyStr(d["chapter_id"]),
		"title":      pyStr(d["title"]),
		"lang":       lang,
		"chars":      len([]rune(text)),
	}
	if cidOut := pyStr(d["chapter_id"]); cidOut == "" {
		out["chapter_id"] = cid
	}
	if text == "" {
		out["content"] = ""
		out["hint"] = "这一话没有正文（可能未购买/未登录，或上游返回空）。"
		return mcpJSONResult(out), nil
	}
	runes := []rune(text)
	if len(runes) > mcpNovelChapterMaxChars {
		out["content"] = string(runes[:mcpNovelChapterMaxChars])
		out["truncated"] = true
		out["hint"] = fmt.Sprintf(
			"正文共 %d 字符，这里只给了前 %d 字符（单次返回上限）。需要后续内容请让用户到站点阅读，或分段索取。",
			len(runes), mcpNovelChapterMaxChars)
		return mcpJSONResult(out), nil
	}
	out["content"] = text
	return mcpJSONResult(out), nil
}

// mcpToolNovelFavorites 读当前账号的小说收藏（需登录）。
func mcpToolNovelFavorites(ctx context.Context, caller mcpCaller, r *http.Request, args mcpArgs) (mcpToolResult, error) {
	source, err := mcpResolveSource(args.str("source"))
	if err != nil {
		return mcpToolResult{}, err
	}
	if err := mcpNovelSourceCheck(source); err != nil {
		return mcpToolResult{}, err
	}
	page := mcpClamp(args.intOr("page", 1), 1, 200)
	res, err := apiClient().NovelFavorites(ctx, page, "", "mr", store.LoadCookies(caller.identityFor(source)))
	if err != nil {
		if is401Err(err) {
			return mcpErrorResult("这本收藏列表需要登录：请带上 Authorization 头（本站账号），" +
				"或让用户在站内登录后再试。"), nil
		}
		return mcpToolResult{}, err
	}
	data := adaptNovelFavorites(decodeAny(res.Data))
	items, _ := data["content"].([]map[string]any)
	list := make([]map[string]any, 0, len(items))
	covers := []string{}
	limit := mcpCoverLimit(args, mcpCoverDefaultCount)
	for _, it := range items {
		if pyStr(it["novel_id"]) == "" {
			continue
		}
		list = append(list, mcpNovelItem(r, it))
		if len(covers) < limit {
			covers = append(covers, strings.TrimSpace(pyStr(it["image"])))
		}
	}
	out := map[string]any{"source": source, "page": page, "count": len(list), "items": list}
	if t := toInt(data["total"]); t > 0 {
		out["total"] = t
	}
	return mcpWithCoverURLs(ctx, out, covers), nil
}

// mcpWithCoverURLs 给任意结果附上封面图像块。
//
// 与漫画列表的 mcpWithCovers 分开写，是因为小说条目不是 v2ComicSummary：
// 硬要共用就得为「拿封面 URL」加一层接口，反而更绕。两者都走同一条封面取图链路
// （mcpCoverContents → coverFetchBody + imgThumbs），所以缓存与镜像回退是共享的。
func mcpWithCoverURLs(ctx context.Context, res map[string]any, rawURLs []string) mcpToolResult {
	filtered := make([]string, 0, len(rawURLs))
	for _, u := range rawURLs {
		if strings.TrimSpace(u) != "" {
			filtered = append(filtered, u)
		}
	}
	if len(filtered) == 0 {
		return mcpJSONResult(res)
	}
	imgs := mcpCoverContents(ctx, filtered)
	if len(imgs) == 0 {
		return mcpJSONResult(res)
	}
	if len(imgs) == 1 {
		res["cover_note"] = "这条消息里附了 1 张封面图。"
	} else {
		res["cover_note"] = fmt.Sprintf("这条消息里附了 %d 张封面图，依次对应 items[0] 到 items[%d]。", len(imgs), len(imgs)-1)
	}
	out := mcpJSONResult(res)
	out.Content = append(out.Content, imgs...)
	return out
}

// mcpToolNovelComments 读小说评论区。
//
// 与漫画评论同一条上游 /forum，只是 mode=novel & nid=（漫画是 manhua & aid=）。
// 投影复用 mcpProjectComments，避免两套解析对同一份响应给出不同字段。
func mcpToolNovelComments(ctx context.Context, caller mcpCaller, r *http.Request, args mcpArgs) (mcpToolResult, error) {
	source, err := mcpResolveSource(args.str("source"))
	if err != nil {
		return mcpToolResult{}, err
	}
	if err := mcpNovelSourceCheck(source); err != nil {
		return mcpToolResult{}, err
	}
	nid := args.str("novel_id")
	if nid == "" {
		return mcpToolResult{}, fmt.Errorf("novel_id 不能为空")
	}
	page := mcpClamp(args.intOr("page", 1), 1, 200)
	cctx, cancel := context.WithTimeout(ctx, 15*time.Second)
	defer cancel()
	res, err := apiClient().NovelComments(cctx, nid, page, store.LoadCookies(caller.identityFor(source)))
	if err != nil {
		return mcpToolResult{}, err
	}
	comments := mcpProjectComments(sanitizeCommentPayload(decodeAny(res.Data)))
	return mcpJSONResult(map[string]any{
		"source":   source,
		"novel_id": nid,
		"page":     page,
		"count":    len(comments),
		"comments": comments,
	}), nil
}

// mcpToolPostNovelComment 以当前账号身份给小说发评论。
// 与漫画发评论同一条纪律：写开关控制是否注册、限流 3 条/10 分钟、审计留痕（不记正文）。
func mcpToolPostNovelComment(ctx context.Context, caller mcpCaller, r *http.Request, args mcpArgs) (mcpToolResult, error) {
	source, err := mcpResolveSource(args.str("source"))
	if err != nil {
		return mcpToolResult{}, err
	}
	if err := mcpNovelSourceCheck(source); err != nil {
		return mcpToolResult{}, err
	}
	nid := args.str("novel_id")
	content := strings.TrimSpace(args.str("content"))
	if nid == "" || content == "" {
		return mcpToolResult{}, fmt.Errorf("novel_id 与 content 都不能为空")
	}
	if n := len([]rune(content)); n > 500 {
		return mcpToolResult{}, fmt.Errorf("评论过长（%d 字），上限 500 字", n)
	}
	if !mcpCommentLimiter.allow("user:"+caller.user, 3) {
		return mcpToolResult{}, fmt.Errorf("发评论过于频繁（10 分钟最多 3 条），请稍后再试")
	}
	replyTo := args.str("reply_to")
	cctx, cancel := context.WithTimeout(ctx, 20*time.Second)
	defer cancel()
	_, err2 := apiClient().NovelSendComment(cctx, nid, content, replyTo, store.LoadCookies(caller.identityFor(source)))

	mcpAudit("post_novel_comment user=%s source=%s novel=%s reply=%s chars=%d err=%v",
		caller.user, source, nid, replyTo, len([]rune(content)), err2)
	if err2 != nil {
		return mcpToolResult{}, fmt.Errorf("发送失败: %v", apiErrMsg(err2))
	}
	return mcpJSONResult(map[string]any{
		"ok": true, "source": source, "novel_id": nid, "chars": len([]rune(content)),
		"note": "评论已发送并公开可见。",
	}), nil
}

// mcpToolNovelList 小说列表（等价于漫画的「榜单」：按排序浏览）。
func mcpToolNovelList(ctx context.Context, caller mcpCaller, r *http.Request, args mcpArgs) (mcpToolResult, error) {
	source, err := mcpResolveSource(args.str("source"))
	if err != nil {
		return mcpToolResult{}, err
	}
	if err := mcpNovelSourceCheck(source); err != nil {
		return mcpToolResult{}, err
	}
	page := mcpClamp(args.intOr("page", 1), 1, 100)
	order := args.str("sort")
	if order == "" {
		order = "mr"
	}
	res, err := apiClient().NovelList(ctx, page, order, store.LoadCookies(caller.identityFor(source)))
	if err != nil {
		return mcpToolResult{}, err
	}
	raw := decodeAny(res.Data)
	items := adaptNovelList(raw)
	list := make([]map[string]any, 0, len(items))
	covers := []string{}
	limit := mcpCoverLimit(args, mcpCoverDefaultCount)
	for _, it := range items {
		if pyStr(it["novel_id"]) == "" {
			continue
		}
		list = append(list, mcpNovelItem(r, it))
		if len(covers) < limit {
			covers = append(covers, strings.TrimSpace(pyStr(it["image"])))
		}
	}
	out := map[string]any{"source": source, "sort": order, "page": page, "count": len(list), "items": list}
	if rm := rawMap(raw); rm != nil {
		if t := toInt(rm["total"]); t > 0 {
			out["total"] = t
		}
	}
	return mcpWithCoverURLs(ctx, out, covers), nil
}

// mcpToolNovelRandom 随机推荐小说。
//
// 上游没有随机接口，这里与漫画同样的思路：随机挑「排序 × 页码」组合取几页，
// 打散去重后取前 10。比「固定第一页」有用得多 —— 否则每次随机都是同一批。
func mcpToolNovelRandom(ctx context.Context, caller mcpCaller, r *http.Request, args mcpArgs) (mcpToolResult, error) {
	source, err := mcpResolveSource(args.str("source"))
	if err != nil {
		return mcpToolResult{}, err
	}
	if err := mcpNovelSourceCheck(source); err != nil {
		return mcpToolResult{}, err
	}
	ck := store.LoadCookies(caller.identityFor(source))
	orders := []string{"mr", "mv", "tf"}
	seen := map[string]bool{}
	list := make([]map[string]any, 0, mcpCoverMaxCount)
	covers := []string{}
	limit := mcpCoverLimit(args, mcpCoverDefaultCount)
	for _, order := range orders {
		if len(list) >= 10 {
			break
		}
		page := rand.Intn(20) + 1
		res, rerr := apiClient().NovelList(ctx, page, order, ck)
		if rerr != nil {
			continue
		}
		for _, it := range adaptNovelList(decodeAny(res.Data)) {
			id := pyStr(it["novel_id"])
			if id == "" || seen[id] {
				continue
			}
			seen[id] = true
			list = append(list, mcpNovelItem(r, it))
			if len(covers) < limit {
				covers = append(covers, strings.TrimSpace(pyStr(it["image"])))
			}
			if len(list) >= 10 {
				break
			}
		}
	}
	out := map[string]any{"source": source, "count": len(list), "items": list}
	if len(list) == 0 {
		out["hint"] = "这次没取到小说，可以重试或改用 search_novels。"
	}
	return mcpWithCoverURLs(ctx, out, covers), nil
}
