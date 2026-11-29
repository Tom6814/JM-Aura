// MCP 接口：给人看的配置页。
//
// 目标很单一 —— 让人在这页上拿到「填什么、怎么填」，粘到 AI 客户端就能用。
// 为此刻意做得很轻：
//   - 整页只发一次 GET /api/mcp/info（工具清单与限额由后端给，前端不硬编码，
//     否则后端一改页面就开始说谎）；
//   - 不做轮询、不做实时探测，没有定时器；
//   - 复制走 navigator.clipboard，不可用时回落到旧式 execCommand，
//     保证 http:// 与老浏览器也能用。
import { useMemo, useState } from 'react'
import Alert from '@mui/material/Alert'
import Box from '@mui/material/Box'
import Button from '@mui/material/Button'
import Card from '@mui/material/Card'
import CardContent from '@mui/material/CardContent'
import Chip from '@mui/material/Chip'
import Divider from '@mui/material/Divider'
import Stack from '@mui/material/Stack'
import TextField from '@mui/material/TextField'
import Typography from '@mui/material/Typography'
import ContentCopyIcon from '@mui/icons-material/ContentCopy'
import SmartToyIcon from '@mui/icons-material/SmartToy'
import CheckIcon from '@mui/icons-material/Check'
import { api } from '../api'
import { CenterLoading, ErrorState, SectionTitle, useAsync } from '../components'
import { useToast } from '../toast'

interface McpToolItem {
  name: string
  label: string
  auth_required: boolean
  write: boolean
}

interface McpLimit {
  label: string
  value: string
}

interface McpInfo {
  enabled: boolean
  write_enabled: boolean
  endpoint: string
  protocol: string
  server: { name: string; version: string }
  tools: McpToolItem[]
  limits: McpLimit[]
  sponsor_only: boolean
  sponsor_hint: string
  oauth: {
    enabled: boolean
    require_auth: boolean
    authorize: string
    token_endpoint: string
    metadata: string
  }
}

function asRecord(v: unknown): Record<string, unknown> {
  return v && typeof v === 'object' ? (v as Record<string, unknown>) : {}
}

function normalize(raw: unknown): McpInfo {
  const r = asRecord(raw)
  const tools = Array.isArray(r.tools) ? r.tools : []
  const limits = Array.isArray(r.limits) ? r.limits : []
  const server = asRecord(r.server)
  const oauth = asRecord(r.oauth)
  return {
    enabled: r.enabled === true,
    write_enabled: r.write_enabled === true,
    endpoint: String(r.endpoint ?? ''),
    protocol: String(r.protocol ?? ''),
    server: { name: String(server.name ?? ''), version: String(server.version ?? '') },
    oauth: {
      enabled: oauth.enabled === true,
      require_auth: oauth.require_auth === true,
      authorize: String(oauth.authorize ?? ''),
      token_endpoint: String(oauth.token_endpoint ?? ''),
      metadata: String(oauth.metadata ?? ''),
    },
    sponsor_only: r.sponsor_only === true,
    sponsor_hint: String(r.sponsor_hint ?? ''),
    tools: tools.map((t) => {
      const m = asRecord(t)
      return {
        name: String(m.name ?? ''),
        label: String(m.label ?? ''),
        auth_required: m.auth_required === true,
        write: m.write === true,
      }
    }),
    limits: limits.map((l) => {
      const m = asRecord(l)
      return { label: String(m.label ?? ''), value: String(m.value ?? '') }
    }),
  }
}

/** 把字符串按 UTF-8 编成 base64。
 *  不能直接用 btoa(s)：它只接受 Latin-1，密码里带中文会抛 InvalidCharacterError，
 *  而服务端是按 UTF-8 字节解 base64 的，两边必须一致。 */
function b64utf8(s: string): string {
  const bytes = new TextEncoder().encode(s)
  let bin = ''
  for (let i = 0; i < bytes.length; i += 1) bin += String.fromCharCode(bytes[i])
  return btoa(bin)
}

