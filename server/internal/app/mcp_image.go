package app

// MCP 图片链路：把某一话的第 N 页取出来，必要时反置乱 + 缩放，然后作为图像内容块回给模型。
//
// 为什么拆成「页码清单 + 单页取图」两个工具：
// JM 一章常见 80~130 页，单页 80~300KB。整章一次塞给模型是 10~30MB，
// base64 再涨三分之一，任何客户端都承受不了。先给清单（纯文本、几乎零成本），
// 再让模型按需取页，成本才可控、可见。
//
// 为什么输出 JPEG 而不是 WebP：Go 标准库的 jpeg 编码器够用且无依赖；
// WebP 编码要么依赖 cgo，要么引第三方纯 Go 实现，违反项目「不引 cgo」的底线。

import (
	"bytes"
	"container/list"
	"context"
	"encoding/base64"
	"fmt"
	"io"
	"net/http"
	"net/url"
	"strconv"
	"strings"
	"sync"

	"jmaura/internal/provider"
)

const (
	mcpImageDefaultWidth = 720
	mcpImageMinWidth     = 320
	mcpImageMaxWidth     = 1200
	// mcpImageCacheBytes 是「已缩放完毕、可直接回发」的结果缓存上限。
	// 与封面/章节图缓存分开：那些是给浏览器用的（按 URL 缓存一年），
	// 这里的键含目标宽度，混在一起会让两边的 LRU 互相挤掉。
	mcpImageCacheBytes = 48 << 20
)

var mcpImageCache = &imgThumbCache{
	order: list.New(), items: map[string]*list.Element{}, max: mcpImageCacheBytes,
}

// mcpChapterDetail 取章节详情。jm 走 provider（自带空壳检测与负缓存修复），
// bika 走既有适配层（章节 id 形如 "<comicID>:<order>"）。
func mcpChapterDetail(ctx context.Context, caller mcpCaller, source, chapterID string) (v2ChapterDetail, error) {
	p, err := mcpProvider(source)
	if err != nil {
		return v2ChapterDetail{}, err
	}
	out, err := p.Chapter(ctx, caller.identityFor(source), chapterID)
	if err != nil {
		return v2ChapterDetail{}, err
	}
	detail, ok := out.(v2ChapterDetail)
	if !ok {
		return v2ChapterDetail{}, fmt.Errorf("章节数据格式异常")
	}
	if len(detail.Images) == 0 {
		return v2ChapterDetail{}, fmt.Errorf("本章暂时取不到图片（上游可能临时故障），请稍后重试")
	}
	return detail, nil
}

// mcpPageURL 返回某一页「人能点击直接打开」的地址，不取图字节。
func mcpPageURL(r *http.Request, source string, detail v2ChapterDetail, index int) string {
	if index < 0 || index >= len(detail.Images) {
		return ""
	}
	base := mcpBaseURL(r)
	if base == "" {
		return ""
	}
	img := detail.Images[index]

	if source == string(provider.SourceBika) {
		// bika 的 URL 已经是站内代理地址（/api/image-proxy?url=...）。
		if img.URL != nil && *img.URL != "" {
			return base + *img.URL
		}
		return ""
	}

	// jm：走章节图接口。带 scramble 时服务端负责还原；
	// 不带时前端自己用 canvas 还原，但这里给的是给「人看」的链接，所以带上更保险。
	photoID := pyStr(detail.Raw["photo_id"])
	if photoID == "" {
		return ""
	}
	u := base + "/api/chapter_image/" + url.PathEscape(photoID) + "/" + url.PathEscape(img.Name)
	q := url.Values{}
	if dom := pyStr(detail.Raw["data_original_domain"]); dom != "" {
		q.Set("domain", dom)
	}
	if sc := pyStr(detail.Raw["scramble_id"]); sc != "" && sc != "0" {
		q.Set("scramble", sc)
	}
	if enc := q.Encode(); enc != "" {
		u += "?" + enc
	}
	return u
}

// mcpChapterPageURL 是给「某章第 N 页」用的便捷包装。
func mcpChapterPageURL(r *http.Request, caller mcpCaller, source, chapterID string, page int) string {
	ctx, cancel := context.WithTimeout(r.Context(), 15*1e9)
	defer cancel()
	detail, err := mcpChapterDetail(ctx, caller, source, chapterID)
	if err != nil {
		return ""
	}
	return mcpPageURL(r, source, detail, page-1)
}

