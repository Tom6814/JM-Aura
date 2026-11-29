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

客户端配置里填端点 URL 即可。需要账号能力（收藏、历史、发评论）时，加一个请求头：

```
Authorization: Basic base64(你的Aura账号:密码)
```

也可以直接带站点的 `jm_aura_sid` cookie（浏览器登录后从开发者工具里复制）。
两者都没有时按匿名处理，只能读公开内容。

> Basic 认证的密码会随请求发送，所以务必走 HTTPS。
> 认证结果在服务端缓存 10 分钟，同一账号的连续调用不会反复跑密码哈希。

## 工具

| 工具 | 权限 | 说明 |
|---|---|---|
| `search_comics` | 匿名 | 关键词搜索，返回 id / 标题 / 作者 / 标签 / 封面 |
| `get_comic` | 匿名 | 简介、作者、标签、完整章节表 |
| `get_chapter_pages` | 匿名 | 页码清单（纯文本）+ 每页地址 |
| `get_chapter_page_image` | 匿名 | 单页图片，作为图像内容块返回 |
| `get_comments` | 匿名 | 评论区，分页 |
| `get_leaderboard` | 匿名 | 榜单（jm：分类×排序；bika：时间段×浏览榜） |
| `get_random` | 匿名 | 随机推荐 |
| `get_my_favorites` | 登录 | 云端收藏 |
| `get_my_history` | 登录 | 阅读历史 |
| `post_comment` | 登录 + 写开关 | 发评论（默认不注册此工具） |

所有工具都接受 `source` 参数：`jm`（禁漫，默认）或 `bika`（哔咔）。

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

## 环境变量

| 变量 | 默认 | 说明 |
|---|---|---|
| `JM_AURA_MCP_ENABLE` | 开 | 设 `0`/`false` 关闭整个端点 |
| `JM_AURA_MCP_WRITE` | 关 | 设 `1` 才注册 `post_comment` |

`post_comment` 关闭时**不会出现在 `tools/list` 里** —— 模型不知道它存在，
比「列出来但一调就报错」更干净，也不会诱导 AI 尝试发送。

## 限额

| 维度 | 额度 |
|---|---|
| 全部请求 | 120 次/分钟/IP |
| 取图 | 30 次/分钟/IP |
| 发评论 | 3 条/10 分钟/账号 |
| 认证失败 | 10 次/5 分钟 后暂时锁定 |
| 请求体 | 64KB（图片只在响应里，不受此限） |

## 缓存与性能

- 章节图片结果按 `(源, 章节, 页, 宽度)` 缓存，上限 48MB LRU。实测重复取同一页 3ms。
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