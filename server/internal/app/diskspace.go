package app

import (
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"syscall"
)

// 下载目录容量上限的默认取值与边界。
//
// 为什么按「磁盘容量百分比」而不是写死字节数：这台机器的盘只有 39G，
// 写死 15GiB 在上线时正好卡在触发线下方（实测 downloads 涨到 14.88GiB），
// 换台机器又要改代码。按比例算，扩容或换机器都不用动代码。
const (
	dlLimitDefaultPercent = 30 // 默认占用所在文件系统容量的 30%
	dlLimitMinPercent     = 5  // 再小会把下载目录压得没法用
	dlLimitMaxPercent     = 90 // 再大会把盘留给别人的部分也吃穿
)

// 保留余量：清理不能把盘清到刚好卡在上限，要留一点给数据文件写入、备份、日志。
const (
	dlReserveMin = int64(256) << 20 // 至少留 256MiB
	dlReserveMax = int64(2) << 30   // 最多留 2GiB
)

// diskSpace 描述 dir 所在文件系统的容量情况（字节）。
type diskSpace struct {
	Total int64 // 文件系统总容量
	Free  int64 // 非特权用户可用空间
	Used  int64 // Total - Free（含被其他程序占用的部分）
}

// statDiskSpace 查询目录所在文件系统的容量。
// 用 syscall.Statfs（纯 Go，不需要 cgo）；失败时返回 ok=false，
// 调用方必须能接受「拿不到容量」这种情况，不能因此崩掉清理逻辑。
func statDiskSpace(dir string) (diskSpace, bool) {
	var st syscall.Statfs_t
	if err := syscall.Statfs(dir, &st); err != nil {
		return diskSpace{}, false
	}
	// Bsize 在部分文件系统上是 int32，统一转 int64 避免溢出。
	bsize := int64(st.Bsize)
	if bsize <= 0 {
		return diskSpace{}, false
	}
	total := int64(st.Blocks) * bsize
	free := int64(st.Bavail) * bsize
	if total <= 0 {
		return diskSpace{}, false
	}
	if free < 0 {
		free = 0
	}
	if free > total {
		free = total
	}
	return diskSpace{Total: total, Free: free, Used: total - free}, true
}

// dlLimitPercent 读 JM_AURA_DL_MAX_PERCENT，默认 30，并钳制到 [5, 90]。
func dlLimitPercent() int {
	p := dlLimitDefaultPercent
	if v := strings.TrimSpace(os.Getenv("JM_AURA_DL_MAX_PERCENT")); v != "" {
		if parsed, err := strconv.Atoi(v); err == nil && parsed > 0 {
			p = parsed
		}
	}
	if p < dlLimitMinPercent {
		p = dlLimitMinPercent
	}
	if p > dlLimitMaxPercent {
		p = dlLimitMaxPercent
	}
	return p
}

// dlLimitBytesOverride 读 JM_AURA_DL_MAX_BYTES（显式字节数）。
// 保留这个开关是为了在特殊场合直接钉死绝对值，默认不设置。
func dlLimitBytesOverride() int64 {
	v := strings.TrimSpace(os.Getenv("JM_AURA_DL_MAX_BYTES"))
	if v == "" {
		return 0
	}
	n, err := strconv.ParseInt(v, 10, 64)
	if err != nil || n <= 0 {
		return 0
	}
	return n
}

// dlCleanupLimit 计算下载目录当前允许占用的上限（字节）。
//
// 规则，按优先级：
//  1. 设了 JM_AURA_DL_MAX_BYTES → 直接用它（运维要钉死绝对值时用）；
//  2. 否则取 文件系统总容量 × JM_AURA_DL_MAX_PERCENT%（默认 30%）；
//  3. 再与「可用空间 + 当前占用 − 保留余量」取小。
//
// 第 3 条是关键的兜底：如果盘是被**别的程序**占满的（例如同机上的其他容器），
// 那么 avail+curSize 会很小，上限随之收紧；这样既保证清理总能真正腾出空间，
// 又不会因为别人的问题把本站的下载目录整个清空——清理只会删到「刚好留下余量」为止。
//
// statFailed 为 true 表示拿不到文件系统容量（此时退回 curSize 不做限制，
// 宁可不清也不要误删）。
func dlCleanupLimit(dir string, curSize int64) (limit int64, stat diskSpace, statFailed bool) {
	if v := dlLimitBytesOverride(); v > 0 {
		return v, diskSpace{}, false
	}

	sp, ok := statDiskSpace(dir)
	if !ok {
		return curSize, diskSpace{}, true
	}

	limit = sp.Total * int64(dlLimitPercent()) / 100

	reserve := sp.Total / 50 // 2%
	if reserve < dlReserveMin {
		reserve = dlReserveMin
	}
	if reserve > dlReserveMax {
		reserve = dlReserveMax
	}
	// 清理能达到的最高上限：留下 reserve 之后还剩多少可用
	if bound := sp.Free + curSize - reserve; bound < limit {
		limit = bound
	}
	if limit < 0 {
		limit = 0
	}
	return limit, sp, false
}

// dlCleanupTargetDir 是自动清理统计/裁剪的根目录（下载根）。
// 抽成函数是为了让测试可以指向临时目录。
func dlCleanupTargetDir() string { return dlAlbumsDir }

// humanGiB 把字节数转成便于日志阅读的 GiB 字符串。
func humanGiB(n int64) string {
	if n <= 0 {
		return "0"
	}
	whole := n / (1 << 30)
	frac := (n % (1 << 30)) * 10 / (1 << 30)
	return strconv.FormatInt(whole, 10) + "." + strconv.FormatInt(frac, 10) + "GiB"
}

// ensureDirExists 在统计前确保目录存在（首次启动时 downloads 可能还没建）。
func ensureDirExists(dir string) {
	if dir == "" {
		return
	}
	_ = os.MkdirAll(filepath.Clean(dir), 0o755)
}