// mcpChapterPageImage 取第 page 页（从 1 开始）的图片字节，已按 width 缩放。
func mcpChapterPageImage(ctx context.Context, caller mcpCaller, source, chapterID string, page, width int) ([]byte, string, error) {
	detail, err := mcpChapterDetail(ctx, caller, source, chapterID)
	if err != nil {
		return nil, "", err
	}
	if page > len(detail.Images) {
		return nil, "", fmt.Errorf("页码超出范围：本章共 %d 页", len(detail.Images))
	}
	idx := page - 1

	key := strings.Join([]string{source, chapterID, strconv.Itoa(idx), strconv.Itoa(width)}, "|")
	if data, ct, hit := mcpImageCache.get(key); hit {
		return data, ct, nil
	}

	var raw []byte
	var rawCT string
	if source == string(provider.SourceBika) {
		raw, rawCT, err = mcpFetchBikaPage(ctx, detail, idx)
	} else {
		raw, rawCT, err = mcpFetchJMPage(ctx, detail, idx)
	}
	if err != nil {
		return nil, "", err
	}
	if len(raw) == 0 {
		return nil, "", fmt.Errorf("这一页取不到内容")
	}

	out, ct := mcpFitWidth(raw, width)
	if len(out) == 0 {
		out, ct = raw, rawCT
	}
	mcpImageCache.put(key, out, ct)
	return out, ct, nil
}

// mcpFetchJMPage 取 JM 章节原图；需要时反置乱。返回的字节可能仍是置乱的，
// 是否需要还原由 dlSegmentationNum 判定（与原阅读链路完全一致的条件）。
func mcpFetchJMPage(ctx context.Context, detail v2ChapterDetail, idx int) ([]byte, string, error) {
	photoID := pyStr(detail.Raw["photo_id"])
	name := detail.Images[idx].Name
	if photoID == "" || name == "" {
		return nil, "", fmt.Errorf("章节缺少图片标识")
	}
	domain := pyStr(detail.Raw["data_original_domain"])
	scrambleID := atoiDefault(pyStr(detail.Raw["scramble_id"]), 0)

	ctx, cancel := context.WithTimeout(ctx, chapterImageTimeout)
	defer cancel()

	candidates := chapterImageCandidates(domain)
	res := chapterImageFetchMerged(ctx, chapterImageFlightKey(photoID, name), func(fctx context.Context) imgFetchResult {
		return fetchChapterImageRaw(fctx, candidates, photoID, name)
	})
	if res.err != nil {
		return nil, "", fmt.Errorf("取图失败：%s", res.err.Error())
	}
	body := res.body
	ct := res.ct

	// 与原阅读链路相同的判定：GIF 不置乱、epsID < scrambleID 的章节也不置乱。
	epsID := atoiDefault(photoID, 0)
	picName := name
	if i := strings.Index(name, "."); i > 0 {
		picName = name[:i]
	}
	needDecode := scrambleID > 0 &&
		!strings.HasSuffix(strings.ToLower(name), ".gif") &&
		dlSegmentationNum(epsID, scrambleID, picName) > 1
	if !needDecode {
		return body, ct, nil
	}

	// 复用阅读链路的解码缓存：同一页往往已经被某个浏览器请求解过一次，
	// 这里直接命中，省掉 2 核机器上 100~300ms 的整幅解码。
	ckey := chapterImageDecodeKey(scrambleID, photoID, name)
	if data, dct, hit := imgDecoded.get(ckey); hit {
		return data, dct, nil
	}
	data, dct, ok := decodeChapterImage(ctx, body, epsID, scrambleID, picName)
	if !ok {
		// 还原失败就退回原图：宁可给一张乱的，也别给空。
		return body, ct, nil
	}
	imgDecoded.put(ckey, data, dct)
	return data, dct, nil
}

