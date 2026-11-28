package app

import (
	"os"
	"testing"
	"time"
)

// TestDlLimitPercentClamp 阈值百分比必须被钳制在 [5, 90]，且非法值退回默认 30。
func TestDlLimitPercentClamp(t *testing.T) {
	cases := []struct {
		env  string
		want int
	}{
		{"", 30},     // 未设置 → 默认
		{"20", 20},   // 正常值
		{"1", 5},     // 过小 → 抬到下限
		{"99", 90},   // 过大 → 压到上限
		{"abc", 30},  // 非法 → 默认
		{"-5", 30},   // 负数 → 默认（Atoi 成功但 <=0 被忽略）
		{" 40 ", 40}, // 前后空白容错
	}
	for _, c := range cases {
		t.Setenv("JM_AURA_DL_MAX_PERCENT", c.env)
		if got := dlLimitPercent(); got != c.want {
			t.Errorf("JM_AURA_DL_MAX_PERCENT=%q → %d，期望 %d", c.env, got, c.want)
		}
	}
}

// TestDlLimitBytesOverride 显式字节数优先于百分比。
func TestDlLimitBytesOverride(t *testing.T) {
	dir := t.TempDir()
	t.Setenv("JM_AURA_DL_MAX_BYTES", "1234567")
	limit, _, failed := dlCleanupLimit(dir, 0)
	if failed {
		t.Fatal("显式字节数不应触发 stat 失败")
	}
	if limit != 1234567 {
		t.Errorf("limit = %d，期望 1234567", limit)
	}

	// 非法值应当被忽略，回落到百分比路径
	t.Setenv("JM_AURA_DL_MAX_BYTES", "notanumber")
	limit2, sp, failed2 := dlCleanupLimit(dir, 0)
	if failed2 {
		t.Fatal("非法字节数应回落到百分比路径")
	}
	want := sp.Total * int64(dlLimitPercent()) / 100
	if limit2 > want || limit2 <= 0 {
		t.Errorf("回落后的 limit = %d，应不超过百分比上限 %d", limit2, want)
	}
}

// TestDlCleanupLimitPercentOfDisk 上限应随磁盘总容量按比例变化。
func TestDlCleanupLimitPercentOfDisk(t *testing.T) {
	dir := t.TempDir()
	t.Setenv("JM_AURA_DL_MAX_BYTES", "")
	t.Setenv("JM_AURA_DL_MAX_PERCENT", "20")

	limit, sp, failed := dlCleanupLimit(dir, 0)
	if failed {
		t.Skip("该环境下拿不到文件系统容量，跳过")
	}
	pct := sp.Total * 20 / 100
	// 实际值可能因为「可用空间 + 当前占用 − 保留余量」被进一步压低，
	// 但绝不应该超过百分比的算法结果。
	if limit > pct {
		t.Errorf("limit = %d 超过了 20%% 的上限 %d（总量 %d）", limit, pct, sp.Total)
	}
	if limit <= 0 {
		t.Errorf("limit = %d，应当为正数", limit)
	}
}

// TestDlCleanupLimitReservation 当盘是被别的程序占满时，上限必须收紧到
// 「还能腾出来的空间」以内，而不是硬按百分比算出一个根本达不到的目标。
func TestDlCleanupLimitReservation(t *testing.T) {
	dir := t.TempDir()
	t.Setenv("JM_AURA_DL_MAX_BYTES", "")
	t.Setenv("JM_AURA_DL_MAX_PERCENT", "90") // 故意设很大

	limit, sp, failed := dlCleanupLimit(dir, 0)
	if failed {
		t.Skip("该环境下拿不到文件系统容量，跳过")
	}
	reserve := sp.Total / 50
	if reserve < dlReserveMin {
		reserve = dlReserveMin
	}
	if reserve > dlReserveMax {
		reserve = dlReserveMax
	}
	// 当前下载占用为 0 时，上限不应超过「可用空间 − 保留余量」，
	// 否则清理会把下载目录删空也达不到目标。
	if bound := sp.Free - reserve; bound > 0 && limit > bound {
		t.Errorf("limit = %d 超过可用空间能支撑的 %d（可用 %d，保留 %d）", limit, bound, sp.Free, reserve)
	}
}

// TestDlCleanupLimitStatFailure 拿不到容量时必须报 statFailed，
// 让调用方放弃清理而不是按 0 上限把目录清空。
func TestDlCleanupLimitStatFailure(t *testing.T) {
	t.Setenv("JM_AURA_DL_MAX_BYTES", "")
	limit, _, failed := dlCleanupLimit("/nonexistent-dir-for-test-xyz", 4242)
	if !failed {
		t.Skip("该环境下 stat 不存在的路径竟然成功了")
	}
	if limit != 4242 {
		t.Errorf("stat 失败时应返回当前用量 %d，实际 %d", 4242, limit)
	}
}

// TestDlAutoCleanupRespectsLimit 真正跑一次清理：造一个超过上限的假下载目录，
// 确认超出部分被删、且保留窗口内的新产物不动。
func TestDlAutoCleanupRespectsLimit(t *testing.T) {
	root := t.TempDir()
	t.Setenv("JM_AURA_DL_MAX_BYTES", "1024") // 上限 1KiB，方便制造超限

	oldAlbums := dlAlbumsDir
	dlAlbumsDir = root
	t.Cleanup(func() { dlAlbumsDir = oldAlbums })

	tasks := root + "/tasks"
	if err := os.MkdirAll(tasks, 0o755); err != nil {
		t.Fatal(err)
	}
	// 一个旧目录（超限后应被删）和一个刚建的目录（保留窗口内，不应被删）
	oldDir := tasks + "/old-task"
	youngDir := tasks + "/young-task"
	for _, d := range []string{oldDir, youngDir} {
		if err := os.MkdirAll(d+"/zips", 0o755); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(d+"/zips/a.zip", make([]byte, 4096), 0o644); err != nil {
			t.Fatal(err)
		}
	}
	// 把 old-task 的修改时间推到 2 小时前（超过 3 分钟保留窗口）
	oldTime := time.Now().Add(-2 * time.Hour)
	if err := os.Chtimes(oldDir, oldTime, oldTime); err != nil {
		t.Fatal(err)
	}

	removed, freed := dlAutoCleanupOnce()
	if removed == 0 {
		t.Fatalf("超限时应删除旧产物，实际 removed=0（freed=%d）", freed)
	}
	if _, err := os.Stat(oldDir); !os.IsNotExist(err) {
		t.Error("旧任务目录应已删除")
	}
	if _, err := os.Stat(youngDir); err != nil {
		t.Error("保留窗口内的新任务目录不应被删除")
	}
}
