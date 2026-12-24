<div align="center">
  <img src="https://blog.2z2.org/upload/jm-aura5.png" alt="JM-Aura" width="220" height="220" />

  <h1><i>JM-Aura</i></h1>
  <p><i>高并发 JMComic / 哔咔漫画阅读、社区与下载 Web 应用 · Rust 全量重写版 · 单二进制部署</i></p>

  [![GitHub](https://img.shields.io/badge/-GitHub-181717?logo=github)](https://github.com/Tom6814/JM-Aura)
  [![License](https://img.shields.io/github/license/Tom6814/JM-Aura)](https://github.com/Tom6814/JM-Aura/blob/main/LICENSE)
  [![Rust](https://img.shields.io/badge/Rust-2024-DEA584?logo=rust&logoColor=white)](https://www.rust-lang.org/)
  [![React](https://img.shields.io/badge/React-19-61DAFB?logo=react&logoColor=white)](https://react.dev/)
</div>

---

## 这是什么？

**JM-Aura** 是一个可自建的漫画 Web 应用。启动一个后端进程后，浏览器访问 `<服务器IP>:8000` 即可使用：

- JMComic / 哔咔搜索、分类、排行、详情、章节阅读；
- 收藏、历史、继续阅读、评论、签到、多账号；
- 社区说说、作品推荐、点赞、评论、外链图片；
- 漫画 ZIP 下载、小说 TXT 导出、下载任务进度跟踪；
- 爱发电赞助绑定与无损 PNG 下载解锁；
- MCP / OAuth 接口，供支持的 AI 客户端搜索和读取内容。

本仓库当前后端已由 Go 全面重写为 **Rust + axum + Tokio**。前端仍是原来的 **React 19 + MUI 7** 单页应用，界面与交互保持一致；前端构建产物被嵌入 Rust 二进制，部署仍然只有一个可执行文件或一个 Docker 镜像。

---

## 核心架构

```text
┌────────────────────────────────────────────────────┐
│                  单二进制 jmaura-rs                 │
│                                                    │
│  React SPA (include_dir 嵌入，br/gzip 预压缩)       │
│  axum HTTP API (/api/*)                            │
│      │                                             │
│      ├─ 热响应缓存：最终 JSON + gzip Bytes 零拷贝    │
│      ├─ 上游缓存：JM/Bika API，single-flight 合并    │
│      ├─ 图片缓存：原图 + 反置乱/缩放后对象缓存        │
│      ├─ 下载器：有界并发流水线，ZIP Stored 打包       │
│      └─ 状态层：内存权威 + JSON 分片 + 原子批量落盘   │
│                                                    │
│  外部上游：JMComic API/图床、哔咔 API/图床、爱发电   │
└────────────────────────────────────────────────────┘
```

### 存储设计

当前版本**不使用 SQLite / MySQL / PostgreSQL**，也没有 GORM。业务状态大多是小型键值数据，因此采用更适合本项目的存储方式：

1. 进程内存是权威状态，热路径读取不碰磁盘；
2. 每类状态一个 JSON 分片，Cookie 按用户继续拆分到 `cookies/<user>.json`；
3. 写入先更新内存，再标记 dirty，后台每 2 秒批量落盘；
4. 落盘使用「临时文件 + atomic rename」，避免半截 JSON；
5. 下载任务单独持久化到 `download_tasks.json`，重启后可恢复状态。

这套设计避免旧版每次请求都全局加锁、读取磁盘并全量解析 JSON 的瓶颈。它不是通用关系数据库替代品，但对本项目的键值型状态更快、更轻。

---

## 性能目标与实测

生产目标是：**2 核、约 3GB 可用运行内存、200–300 人在线时，浏览和阅读仍然保持快**。

同一测试机、同一 mock 上游、300 并发压测下，最终 Rust 版与原 Go 版的方向性结果：

| 指标 | 原 Go 版 | Rust 版 |
|---|---:|---:|
| 总吞吐 | 5,793 RPS | 40,642 RPS，约 7x |
| 错误数 | 86 | 0 |
| 峰值 RSS | 约 120 MB | 约 39 MB |
| 压测 CPU 使用 | 约 4.95 核 | 约 1.83 核 |
| Bika 详情 p95 | 约 7.47 s | 约 15 ms |

真实上游预览中，JM 搜索首次请求约 189ms，缓存命中后约 0.7–1.5ms。以上数字受网络、上游状态、缓存命中率和机器影响，不是固定承诺；它们说明的是架构方向：**热内容一次计算，多次共享**。

主要优化点：

- 热接口缓存最终响应字节和 gzip 字节，命中后不再重复 JSON 序列化/压缩；
- 相同上游请求 single-flight 合并，避免几百人同时打开同一作品时打爆上游；
- JM API 域名按实测延迟/失败率排序，首选故障后并行抢跑备选，并可从 TOS 域名服务动态刷新线路；
- 静态资源嵌入二进制，使用预压缩 `.br` / `.gz` 和 immutable 缓存头；
- 图片原图、反置乱图、缩略图对象缓存；同一图片并发只计算一次；
- 浏览器优先本地还原分块乱序图，服务端只在失败或下载时承担解码；
- 图片抓取和转码分别设置并发上限，避免下载/转码挤占在线浏览；
- ZIP 使用 `Stored` 模式打包，不再对已经压缩过的 JPEG/PNG/WebP 做无效二次压缩；
- mimalloc + release LTO/fat + codegen-units=1，并立即归还突发内存峰值。

---

## 快速部署

### Docker（推荐）

```bash
docker build -t jm-aura .

docker run -d \
  --name jm-aura \
  -p 8000:8000 \
  -v jm-aura-data:/data \
  --restart unless-stopped \
  jm-aura
```

访问：`http://<服务器IP>:8000`

`docker-compose.yml` 示例：

```yaml
services:
  jm-aura:
    build: .
    ports:
      - "8000:8000"
    volumes:
      - jm-aura-data:/data
    restart: unless-stopped

volumes:
  jm-aura-data:
```

Docker 镜像流程：Node 22 构建前端 → Rust 构建 release 后端 → Debian slim 非 root 运行。数据固定写入 `/data`。

### 源码构建

要求：

- Rust stable（建议使用仓库 `Cargo.lock` 对应版本可编译的最新 stable）
- Node.js 22+
- npm

```bash
# 1. 构建前端，产物输出到 server/internal/app/webdist
cd frontend-react
npm ci
npm run build
cd ..

# 2. 构建 Rust 后端，前端产物会嵌入二进制
cd server-rs
cargo build --release

# 3. 运行
JM_AURA_HOST=0.0.0.0 JM_AURA_PORT=8000 ./target/release/jmaura-rs
```

### 本地开发

```bash
# 终端 1：后端
cd server-rs
cargo run

# 终端 2：前端热更新，Vite 代理 /api 到 8000
cd frontend-react
npm run dev
```

访问 `http://localhost:5173`。

---

## 从旧 Go 版迁移

### 会自动兼容的数据

把旧版数据目录继续挂载/复制到新版本的数据目录即可，通常就是 Docker volume `/data` 或旧部署的 `config/`：

- `site_users.json`：影子账号与 PBKDF2 密码；
- `site_sessions.json`：站点会话；
- `credentials.json`：JM 多账号凭据；
- `bika_credentials.json`：哔咔账号凭据；
- `cookies/<user>.json`：JM 登录 Cookie；
- `aura_library.json`：历史、备注、阅读器设置；
- `recommendations.json`：社区帖子、点赞、评论、外链图片；
- `filters.json`：屏蔽规则；
- `afdian_bindings.json`：爱发电订单绑定；
- `jm.json`：昵称、收藏等状态缓存。

无需手工迁移这些文件；Rust 会直接读取。首次成功登录时还会尝试兼容更早 Python 时代的 `op.yml` 用户名/密码和扁平 `cookies.json`：可用数据会导入新分片，`op.yml` 中的明文账号密码行会被移除。

### 不迁移的数据

旧 Go 版的 `jmaura.db` 只保存下载任务快照，不包含恢复任务所需的完整章节明细，因此新版本不会读取它。升级后下载任务列表会从空开始；已经生成在 `downloads/` 里的 ZIP 文件不会被删除。账号、历史、设置、社区、赞助绑定等核心用户数据不受影响。

### 建议升级步骤

```bash
# 1. 备份数据目录
cp -a /path/to/data /path/to/data.backup

# 2. 构建或拉取新镜像
# 3. 用同一个数据 volume 启动新版本
# 4. 先登录一个账号，检查历史/社区/赞助绑定/下载 ZIP 文件
```

---

## 环境变量

| 变量 | 说明 | 默认值 |
|---|---|---|
| `JM_AURA_HOST` | 监听地址 | `0.0.0.0` |
| `JM_AURA_PORT` / `PORT` | 监听端口 | `8000` |
| `JM_AURA_WORKERS` | Tokio worker 线程数；默认跟随可用 CPU，范围 1–32 | 自动 |
| `JM_AURA_DATA_DIR` | 运行态数据目录 | 自动兼容 `backend/config`，否则 `config`（Docker 中为 `/data`） |
| `JM_AURA_PUBLIC_BASE` | 外网公开基础 URL，用于 OAuth/MCP 元数据，例如 `https://example.com` | 按请求 Host/proto 推断 |
| `JM_AURA_CONFIG_PATH` | 旧版 `op.yml` 路径（仅用于首次兼容导入） | 自动探测 |
| `JM_AURA_ANNOUNCEMENT` | 首次启动时的公告种子；之后以 `/sliverwhale` 内容板块为准，`\n` 会转换为换行 | 空 |
| `JM_AURA_ABOUT` | 首次启动时的关于页正文种子；之后以内容板块为准 | 空 |
| `JM_AURA_OFFICIAL_COPY` | 旧部署兼容种子；没有 `JM_AURA_ABOUT` 时只作为关于页正文来源，不再有独立“官语”板块 | 空 |
| `JM_AURA_CHANGELOG` | 首次启动时的更新日志种子；之后以后台内容板块为准 | 内置简版 |
| `JM_AURA_ADMIN_TOKEN` | 内容运营后台高强度令牌；默认至少 24 字符，留空则关闭后台 | 空 |
| `JM_AURA_ADMIN_TOKEN_FILE` | 从文件读取管理令牌，优先避免 Docker env 泄露；文件建议 `chmod 600` | 空 |
| `JM_AURA_ADMIN_TOKEN_MIN_LEN` | 管理令牌最低长度；仅在明确接受较低强度时调整，范围 12–128 | `24` |
| `JM_AURA_DASHBOARD` | 设为 `1/true/on` 才开放 `/sliverwhale` 低开销仪表盘统计接口 | 关闭 |
| `JM_AURA_RECOMMEND_ADMIN` | 社区兜底管理员用户名 | `Tom6814` |
| `JM_AURA_AFDIAN_USER_ID` | 爱发电开放接口 user_id | 空，赞助功能降级 |
| `JM_AURA_AFDIAN_TOKEN` | 爱发电开放接口 token | 空，赞助功能降级 |
| `BIKA_ACCOUNT` | 哔咔公共只读账号 | 空 |
| `BIKA_PASSWORD` | 哔咔公共只读账号密码 | 空 |
| `BIKA_API_BASES` | 哔咔 API 域名覆盖，逗号分隔 | 内置域名 |
| `JM_AURA_DL_CONCURRENCY` | 同时执行的下载/导出任务数，1–4 | `1` |
| `JM_AURA_DL_MAX_QUEUED` | 单账号排队任务上限，1–100 | `10` |
| `JM_AURA_DL_DIR` | 下载产物目录覆盖 | `DATA_DIR/downloads` |
| `JM_AURA_DL_MAX_BYTES` | 下载目录磁盘占用硬上限（字节） | 自动按磁盘比例计算 |
| `JM_AURA_DL_MAX_PERCENT` | 未设字节上限时使用磁盘百分比，1–90 | `30` |
| `JM_IMAGE_CACHE_MB` | 图片原图缓存上限（MB）；处理后缓存约为其 1/3 | `256` |
| `JM_IMAGE_FETCH_CONCURRENCY` | 图片网络抓取并发上限 | `16` |
| `JM_IMAGE_TRANSFORM_CONCURRENCY` | 图片解码/缩放/反置乱并发上限 | `2` |
| `JM_AURA_MCP_ENABLE` | 设为 `0/false/off/no` 可关闭 MCP | 开启 |
| `JM_AURA_MCP_WRITE` | 开启 MCP 写操作工具 | 关闭 |
| `JM_AURA_MCP_REQUIRE_AUTH` | MCP 必须登录本站账号 | 关闭 |
| `JM_AURA_MCP_SPONSOR_ONLY` | MCP 仅允许已绑定爱发电订单的账号 | 关闭 |
| `JM_AURA_MCP_OAUTH_REDIRECT_HOSTS` | 额外 OAuth redirect host 白名单，逗号分隔 | 空 |
| `JM_AURA_LIST_RAW` | 调试用：列表接口尽量透传上游原始结构 | 关闭 |
| `MIMALLOC_PURGE_DELAY` | mimalloc 延迟归还内存毫秒数；`0` 表示突发内存立即归还 | `0` |

> 旧 README 中的 `DATABASE_URL`、逐文件 `JM_AURA_*_PATH` 不再适用：当前版本不使用 SQL 数据库，运行态文件统一由 `JM_AURA_DATA_DIR` 管理。

---

## 数据目录

以下文件可能包含敏感信息，不要公开分享：

| 文件/目录 | 内容 |
|---|---|
| `site_users.json` | 影子账号、PBKDF2 哈希、管理员标记 |
| `site_sessions.json` | 站点会话 |
| `credentials.json` | JM 多账号凭据 |
| `bika_credentials.json` | 哔咔账号凭据 |
| `bika_public_token.json` | 哔咔公共只读账号当前 token，避免重启后重新触发上游登录限速 |
| `cookies/` | 按用户隔离的上游 Cookie |
| `aura_library.json` | 阅读历史、备注、阅读器设置 |
| `recommendations.json` | 社区帖子、点赞、评论 |
| `filters.json` | 用户屏蔽规则 |
| `afdian_bindings.json` | 爱发电订单号绑定 |
| `jm.json` | 用户资料、收藏状态等缓存 |
| `content_blocks.json` | 公告、关于页与更新日志三个固定内容板块 |
| `stats_counters.json` | 低开销聚合统计：作品热度、搜索词、请求计数、MCP 工具计数，不包含 IP |
| `admin_audit.log` | 内容后台成功登录和变更审计，不记录正文 |
| `download_tasks.json` | 当前下载/导出任务快照 |
| `downloads/` | ZIP/TXT 产物与任务临时文件 |

生产环境请定期备份数据目录，尤其要备份账号、社区、历史和赞助绑定文件。

---

## 功能说明

### 阅读与图片

- 分块乱序图默认由浏览器本地还原，服务端不重复消耗 CPU；
- 本地还原失败时回退服务端反置乱；
- 图片代理支持宽度缩放，缩放结果缓存；新封面代理路径以 `.jpg` 结尾并返回 CDN 专用缓存头，便于 Cloudflare 边缘缓存，降低源站带宽和 CPU；
- iOS 阅读器限制同时持有的画布数量，避免 WebKit 位图上限导致黑页；
- 登录用户的阅读器设置保存在服务端，换设备可恢复。

### 下载与导出

- 漫画按章节选择下载，默认 JPEG q75 打包；
- 赞助用户可选择无损 PNG，体积通常数倍于默认模式；
- 单章内图片使用有界流水线并发；
- 下载任务串行/低并发执行，避免挤占在线浏览；
- ZIP 使用 Stored 模式，减少无效压缩 CPU；
- 下载目录会自动清理最旧文件，避免打满磁盘。

### 爱发电赞助

设置页 → 爱发电赞助 → 输入订单号并绑定：

- 订单号必须纯数字，8–64 位；
- 服务端调用爱发电开放接口验证支付成功订单；
- 一个订单只能绑定一个账号；一个账号只保留一条有效绑定；
- 绑定成功后解锁无损 PNG 下载；
- 同一账号绑定请求有 20 秒冷却，赞助名单缓存 10 分钟；
- 未配置 `JM_AURA_AFDIAN_USER_ID` / `JM_AURA_AFDIAN_TOKEN` 时，页面会显示功能未配置，不影响其他功能。

### 内容运营后台

真实后台入口是 `/sliverwhale`，复用主站 React + Material UI 主题和导航，但它是独立懒加载 chunk，普通浏览页面不会下载后台代码。`/admin` 是刻意保留的静态蜜罐登录页，任何登录请求都会失败，不查数据库、不写日志、不访问上游，几乎不消耗资源。

后台固定内置 `announcement`（公告）、`about`（关于页正文）与 `changelog`（更新日志）三个板块；为了收敛攻击面和运营路径，不支持新增自定义板块，内置板块也只能启停/编辑、不能删除。公开读取接口为 `GET /api/content` 与 `GET /api/content/{key}`；这些响应会在内存中预序列化/预压缩，保存后即时失效。`/api/config` 继续返回 `announcement` 并附带 `about`，公告弹窗、关于页和 `/updates` 更新日志页都会使用动态内容。更新日志在后台按条目编辑，公开页逐条渲染成独立卡片；底层内容使用 `## 标题` 与单独一行 `---` 分隔，兼容手工 API 更新。更新日志页和共享解析器都是独立懒加载 chunk，不进入首屏主包。

后台顶部还有低开销仪表盘：复用现有在线会话统计，展示 2/5/30 分钟活跃会话、登录/游客构成、最近 60 秒请求图、RPS、平均/p95 延迟、5xx、进程 RSS/CPU、当前进行/排队的漫画和小说下载任务、上游与图片缓存命中率、MCP 调用/错误/热门工具、24 小时热门漫画（含哔咔）与小说、热门搜索、注册用户/在线用户和爱发电激活状态。用户行可展开查看账号注册时间、管理员标记、脱敏订单、绑定时间和金额。后端会截断超长明细（最多 240 个在线会话、80 个活动下载任务），前端长列表使用固定高度内部滚动，避免后台页面无限变长。统计只在请求路径里做内存原子计数，不记录 IP 或完整访问日志；聚合数据每分钟原子写入 `stats_counters.json`，只有管理员打开后台时才排序 Top 和组装明细，普通用户不需要额外心跳请求。

安全设计按“路径一定会被扫到”处理，而不是依赖路径保密：

- 默认必须配置至少 24 字符的 `JM_AURA_ADMIN_TOKEN`，或使用 `JM_AURA_ADMIN_TOKEN_FILE`；确有自定义需要可用 `JM_AURA_ADMIN_TOKEN_MIN_LEN` 调整，但不建议降低；
- 未授权的管理 API 一律返回 404，不区分“不存在”和“无权限”；
- 登录失败按 IP 限速，成功登录使用 HttpOnly + SameSite=Strict 会话 Cookie；
- HTTPS 反代正确传递 `X-Forwarded-Proto` 时 Cookie 自动带 `Secure`；
- 写操作要求服务端下发的 CSRF token；自动化也可以用 `Authorization: Bearer <token>` 直接调用；
- 会话只保存在内存中，12 小时过期，重启自动失效；
- 审计日志只记录操作、key、长度、哈希和 IP 哈希，不记录公告正文；
- 内容有 key/标题/长度/格式白名单校验；前端公告渲染已有白名单 HTML/Markdown 防护，不把内容塞进 `dangerouslySetInnerHTML`；
- 静态入口启用同源 CSP：脚本只允许本站构建产物，禁止 object/ framing/跨站表单，并附带 `nosniff` 与 `X-Frame-Options`。

生成令牌示例：`openssl rand -base64 32`。不要把该令牌提交进仓库或放在公开镜像层中。

### 社区

- 说说式帖子，正文可换行，作品 ID 选填；
- 支持外链图片，最多 9 张，不上传、不落盘、不代理图片字节；
- 登录用户可发帖、点赞、评论；
- 作者或管理员可删除帖子/评论；
- 管理员来源：`site_users.json` 中的 `is_admin`，或兜底 `JM_AURA_RECOMMEND_ADMIN`；
- JM 作品 ID 必须为不超过 12 位数字；哔咔作品 ID 必须为 6–32 位十六进制。

### 哔咔（Bika）

- 支持搜索、分类、排行、详情、章节、评论、收藏、点赞、签到、注册和下载；
- 可配置公共只读账号，游客也能读取公开内容；
- 登录用户自己的收藏、评论、签到等私有操作始终使用用户自己的哔咔凭据；
- 公共详情缓存会剥离私有收藏状态，避免把公共账号状态泄漏给用户；
- 章节列表和章节图片页有共享缓存与 single-flight 合并。

### MCP / OAuth

MCP 端点：`POST /api/mcp`

- 元信息：`GET /api/mcp/info`
- OAuth 元数据：`GET /.well-known/oauth-authorization-server`
- Protected resource 元数据：`GET /.well-known/oauth-protected-resource/api/mcp`
- 支持授权码 + PKCE，也支持特殊 `client_credentials` 模式：Client ID 填本站账号，Client Secret 填本站密码；
- 默认只读；`JM_AURA_MCP_WRITE=1` 后才暴露写操作；
- 可用 `JM_AURA_MCP_REQUIRE_AUTH=1` 强制登录；
- 可用 `JM_AURA_MCP_SPONSOR_ONLY=1` 将 MCP 限定给爱发电赞助绑定用户；
- MCP 全局限流 120 次/分钟/IP，取图 30 次/分钟/IP，评论 3 条/10 分钟/账号。

---

## 项目结构

```text
JM-Aura/
├── server-rs/                  # Rust 后端
│   ├── Cargo.toml / Cargo.lock
│   └── src/
│       ├── main.rs             # axum 路由与启动
│       ├── api.rs              # API、账号、社区、MCP/OAuth、爱发电
│       ├── admin.rs            # 内容板块、运营后台、蜜罐与管理安全
│       ├── jm.rs               # JM 上游客户端与缓存
│       ├── bika.rs             # 哔咔上游客户端与签名
│       ├── img.rs              # 图片抓取、反置乱、缩放与对象缓存
│       ├── download.rs         # 下载/导出任务、ZIP/TXT、磁盘清理
│       ├── state.rs            # 内存状态 + JSON 分片原子持久化
│       ├── s2t.rs              # 简繁转换表，用于屏蔽规则匹配
│       └── util.rs
├── frontend-react/             # React 19 + MUI 7 前端
│   └── src/
├── server/internal/app/webdist # 前端构建输出，被 Rust 嵌入
├── Dockerfile                  # 三阶段构建
└── README.md
```

---

## 反向代理与 HTTPS

单二进制默认提供明文 HTTP。生产环境建议用 Caddy / Nginx / Cloudflare 终止 TLS：

- HTTPS；
- HTTP/2 或 HTTP/3；
- 外层压缩与缓存；
- 正确透传 `X-Forwarded-For` / `X-Forwarded-Proto`；后者也用于判断管理后台 Cookie 是否可标记 `Secure`。

漫画阅读会并发加载大量图片，外层 HTTP/2/3 对真实用户体验很重要。

---

## 运维检查

常用检查：

```bash
# 进程是否存活
curl -I http://127.0.0.1:8000/

# 缓存统计
curl -s http://127.0.0.1:8000/api/v2/cache/stats | jq

# 在线人数
curl -s http://127.0.0.1:8000/api/site/online | jq
```

内存占用可通过环境变量进一步收紧：

```bash
JM_IMAGE_CACHE_MB=128
JM_IMAGE_FETCH_CONCURRENCY=8
JM_IMAGE_TRANSFORM_CONCURRENCY=1
JM_AURA_DL_CONCURRENCY=1
```

更低的图片缓存会降低重复命中率；2 核/3GB 机器通常可以使用默认值。

---

## 常见问题

**Q: 首次打开某个作品仍然慢？**
首次请求必须等待真实上游网络响应，Rust 不能消除物理网络延迟。后续用户命中共享缓存后才显著变快。

**Q: 为什么下载仍然需要时间？**
下载必须逐张抓取并还原图片，再写入 ZIP。服务端已经做有界流水线、对象缓存和低 CPU 打包，但上游速度和图片数量仍是主要因素。为了不影响在线用户，不建议把下载并发调得太高。

**Q: 不配数据库可以吗？**
可以。当前版本本来就不需要 SQL 数据库。

**Q: 旧版下载任务怎么没了？**
旧 Go 版数据库中的任务快照缺少完整章节明细，无法安全恢复为新任务；新版本不迁移这些记录，但不会删除已有 ZIP 文件。

**Q: 无损下载按钮不可用？**
需要管理员配置爱发电凭证，并由用户在设置页绑定支付成功的爱发电订单号。

**Q: 图片裂图或慢？**
先确认服务器能访问上游图床。内置多域名容错和缓存会自动重试；若处于反向代理后，也请检查代理超时时间。

**Q: 如何更新？**
重新构建镜像或二进制，用同一个数据目录启动即可。升级前建议备份数据目录。

---

## 免责声明

本项目仅供学习交流使用。使用者应遵守当地法律法规及目标网站使用条款；开发者不对使用本项目产生的任何后果负责。
