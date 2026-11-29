package app

import (
	"testing"
	"time"
)

// 这个缓存的意义就是「同一话不重复抓那一页 HTML」。三条性质必须成立：
// 命中、过期失效、空结果不缓存。
func TestChapterViewCacheHitAndExpire(t *testing.T) {
	chapterViewReset()
	t.Cleanup(chapterViewReset)

	if _, hit := chapterViewGet("146418"); hit {
		t.Fatal("空缓存不该命中")
	}
	chapterViewPut("146418", "220980", "cdn.example")
	e, hit := chapterViewGet("146418")
	if !hit {
		t.Fatal("写入后应命中")
	}
	if e.scramble != "220980" || e.domain != "cdn.example" {
		t.Errorf("缓存内容 = %+v", e)
	}

	// 直接把过期时间改到过去，验证失效逻辑（不真的等两小时）。
	chapterViewMu.Lock()
	entry := chapterViewCache["146418"]
	entry.expires = time.Now().Add(-time.Second)
	chapterViewCache["146418"] = entry
	chapterViewMu.Unlock()

	if _, hit := chapterViewGet("146418"); hit {
		t.Error("过期条目不该命中")
	}
	if _, still := chapterViewCache["146418"]; still {
		t.Error("过期条目应被清掉")
	}
}

// 写满时必须收敛，不能无限增长。
func TestChapterViewCacheBounded(t *testing.T) {
	chapterViewReset()
	t.Cleanup(chapterViewReset)

	for i := 0; i < chapterViewMax+50; i++ {
		chapterViewPut(string(rune('a'+i%26))+string(rune('a'+i/26)), "220980", nil)
	}
	chapterViewMu.Lock()
	n := len(chapterViewCache)
	chapterViewMu.Unlock()
	if n > chapterViewMax {
		t.Errorf("缓存条目 %d 超过上限 %d", n, chapterViewMax)
	}
}