// mcpFetchBikaPage 取哔咔章节原图。哔咔图片不置乱，直接抓。
// URL 用的是既有适配层产出的站内代理地址，从中还原出上游真实地址再直连，
// 避免我们自己的 HTTP 接口绕一圈（也避免在被代理的情况下解析到 127.0.0.1）。
func mcpFetchBikaPage(ctx context.Context, detail v2ChapterDetail, idx int) ([]byte, string, error) {
	img := detail.Images[idx]
	if img.URL == nil || *img.URL == "" {
		return nil, "", fmt.Errorf("章节缺少图片地址")
	}
	target := *img.URL
	if u, err := url.Parse(target); err == nil {
		if raw := u.Query().Get("url"); raw != "" {
			target = raw
		}
	}
	if !strings.HasPrefix(target, "http://") && !strings.HasPrefix(target, "https://") {
		return nil, "", fmt.Errorf("图片地址不合法")
	}

	ctx, cancel := context.WithTimeout(ctx, chapterImageTimeout)
	defer cancel()

	resp, err := openImageStream(ctx, target)
	if err != nil {
		return nil, "", fmt.Errorf("取图失败：%s", err.Error())
	}
	defer drainClose(resp)
	if resp.StatusCode != 200 {
		return nil, "", fmt.Errorf("上游返回 %d", resp.StatusCode)
	}
	// 与章节图链路同一个上限：超限说明这不是一页正常漫画图，直接判失败，
	// 免得把几百 MB 的异常响应读进内存（部署机只有 2GB）。
	body, rerr := io.ReadAll(io.LimitReader(resp.Body, imgDecodeMaxBody+1))
	if rerr != nil {
		return nil, "", fmt.Errorf("读取图片失败：%s", rerr.Error())
	}
	if len(body) > imgDecodeMaxBody {
		return nil, "", fmt.Errorf("图片过大")
	}
	return body, resp.Header.Get("Content-Type"), nil
}

// mcpFitWidth 把图片缩到目标宽度。只在源图更宽时才缩放；否则原样返回，
// 省掉一次整幅解码 + 重编码（与原封面链路同一策略）。
func mcpFitWidth(raw []byte, width int) ([]byte, string) {
	if !coverNeedsScale(raw, width) {
		return raw, detectImageCT(raw)
	}
	data, ct, ok := imgDownscale(raw, width)
	if !ok {
		return nil, ""
	}
	return data, ct
}

// detectImageCT 用内容嗅探定 mime。上游 Content-Type 常常缺失或写成 octet-stream，
// 而 MCP 的 image 内容块必须带准确的 mimeType，否则客户端可能拒绝渲染。
func detectImageCT(raw []byte) string {
	ct := sniffImageType(raw)
	if ct == "" {
		return "image/jpeg"
	}
	return ct
}

func sniffImageType(raw []byte) string {
	if len(raw) < 12 {
		return ""
	}
	switch {
	case bytes.HasPrefix(raw, []byte{0xFF, 0xD8, 0xFF}):
		return "image/jpeg"
	case bytes.HasPrefix(raw, []byte{0x89, 'P', 'N', 'G'}):
		return "image/png"
	case bytes.HasPrefix(raw, []byte("GIF8")):
		return "image/gif"
	case bytes.HasPrefix(raw, []byte("RIFF")) && bytes.HasPrefix(raw[8:], []byte("WEBP")):
		return "image/webp"
	}
	return ""
}

// mcpBase64 是 base64 编码的薄封装。MCP 的 image 内容块要求裸 base64（不带 data: 前缀）。
func mcpBase64(b []byte) string {
	return base64.StdEncoding.EncodeToString(b)
}

// —— 封面图像块 ——
//
// 为什么需要：原先工具只回一个 cover_url 字符串，模型看到的是一行链接，
// **看不到画面**。让它先看到封面再决定要不要细看，检索质量差别很大。
//
// 复用站内封面取图链路（coverFetchBody 的镜像回退 + imgThumbs 的字节上限 LRU），
// 不另起一套抓取逻辑：封面会随机挂连接、同一张图在不同镜像上分辨率不同，
// 这些坑那条链路已经踩平了。