/** 复制文本。clipboard API 只在安全上下文（https / localhost）可用，
 *  所以必须留一条 execCommand 的旧路，否则 http 访问时按钮就是死的。 */
async function copyText(text: string): Promise<boolean> {
  try {
    if (navigator.clipboard && window.isSecureContext) {
      await navigator.clipboard.writeText(text)
      return true
    }
  } catch {
    /* 落到下面 */
  }
  try {
    const ta = document.createElement('textarea')
    ta.value = text
    ta.setAttribute('readonly', '')
    ta.style.position = 'fixed'
    ta.style.top = '-1000px'
    ta.style.opacity = '0'
    document.body.appendChild(ta)
    ta.select()
    ta.setSelectionRange(0, ta.value.length)
    const okFlag = document.execCommand('copy')
    document.body.removeChild(ta)
    return okFlag
  } catch {
    return false
  }
}

function CopyButton({ text, label = '复制' }: { text: string; label?: string }) {
  const { toast } = useToast()
  const [done, setDone] = useState(false)
  return (
    <Button
      size="small"
      variant="outlined"
      startIcon={done ? <CheckIcon /> : <ContentCopyIcon />}
      onClick={async () => {
        const okFlag = await copyText(text)
        if (okFlag) {
          setDone(true)
          window.setTimeout(() => setDone(false), 1600)
        } else {
          toast('复制失败，请长按或手动选中文本', 'error')
        }
      }}
      sx={{ flexShrink: 0, whiteSpace: 'nowrap' }}
    >
      {done ? '已复制' : label}
    </Button>
  )
}

/** 只读的单行地址框：长 URL 允许横向滚动，不换行撑高布局。 */
function AddressRow({ value }: { value: string }) {
  return (
    <Stack direction="row" spacing={1} alignItems="center">
      <Box
        sx={{
          flex: 1,
          minWidth: 0,
          px: 1.25,
          py: 1,
          borderRadius: 2,
          bgcolor: 'action.hover',
          fontFamily: 'ui-monospace, SFMono-Regular, Menlo, Consolas, monospace',
          fontSize: 13,
          whiteSpace: 'nowrap',
          overflowX: 'auto',
          // 移动端惯性滚动更跟手；不引任何 JS。
          WebkitOverflowScrolling: 'touch',
        }}
      >
        {value}
      </Box>
      <CopyButton text={value} />
    </Stack>
  )
}

function CodeBlock({ text }: { text: string }) {
  return (
    <Box
      component="pre"
      sx={{
        m: 0,
        p: 1.5,
        borderRadius: 2,
        bgcolor: 'action.hover',
        fontFamily: 'ui-monospace, SFMono-Regular, Menlo, Consolas, monospace',
        fontSize: 12.5,
        lineHeight: 1.65,
        overflowX: 'auto',
        WebkitOverflowScrolling: 'touch',
      }}
    >
      {text}
    </Box>
  )
}

