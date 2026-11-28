package jm

import (
	"context"
	"io"
	"net/http"
	"net/http/httptest"
	"net/url"
	"sync/atomic"
	"testing"
	"time"
)

// ── 空壳响应的识别 ──────────────────────────────────────────────────────────

func TestIsEmptyPayload(t *testing.T) {
	cases := []struct {
		name string
		path string
		data string
		want bool
	}{
		{"chapter 空图片数组", "/chapter", `{"id":1,"name":"x","images":[]}`, true},
		{"chapter 有空格的空数组", "/chapter", `{"images":[  ]}`, true},
		{"chapter 正常图片", "/chapter", `{"images":["00001.webp"]}`, false},
		{"chapter 没有 images 字段", "/chapter", `{"code":401,"errorMsg":"nope"}`, false},
		{"chapter 非法 JSON", "/chapter", `not json`, false},
		{"其它接口的空调数组不判空", "/album", `{"images":[]}`, false},
	}
	for _, c := range cases {
		if got := isEmptyPayload(c.path, []byte(c.data)); got != c.want {
			t.Errorf("%s: isEmptyPayload(%q, %s) = %v，期望 %v", c.name, c.path, c.data, got, c.want)
		}
	}
}

// TestEmptyChapterPayloadIsNotCachedLong 是这次线上故障的回归测试：
// 上游回 code:200 但 images:[] 时，不能按 /chapter 的正常 TTL（2 小时）缓存，
// 否则这一章会对所有用户连续两小时显示「本话没有可用图片」。
func TestEmptyChapterPayloadIsNotCachedLong(t *testing.T) {
	var hits atomic.Int64
	empty := atomic.Bool{}
	empty.Store(true)

	ts := httptest.NewTLSServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		hits.Add(1)
		if empty.Load() {
			io.WriteString(w, jsonEnvelope(`{"id":1,"name":"x","images":[]}`))
			return
		}
		io.WriteString(w, jsonEnvelope(`{"id":1,"name":"x","images":["00001.webp","00002.webp"]}`))
	}))
	defer ts.Close()
	c := newTestClient(t, ts)
	ctx := context.Background()
	q := url.Values{"id": {"1"}}

	if _, err := c.APIGet(ctx, "/chapter", q, nil); err != nil {
		t.Fatalf("首次调用失败: %v", err)
	}

	// 空壳只应做短负缓存：直接看缓存条目的过期时间，确认远小于 2 小时。
	cache := c.cache.Load()
	key := apiCacheKey(http.MethodGet, "/chapter", q, nil)
	cache.mu.Lock()
	entry := cache.entries[key]
	var ttlLeft time.Duration
	if entry != nil {
		ttlLeft = time.Until(entry.Value.(*apiCacheEntry).expires)
	}
	cache.mu.Unlock()
	if entry == nil {
		// 也可以接受：干脆不入缓存。总之不能是 2 小时。
		return
	}
	if ttlLeft > time.Minute {
		t.Fatalf("空壳章节被缓存了 %v，应只做秒级负缓存", ttlLeft)
	}

	// 等负缓存过期后，上游恢复正常，应当立刻返回真实图片。
	time.Sleep(apiCacheNegTTL + 200*time.Millisecond)
	empty.Store(false)
	res, err := c.APIGet(ctx, "/chapter", q, nil)
	if err != nil {
		t.Fatalf("第二次调用失败: %v", err)
	}
	if string(res.Data) == `{"id":1,"name":"x","images":[]}` {
		t.Fatal("负缓存过期后仍返回空壳，说明污点没有被替换")
	}
	if hits.Load() < 2 {
		t.Fatalf("应从上游重新取值，实际只打了 %d 次上游", hits.Load())
	}
}

// TestNormalChapterStillCached 保证修复没有把正常章节的缓存也一起关掉。
func TestNormalChapterStillCached(t *testing.T) {
	var hits atomic.Int64
	ts := httptest.NewTLSServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		hits.Add(1)
		io.WriteString(w, jsonEnvelope(`{"id":1,"images":["a.webp","b.webp"]}`))
	}))
	defer ts.Close()
	c := newTestClient(t, ts)
	ctx := context.Background()
	q := url.Values{"id": {"1"}}

	for i := 0; i < 3; i++ {
		if _, err := c.APIGet(ctx, "/chapter", q, nil); err != nil {
			t.Fatalf("第 %d 次调用失败: %v", i, err)
		}
	}
	if got := hits.Load(); got != 1 {
		t.Fatalf("正常章节应命中缓存，实际打了 %d 次上游", got)
	}
}