const (
	// mcpCoverDefaultCount 是默认附带几张封面图。搜索结果一页常有几十条，
	// 全给会把上下文塞满；默认 3 张足够让模型认出「是不是这部」。
	mcpCoverDefaultCount = 3
	mcpCoverMaxCount     = 8
	// mcpPreviewMaxCount 限制「章节页预览」一次最多取几页。
	// 上限压得很低：每页都是一次上游取图 + 解码，且每张都要占上下文。
	mcpPreviewMaxCount = 4
	// mcpCoverWidth 是封面图块的宽度。手机屏幕上一眼能认出的最小尺寸，
	// 同时把单张控制在 20~40KB，三张的 base64 增量约 100KB。
	mcpCoverWidth = 360
)

// mcpCoverImage 取一张封面的字节与 mime。失败返回 nil（调用方静默跳过）。
func mcpCoverImage(ctx context.Context, rawURL string, width int) ([]byte, string) {
	u, err := url.Parse(strings.TrimSpace(rawURL))
	if err != nil || (u.Scheme != "http" && u.Scheme != "https") || u.Host == "" {
		return nil, ""
	}
	cacheKey := strconv.Itoa(width) + "|" + u.String()
	if data, ct, hit := imgThumbs.get(cacheKey); hit {
		return data, ct
	}
	body, ct, _, ferr := coverFlightDo(ctx, cacheKey, func(c context.Context) ([]byte, string, int, error) {
		b, ctype, e := coverFetchBody(c, u, width, false)
		if e != nil {
			return nil, "", 0, e
		}
		return b, ctype, http.StatusOK, nil
	})
	if ferr != nil || len(body) == 0 {
		return nil, ""
	}
	if coverNeedsScale(body, width) {
		if out, oct, ok := imgDownscale(body, width); ok {
			imgThumbs.put(cacheKey, out, oct)
			return out, oct
		}
		// 缩放失败就原样给：总比不给强，客户端自己会缩。
	}
	if ct == "" || !strings.HasPrefix(ct, "image/") {
		ct = detectImageCT(body)
	}
	imgThumbs.put(cacheKey, body, ct)
	return body, ct
}

// mcpCoverContents 并发取若干张封面，按入参顺序返回图像内容块。
// 任何一张失败都只是少一张，不影响整次调用 —— 封面是锦上添花，不能拖垮搜索。
func mcpCoverContents(ctx context.Context, rawURLs []string) []mcpContent {
	if len(rawURLs) == 0 {
		return nil
	}
	type slot struct {
		data []byte
		mime string
	}
	slots := make([]slot, len(rawURLs))
	var wg sync.WaitGroup
	// 上限 4 并发：封面取图是纯 IO 等待，但上游对突发并发不友好（会挂连接）。
	sem := make(chan struct{}, 4)
	for i, raw := range rawURLs {
		if strings.TrimSpace(raw) == "" {
			continue
		}
		wg.Add(1)
		go func(i int, raw string) {
			defer wg.Done()
			sem <- struct{}{}
			defer func() { <-sem }()
			data, mime := mcpCoverImage(ctx, raw, mcpCoverWidth)
			slots[i] = slot{data: data, mime: mime}
		}(i, raw)
	}
	wg.Wait()

	out := make([]mcpContent, 0, len(rawURLs))
	for _, s := range slots {
		if len(s.data) == 0 {
			continue
		}
		out = append(out, mcpContent{
			Type:     "image",
			Data:     mcpBase64(s.data),
			MimeType: s.mime,
		})
	}
	return out
}

// mcpCoverLimit 解析 covers 参数：缺省用 defaultCount，负数按 0 处理，超过上限则裁剪。
func mcpCoverLimit(a mcpArgs, defaultCount int) int {
	if _, ok := a["covers"]; !ok {
		return defaultCount
	}
	n := a.intOr("covers", defaultCount)
	if n < 0 {
		n = 0
	}
	if n > mcpCoverMaxCount {
		n = mcpCoverMaxCount
	}
	return n
}

// mcpRawCovers 取出前 n 条作品的上游封面地址（未代理的原始地址）。
func mcpRawCovers(items []v2ComicSummary, n int) []string {
	if n <= 0 {
		return nil
	}
	out := make([]string, 0, n)
	for _, it := range items {
		if len(out) >= n {
			break
		}
		if it.CoverURL == nil {
			out = append(out, "")
			continue
		}
		out = append(out, strings.TrimSpace(*it.CoverURL))
	}
	return out
}