function AuthGenerator({
  endpoint,
  oauth,
  sponsorOnly,
}: {
  endpoint: string
  oauth: McpInfo['oauth']
  sponsorOnly: boolean
}) {
  const [account, setAccount] = useState('')
  const [password, setPassword] = useState('')

  const header = useMemo(() => {
    if (!account.trim() || !password) return ''
    return 'Basic ' + b64utf8(`${account.trim()}:${password}`)
  }, [account, password])

  const snippet = useMemo(() => {
    const lines = [
      '{',
      '  "mcpServers": {',
      '    "jm-aura": {',
      '      "type": "http",',
      `      "url": "${endpoint}"`,
    ]
    if (header) {
      lines[lines.length - 1] += ','
      lines.push(`      "headers": { "Authorization": "${header}" }`)
    }
    lines.push('    }', '  }', '}')
    return lines.join('\n')
  }, [endpoint, header])

  return (
    <Stack spacing={1.5}>
      <Typography variant="body2" color="text.secondary" sx={{ lineHeight: 1.8 }}>
        {sponsorOnly ? (
          <>
            填你的赞助账号与密码，生成认证头。
            <Box component="span" sx={{ fontWeight: 700 }}>
              不填会被拒绝（401）
            </Box>
            ——这个接口不对匿名开放。
          </>
        ) : (
          <>
            想让 AI 读你的收藏、阅读历史，或代你发评论，就填账号密码生成认证头。
            <Box component="span" sx={{ fontWeight: 700 }}>
              不填就是匿名只读。
            </Box>
          </>
        )}
        认证头
        <Box component="span" sx={{ fontWeight: 700 }}>
          只在这台设备的浏览器里计算
        </Box>
        ，不会发送到任何地方；密码也不会被保存。
      </Typography>
      <Stack direction={{ xs: 'column', sm: 'row' }} spacing={1.5}>
        <TextField
          size="small"
          label="Aura 账号"
          value={account}
          autoComplete="username"
          onChange={(e) => setAccount(e.target.value)}
          sx={{ flex: 1 }}
          // 强制 label 常驻边框上方：否则「空值→有值」时 label 会做位移动画，
          // 两个并排输入框在动画期间高度不一致，看起来会像没对齐。
          slotProps={{ inputLabel: { shrink: true } }}
          placeholder="你的站点账号"
        />
        <TextField
          size="small"
          label="密码"
          type="password"
          value={password}
          autoComplete="current-password"
          onChange={(e) => setPassword(e.target.value)}
          sx={{ flex: 1 }}
          slotProps={{ inputLabel: { shrink: true } }}
          placeholder="你的站点密码"
        />
      </Stack>
      {header && (
        <Stack direction="row" spacing={1} alignItems="center">
          <Box
            sx={{
              flex: 1,
              minWidth: 0,
              px: 1.25,
              py: 1,
              borderRadius: 2,
              bgcolor: 'action.hover',
              fontFamily: 'ui-monospace, SFMono-Regular, Menlo, Consolas, monospace',
              fontSize: 12.5,
              whiteSpace: 'nowrap',
              overflowX: 'auto',
              WebkitOverflowScrolling: 'touch',
            }}
          >
            {header}
          </Box>
          <CopyButton text={header} />
        </Stack>
      )}
      <Divider />
      <Stack direction="row" justifyContent="space-between" alignItems="center" spacing={1}>
        <Typography variant="subtitle2" fontWeight={700}>
          客户端配置
        </Typography>
        <CopyButton text={snippet} label="复制配置" />
      </Stack>
      <CodeBlock text={snippet} />
      <Typography variant="caption" color="text.secondary" sx={{ lineHeight: 1.8 }}>
        这是通用的 <code>mcpServers</code> 写法，Claude Desktop、Cursor、Codex 等多数客户端都认。
        字段名以客户端文档为准；只要支持「HTTP 类型 + 自定义请求头」，填 URL 和上面的
        Authorization 即可。
      </Typography>

      {oauth.enabled && (
        <>
          <Divider />
          <Typography variant="subtitle2" fontWeight={700}>
            只会走 OAuth 的客户端（Gemini、Claude 桌面）
          </Typography>
          <Typography variant="body2" color="text.secondary" sx={{ lineHeight: 1.9 }}>
            这类客户端没有填自定义请求头的地方，只给「地址 + Client ID + Client secret」三格。
            本站在那两个位置收的就是{' '}
            <Box component="span" sx={{ fontWeight: 700 }}>
              你自己的 Aura 账号和密码
            </Box>
            ，不需要去任何第三方注册 OAuth 应用：
          </Typography>
          <Stack component="ol" sx={{ m: 0, pl: 2.5, '& li': { mb: 0.75 } }}>
            <Typography component="li" variant="body2" sx={{ lineHeight: 1.8 }}>
              MCP Server URL 填上面的端点地址
            </Typography>
            <Typography component="li" variant="body2" sx={{ lineHeight: 1.8 }}>
              Client ID 填 Aura 账号，Client secret 填 Aura 密码
            </Typography>
            <Typography component="li" variant="body2" sx={{ lineHeight: 1.8 }}>
              若它随后弹出本站的授权登录页，就在那一页填同一套账号密码；之后它自己保存令牌，不再问
            </Typography>
          </Stack>
          <Typography variant="caption" color="text.secondary" sx={{ lineHeight: 1.8 }}>
            令牌就是本站的登录会话（7 天），退出登录即失效。密码只在服务端校验，不会存明文、
            也不会回传给客户端。
          </Typography>
        </>
      )}
    </Stack>
  )
}

