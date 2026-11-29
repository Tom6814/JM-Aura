package app

// 章节视图模板（chapter_view_template）的提取结果缓存。
//
// 背景：JM 的 /chapter 接口经常不返回 scramble_id 与 data_original_domain，
// 此时 fetchJmChapter 会回退去抓 /chapter_view_template 这一整页 HTML 再正则提取。
// 那个 URL 带 `v=<当前时间戳>`，天生不可缓存，实测单次要 0.6~1 秒。
//
// 影响面：
//   - 阅读器每打开一话付一次（已有问题，只是不太显眼）；
//   - MCP 逐页取图时**每页**都要付一次，89 页的章节会平白多等一分半钟，直接不可用。
//
// 缓存的安全性：
//   - scramble_id 是算法常量（固定 220980），一话内绝不变；
//   - data_original_domain 只是「优先尝试哪个图床」的提示，取图失败时
//     chapterImageCandidates 本来就会回落到 apiClient().ImageDomains() 逐个重试，
//     所以缓存一个过期域名不会导致取图失败，最多多试一次。
//
// 因此这个缓存的正确性风险很低，收益却很直接：同一话的第二次访问起省掉整整一次页面请求。

import (
	"sync"
	"time"
)

const (
	// chapterViewTTL 与章节接口的缓存 TTL 对齐（2 小时），同一话在被反复打开时无需重抓。
	chapterViewTTL = 2 * time.Hour
	// chapterViewMax 是缓存条目上限。每条约几十字节，够用且不会涨。
	chapterViewMax = 512
)

type chapterViewEntry struct {
	scramble string
	domain   any
	expires  time.Time
}

var (
	chapterViewMu    sync.Mutex
	chapterViewCache = map[string]chapterViewEntry{}
)

func chapterViewGet(photoID string) (chapterViewEntry, bool) {
	chapterViewMu.Lock()
	defer chapterViewMu.Unlock()
	e, ok := chapterViewCache[photoID]
	if !ok {
		return chapterViewEntry{}, false
	}
	if time.Now().After(e.expires) {
		delete(chapterViewCache, photoID)
		return chapterViewEntry{}, false
	}
	return e, true
}

func chapterViewPut(photoID, scramble string, domain any) {
	chapterViewMu.Lock()
	defer chapterViewMu.Unlock()
	// 到期清理：只在真的写满时扫一次，避免热路径上遍历全表。
	if len(chapterViewCache) >= chapterViewMax {
		now := time.Now()
		for k, v := range chapterViewCache {
			if now.After(v.expires) {
				delete(chapterViewCache, k)
			}
		}
		if len(chapterViewCache) >= chapterViewMax {
			chapterViewCache = map[string]chapterViewEntry{}
		}
	}
	chapterViewCache[photoID] = chapterViewEntry{
		scramble: scramble,
		domain:   domain,
		expires:  time.Now().Add(chapterViewTTL),
	}
}

// chapterViewReset 仅供测试清空缓存（测试之间不互相影响）。
func chapterViewReset() {
	chapterViewMu.Lock()
	defer chapterViewMu.Unlock()
	chapterViewCache = map[string]chapterViewEntry{}
}