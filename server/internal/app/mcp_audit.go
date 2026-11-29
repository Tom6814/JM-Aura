package app

// MCP 写操作审计。
//
// 发评论是不可撤销的公开动作：一旦以某个账号发出，就会永久留在站点评论区。
// 所以每一次写操作都要留下「谁、什么时候、在哪个作品、结果如何」，
// 出事时能回溯，也便于日后判断某个账号是否被滥用。

import (
	"fmt"
	"log"
	"os"
	"path/filepath"
	"strconv"
	"sync"
	"time"

	"jmaura/internal/store"
)

const (
	mcpAuditFile      = "mcp_audit.log"
	mcpAuditMaxBytes  = 4 << 20 // 4MB 后轮转，避免审计日志自己把磁盘吃满
	mcpAuditKeepFiles = 2
)

var mcpAuditMu sync.Mutex

// mcpAudit 追加一条审计记录。
//
// 时间戳用 RFC3339 本地时间，便于直接和容器日志对齐；
// 内容只记摘要性信息（字数、id），**绝不记评论正文**——
// 审计日志会长期留在磁盘上，正文属于用户内容，不该被二次留存。
func mcpAudit(format string, args ...any) {
	line := time.Now().Format(time.RFC3339) + " " + fmt.Sprintf(format, args...) + "\n"

	mcpAuditMu.Lock()
	defer mcpAuditMu.Unlock()

	path := filepath.Join(store.DataDir(), mcpAuditFile)
	if st, err := os.Stat(path); err == nil && st.Size() > mcpAuditMaxBytes {
		mcpAuditRotateLocked(path)
	}
	f, err := os.OpenFile(path, os.O_APPEND|os.O_CREATE|os.O_WRONLY, 0o600)
	if err != nil {
		log.Printf("[mcp] 审计日志写入失败: %v", err)
		return
	}
	defer f.Close()
	if _, err := f.WriteString(line); err != nil {
		log.Printf("[mcp] 审计日志写入失败: %v", err)
	}
}

// mcpAuditRotateLocked 轮转审计日志：保留最近 N 份，最老的直接丢弃。
// 调用方必须持有锁。
func mcpAuditRotateLocked(path string) {
	for i := mcpAuditKeepFiles - 1; i >= 1; i-- {
		old := path + "." + strconv.Itoa(i)
		next := path + "." + strconv.Itoa(i+1)
		if _, err := os.Stat(old); err == nil {
			_ = os.Rename(old, next)
		}
	}
	_ = os.Rename(path, path+".1")
}