export default function McpPage() {
  const info = useAsync(async () => normalize(await api.get('/api/mcp/info')), [])

  if (info.loading) return <CenterLoading label="读取 MCP 配置…" />
  if (info.error)
    return <ErrorState message={`读取失败：${info.error}`} onRetry={info.reload} />
  if (!info.data) return <ErrorState message="没有拿到 MCP 配置" onRetry={info.reload} />

  const d = info.data
  if (!d.enabled) {
    return (
      <Stack spacing={2}>
        <SectionTitle>
          <SmartToyIcon sx={{ color: 'primary.main' }} /> MCP 接口
        </SectionTitle>
        <Alert severity="info">
          本站当前未开启 MCP 接口。若这是你自己的部署，设置环境变量{' '}
          <code>JM_AURA_MCP_ENABLE=1</code> 后重建容器即可。
        </Alert>
      </Stack>
    )
  }

  const authCount = d.tools.filter((t) => t.auth_required).length

  return (
    <Stack spacing={2}>
      <SectionTitle>
        <SmartToyIcon sx={{ color: 'primary.main' }} /> MCP 接口
      </SectionTitle>

      <Card sx={{ borderRadius: 3 }}>
        <CardContent>
          <Stack direction="row" spacing={1} flexWrap="wrap" useFlexGap sx={{ mb: 1.5 }}>
            <Chip size="small" color="success" label="已开启" />
            <Chip
              size="small"
              color={d.write_enabled ? 'warning' : 'default'}
              label={d.write_enabled ? '允许发评论' : '只读'}
            />
            <Chip size="small" variant="outlined" label={`协议 ${d.protocol}`} />
            {d.oauth.require_auth && (
              <Chip size="small" color="secondary" label="强制登录" />
            )}
            {d.sponsor_only && (
              <Chip size="small" color="warning" label="爱发电赞助者专享" />
            )}
          </Stack>
          <Typography sx={{ lineHeight: 1.9, mb: 2 }}>
            这是给 AI 用的接口（Model Context Protocol）：接上之后，AI 能替你搜索作品、读简介与评论、
            逐页看漫画。下面这些填进客户端的 MCP 配置就能用。
          </Typography>

          {d.sponsor_only && (
            <Alert severity="warning" sx={{ mb: 2, lineHeight: 1.85 }}>
              这个接口只对<Box component="span" sx={{ fontWeight: 700 }}>爱发电赞助者</Box>开放。
              连接时要用本站账号，并先在站点「设置 → 爱发电赞助」里绑定赞助订单号；
              否则会返回 403（不是地址填错，也不是密码错）。绑定一次永久有效。
            </Alert>
          )}

          <Typography variant="subtitle2" fontWeight={700} sx={{ mb: 1 }}>
            端点地址
          </Typography>
          <AddressRow value={d.endpoint} />
          <Typography variant="caption" color="text.secondary" sx={{ display: 'block', mt: 1, lineHeight: 1.8 }}>
            只接受 POST，无状态：服务重启不会让已配置的客户端掉线。
          </Typography>
        </CardContent>
      </Card>

      <Card sx={{ borderRadius: 3 }}>
        <CardContent>
          <SectionTitle>认证与配置</SectionTitle>
          <AuthGenerator endpoint={d.endpoint} oauth={d.oauth} sponsorOnly={d.sponsor_only} />
        </CardContent>
      </Card>

      <Card sx={{ borderRadius: 3 }}>
        <CardContent>
          <SectionTitle>
            可用工具
            <Chip size="small" label={`${d.tools.length} 个`} sx={{ ml: 1 }} />
          </SectionTitle>
          <Stack divider={<Divider flexItem />} spacing={1}>
            {d.tools.map((t) => (
              <Stack key={t.name} direction="row" spacing={1.5} alignItems="center" sx={{ py: 0.5 }}>
                <Box sx={{ flex: 1, minWidth: 0 }}>
                  <Typography variant="body2" fontWeight={600} noWrap>
                    {t.label || t.name}
                  </Typography>
                  <Typography
                    variant="caption"
                    color="text.secondary"
                    sx={{
                      display: 'block',
                      fontFamily: 'ui-monospace, SFMono-Regular, Menlo, Consolas, monospace',
                      whiteSpace: 'nowrap',
                      overflowX: 'auto',
                    }}
                  >
                    {t.name}
                  </Typography>
                </Box>
                {t.write && (
                  <Chip size="small" color="warning" variant="outlined" label="写操作" />
                )}
                <Chip
                  size="small"
                  variant="outlined"
                  color={t.auth_required ? 'primary' : 'default'}
                  label={t.auth_required ? '需登录' : '匿名'}
                />
              </Stack>
            ))}
          </Stack>
          <Typography variant="caption" color="text.secondary" sx={{ display: 'block', mt: 1.5, lineHeight: 1.8 }}>
            其中 {authCount} 个需要登录。搜索、详情、评论、榜单、随机、看图与小说正文都匿名可用；
            收藏、阅读历史与发评论需要带上账号。
          </Typography>
        </CardContent>
      </Card>

      <Card sx={{ borderRadius: 3 }}>
        <CardContent>
          <SectionTitle>限额与注意</SectionTitle>
          <Stack spacing={0.75} sx={{ mb: 1.5 }}>
            {d.limits.map((l) => (
              <Stack key={l.label} direction="row" justifyContent="space-between" spacing={2}>
                <Typography variant="body2" color="text.secondary">
                  {l.label}
                </Typography>
                <Typography variant="body2" fontWeight={600}>
                  {l.value}
                </Typography>
              </Stack>
            ))}
          </Stack>
          <Divider sx={{ mb: 1.5 }} />
          <Stack spacing={1}>
            <Typography variant="body2" sx={{ lineHeight: 1.85 }}>
              · 取图是按页取的：AI 会先拿页码清单，再一页一页看。一章常有上百页，别指望它一口气看完。
            </Typography>
            <Typography variant="body2" sx={{ lineHeight: 1.85 }}>
              · 认证头里带着你的密码（编码后仍然是密码），
              <Box component="span" sx={{ fontWeight: 700 }}>
                只往 HTTPS 地址上填
              </Box>
              ，别贴进公开的配置分享里。
            </Typography>
            <Typography variant="body2" sx={{ lineHeight: 1.85 }}>
              · 发评论是
              <Box component="span" sx={{ fontWeight: 700 }}>
                公开且不能撤回
              </Box>
              的：它会以你的账号出现在评论区。本站默认关闭该工具，开启时每次发送都会写审计日志。
            </Typography>
            <Typography variant="caption" color="text.secondary" sx={{ lineHeight: 1.8 }}>
              MCP（Model Context Protocol）是让 AI 客户端调用站点能力的开放协议。
            </Typography>
          </Stack>
        </CardContent>
      </Card>
    </Stack>
  )
}
