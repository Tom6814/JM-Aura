# MCP 接口

JM-Aura 暴露一个 [Model Context Protocol](https://modelcontextprotocol.io/) 端点，
让 AI 客户端（Claude、Codex、Cursor 等）能搜索作品、读简介与评论、逐页查看漫画图片。

| 项 | 值 |
|---|---|
| 端点 | `https://<站点域名>/api/mcp` |
| 传输 | Streamable HTTP，**只接受 POST**，响应固定 `application/json` |
| 协议版本 | `2025-06-18`（兼容 `2025-03-26`、`2024-11-05`） |
| 会话 | 无。不分配 `Mcp-Session-Id`，服务端完全无状态，重启不掉线 |
| 依赖 | 无第三方 SDK，只用标准库实现四个方法 |

## 接入

站点内有一个「MCP 接口」页（侧栏「我的」分组，路径 `/mcp`）：上面有可复制的端点地址，
填账号密码就会就地生成 `Authorization` 头与客户端 JSON 配置（全部在浏览器本地计算，
密码不上传、不保存）。不想手算 base64 的话，用那个页面最快。

该页读取的是 `GET /api/mcp/info`（只读元信息：端点、开关状态、工具清单、限额），
工具清单由后端下发，页面不硬编码 —— 后端增删工具时页面自动跟着变。

客户端配置里填端点 URL 即可。需要账号能力（收藏、历史、发评论）时，加一个请求头：

```
Authorization: Basic base64(你的Aura账号:密码)
```

也可以直接带站点的 `jm_aura_sid` cookie（浏览器登录后从开发者工具里复制）。
两者都没有时按匿名处理，只能读公开内容。

> Basic 认证的密码会随请求发送，所以务必走 HTTPS。
> 认证结果在服务端缓存 10 分钟，同一账号的连续调用不会反复跑密码哈希。

## 权限：可选的「爱发电赞助者专享」

MCP **默认对所有人开放**（匿名可读公开内容，与站点一贯口径一致）。
设 `JM_AURA_MCP_SPONSOR_ONLY=1` 可把整个端点收进付费墙：

- 复用站点既有绑定模块 `store.HasAfdianBinding`，与「无损 PNG 下载」同一条规则
  （一单一账号、绑定一次永久有效、换绑覆盖旧的），不引入第二套会员体系；
- **这是运营决定，不由代码替部署者拍板** —— 一旦开启，匿名调用必然被拒，
  与默认口径相反，所以做成显式开关而不是默认行为。

三种拒绝形态，客户端动作各不相同：

| 情况 | 响应 | 客户端该做什么 |
|---|---|---|
| 没带凭据 | `401` + `WWW-Authenticate: Bearer resource_metadata=…` | 去走授权流程 |
| 已登录但不是赞助者 | `403` + `insufficient_scope` | 别刷令牌，去站点「设置」绑订单号 |
| 捐赠过但没绑订单号 | 同 403 | 同上 |

授权环节也拦：非赞助者在授权页/令牌端点就会看到「需要爱发电赞助」，
拿不到一个「能拿到但每次调用都被拒」的令牌——那种失败用户几乎无法自查。

> 注意：赞助状态挂在**账号**上，所以开启后匿名必然被拒。若想保留「匿名能查、
> 赞助者才能看收藏/发评论」这种分层，就不要开这个开关（需要登录的工具本来就会挡）。

## 只给三格输入的客户端（Gemini 等）

Gemini 的「Connect to an MCP server」只给 **MCP Server URL + Client ID + Client secret**，
没有填自定义请求头的地方。本站为此内置了一个最小 OAuth 2.1 授权服务器，
并约定 **Client ID 就是你的 Aura 账号、Client secret 就是你的 Aura 密码** ——
不需要去任何第三方注册 OAuth 应用，账号体系始终只有站点这一套。

客户端会走标准流程（探测元数据 → 动态注册 → 授权码 + PKCE）。若它弹本站的登录页，
就在那一页填同一套账号密码。

| 端点 | 用途 |
|---|---|
| `/.well-known/oauth-protected-resource` | RFC 9728 受保护资源元数据 |
| `/.well-known/oauth-authorization-server` | RFC 8414 授权服务器元数据 |
| `/api/mcp/oauth/register` | 动态客户端注册（RFC 7591，不存表） |
| `/api/mcp/oauth/authorize` | 授权入口：**只做跳转**，不渲染任何 HTML |
| `/api/mcp/oauth/confirm` | 站内授权页调用的 JSON 接口：校验参数、发授权码 |
| `/api/mcp/oauth/token` | 换令牌；`authorization_code` 与 `client_credentials` 两种 |

授权界面**不是**服务端渲染的页面，而是站点自己的 React 页面 `/oauth/authorize`：

```
客户端打开 /api/mcp/oauth/authorize?...
  ├─ 未登录 → 302 /login?next=<原地址>   （站内登录页，登录后自动回来）
  └─ 已登录 → 302 /oauth/authorize?...   （站内授权页，与站点同主题同组件）
                └─ 点「授权并继续」→ POST /api/mcp/oauth/confirm → 返回跳转地址
                      └─ 浏览器整页跳到客户端回调，带上 code/state/iss
```

这样做的好处是授权页永远跟着站点主题走（深浅色、字体、组件都一致），
不需要为授权再维护一份独立样式。

> 踩坑记录：早期版本让服务端自己渲染登录页，并加了 `form-action 'self'` 的 CSP。
> Chrome 会把「表单提交后的 302 重定向」也纳入 form-action 检查，于是提交后回跳客户端
> 被直接拦掉，现象是**点了登录毫无反应**。现在页面在站内、由 JS 触发跳转，不存在这个限制；
> 若日后又出现服务端渲染的表单页，别给 form-action。

三个设计取舍：

- **不新建令牌表**：`access_token` 就是站点会话 id。有效期 7 天、退出登录即吊销、
  进程重启不失效，全部复用现成机制。
- **授权码只在内存**：5 分钟、用一次即删，进程重启作废（重新点一次授权即可），
  不换来一张需要清理和过期的磁盘表。
- **PKCE 必查**，回调域名走白名单（Gemini / Claude / ChatGPT / 回环地址 + 本站自身）。
  自建客户端调试时用 `JM_AURA_MCP_OAUTH_REDIRECT_HOSTS` 追加域名。

> 强制所有请求都必须登录：设 `JM_AURA_MCP_REQUIRE_AUTH=1`。
> 开启后未认证请求返回 HTTP 401 + `WWW-Authenticate`，客户端据此触发授权流程。

## 工具

| 工具 | 权限 | 说明 |
|---|---|---|
| `search_comics` | 匿名 | 关键词搜索，返回 id / 标题 / 作者 / 标签 / 封面（默认附前 3 张封面图） |
| `get_comic` | 匿名 | 简介、作者、标签、完整章节表 + 封面图 |
| `get_chapter_pages` | 匿名 | 页码清单 + 每页地址；`previews=1..4` 时附开头几页的画面 |
| `get_chapter_page_image` | 匿名 | 单页图片，**图像块排在第一位** |
| `get_comments` | 匿名 | 评论区，分页 |
| `get_leaderboard` | 匿名 | 榜单（jm：分类×排序；bika：时间段×浏览榜） |
| `get_random` | 匿名 | 随机推荐 |
| `get_my_favorites` | 登录 | 云端收藏 |
| `get_my_history` | 登录 | 阅读历史 |
| `post_comment` | 登录 + 写开关 | 发评论（默认不注册此工具） |
| `search_novels` | 匿名 | 搜索小说（只有 jm 源），默认附封面图 |
| `get_novel` | 匿名 | 小说详情：简介、标签、收藏状态 + 章节目录（默认 40 话，可翻页）+ 封面 |
| `get_novel_chapter` | 匿名 | 小说正文，**纯文本**（已剥 HTML 与内联样式），`lang=tw\|cn` 选语言 |
| `get_novel_comments` | 匿名 | 小说评论区，分页 |
| `get_novel_list` | 匿名 | 小说列表（mr 最新 / mv 最多浏览 / tf 今日热门） |
| `get_random_novels` | 匿名 | 随机推荐小说 |
| `get_my_novel_favorites` | 登录 | 小说收藏 |
| `post_novel_comment` | 登录 + 写开关 | 给小说发评论（默认不注册此工具） |

所有工具都接受 `source` 参数：`jm`（禁漫，默认）或 `bika`（哔咔）。

列表类工具（`search_comics`、`get_leaderboard`、`get_random`、`get_comic`）都接受
`covers` 参数：默认 3（详情页 1），`0` 表示只给链接、不要图。

### 图片一律给图，不只给链接

模型只有真看到画面才分得清「是不是这部」「这一段在讲什么」；只给 URL 它只能靠标题猜，
而且会**误以为自己看过**。所以：

- 封面：列表与详情默认附上（`covers` 控制张数）。
- 章节页：`get_chapter_page_image` 的图像块**排在文本之前**。

> 这是被一次真实事故逼出来的：Gemini 只拿到文本块（`{"bytes":...,"mime":...,"url":...}`），
> 却基于「看过图」的错觉复述画面内容。原因是**客户端**把 MCP 图像块丢了
> （已知问题：google/adk-python#8118、antigravity-cli#1828、copilot-cli#4536），
> 只取工具结果的第一个块或干脆降级成 base64 文本。
> 服务端能做的只有「把图排第一位、图放前、链接放后」；若客户端仍然只显示链接，
> 说明它没有把图交给模型，应让用户自己打开链接，或换用支持图像块的客户端。

### 为什么图片要分两步取

一章常 80~130 页，单页 80~300KB。整章塞给模型是 10~30MB，base64 再涨三分之一，
任何客户端都承受不了。所以拆成「先拿清单、再按页取图」：

```
get_chapter_pages  →  { count: 89, pages: [{page:1, name:"00001.webp", url:"..."}, ...] }
get_chapter_page_image { chapter_id, page: 37, width: 720 }
   ← [{type:"text", text:"{...从哪个源、第几页、多大...}"},
      {type:"image", mimeType:"image/jpeg", data:"<base64>"}]
```

`width` 默认 720，可调 320~1200。源图不比目标宽时原样透传（不放大、不重编码）。

## 小说（只有 jm 源）

网页端本来就支持 JM 小说（列表/搜索/详情/正文/收藏/评论），MCP 这边补齐了同一套能力，
但按「给模型读」的方式做了投影：

- **正文剥成纯文本**：上游给的是带内联样式的 `<p><span style="font-size:12pt">…`，
  模型读标签纯属浪费 token。复用导出 txt/epub 那套 `novelHTMLToText`，段落间保留空行。
- **语言可选**：`lang=tw`（默认，繁体）或 `cn`（简体），两种正文确实不同。
- **单话长度有上限**：60000 字符，超了截断并告知总长度（一话常见 5~15KB，
  长的能到几十万字符，一次全塞会把前后信息挤掉）。
- **章节表分页**：与漫画同一口径，默认 40 话 + `chapter_next_offset`。
- **哔咔没有小说**：传 `source=bika` 会明确报「该源没有小说」，
  而不是返回空列表让模型以为查无此书。

> 小说阅读历史站内没有做（历史表按漫画 aid 存），所以也没有对应的 MCP 工具。

## 环境变量

| 变量 | 默认 | 说明 |
|---|---|---|
| `JM_AURA_MCP_ENABLE` | 开 | 设 `0`/`false` 关闭整个端点 |
| `JM_AURA_MCP_WRITE` | 关 | 设 `1` 才注册 `post_comment` |
| `JM_AURA_MCP_SPONSOR_ONLY` | 关 | 设 `1` 后整个端点只对爱发电赞助者开放 |
| `JM_AURA_MCP_REQUIRE_AUTH` | 关 | 设 `1` 后未登录请求一律 401，强制走 OAuth |
| `JM_AURA_MCP_OAUTH_REDIRECT_HOSTS` | 空 | 逗号分隔，追加允许的回调域名 |
| `JM_AURA_PUBLIC_BASE` | 空 | 显式指定对外基址，签 OAuth 元数据用 |

`post_comment` 关闭时**不会出现在 `tools/list` 里** —— 模型不知道它存在，
比「列出来但一调就报错」更干净，也不会诱导 AI 尝试发送。

## 限额

| 维度 | 额度 |
|---|---|
| 全部请求 | 120 次/分钟/IP |
| 取图 | 30 次/分钟/IP（含封面与预览） |
| 换令牌 | 60 次/分钟/IP |
| 发评论 | 3 条/10 分钟/账号 |
| 认证失败 | 10 次/5 分钟 后暂时锁定 |
| 请求体 | 64KB（图片只在响应里，不受此限） |

## 缓存与性能

- 章节图片结果按 `(源, 章节, 页, 宽度)` 缓存，上限 48MB LRU。实测重复取同一页 3ms。
- 封面图复用站内封面链路（镜像回退 + 缩略图 LRU），并发上限 4 —— 上游对突发并发不友好，
  给多了会挂连接。单张约 20~40KB。
- 章节视图模板（`chapter_view_template`）的提取结果按章节缓存 2 小时。
  那个页面带时间戳参数、天生不可缓存，实测一次 0.6~1 秒；不缓存的话逐页取图会被它拖垮。
- 反置乱复用阅读链路已有的解码缓存，同一页往往已被浏览器请求解过一次。

## 发评论的审计

写操作会追加到数据目录下的 `mcp_audit.log`（4MB 轮转，保留 2 份），
记录时间、账号、源、作品 id、字数与结果，**不记录评论正文**。

## 已知取舍

- 不实现服务端推送（SSE），`GET /api/mcp` 返回 405。工具调用都是请求-响应模式，用不上推送。
- 不实现 MCP 的 resources / prompts 能力，只声明 `tools`。
- 匿名身份是固定常量 `mcp:anon`，不是每次请求新建的游客 id ——
  否则上游缓存键会被打散，命中率归零，站点的「在线人数」也会被 AI 调用撑爆。
