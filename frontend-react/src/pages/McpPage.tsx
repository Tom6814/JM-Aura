// MCP 接口：给人看的配置页。
//
// 目标很单一 —— 让人在这页上拿到「填什么、怎么填」，粘到 AI 客户端就能用。
// 为此刻意做得很轻：
//   - 整页只发一次 GET /api/mcp/info（工具清单与限额由后端给，前端不硬编码，
//     否则后端一改页面就开始说谎）；
//   - 不做轮询、不做实时探测，没有定时器；
//   - 不用 MUI 的 Tabs / Accordion：模式切换就是一个受控 state + 条件渲染，
//     只挂载当前模式的内容，既省 chunk 体积也省 DOM；
//   - 复制走 navigator.clipboard，不可用时回落到旧式 execCommand，
//     保证 http:// 与老浏览器也能用。
import { useMemo, useState } from 'react'
import Box from '@mui/material/Box'
import Button from '@mui/material/Button'
import ButtonBase from '@mui/material/ButtonBase'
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
  oauth: {
    enabled: boolean
    require_auth: boolean
    authorize: string
    token_endpoint: string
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
    sponsor_only: r.sponsor_only === true,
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
    oauth: {
      enabled: oauth.enabled === true,
      require_auth: oauth.require_auth === true,
      authorize: String(oauth.authorize ?? ''),
      token_endpoint: String(oauth.token_endpoint ?? ''),
    },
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

// 共用的样式对象放在组件外：sx 传字面量会每次渲染产生新对象，
// 提到外面能让 emotion 直接命中缓存，长列表下省掉无谓的重算。
const mono = 'ui-monospace, SFMono-Regular, Menlo, Consolas, monospace'
const boxSx = {
  px: 1.25,
  py: 1,
  borderRadius: 2,
  bgcolor: 'action.hover',
  fontFamily: mono,
  fontSize: 13,
} as const
const scrollXSx = {
  ...boxSx,
  whiteSpace: 'nowrap',
  overflowX: 'auto',
  WebkitOverflowScrolling: 'touch',
} as const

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
function AddressRow({ value, copyLabel = '复制' }: { value: string; copyLabel?: string }) {
  return (
    <Stack direction="row" spacing={1} alignItems="center">
      <Box sx={{ flex: 1, minWidth: 0, ...scrollXSx }}>{value}</Box>
      <CopyButton text={value} label={copyLabel} />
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
        fontFamily: mono,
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

/** 轻量分段切换。不用 Tabs：Tabs 会带上整套 ARIA 与过渡样式，
 *  这里只需要「一排可点的按钮 + 一个受控值」。 */
function Segmented<T extends string>({
  value,
  onChange,
  items,
}: {
  value: T
  onChange: (v: T) => void
  items: { value: T; label: string }[]
}) {
  return (
    <Box
      role="tablist"
      sx={{
        display: 'flex',
        // 放不下就换行，不用横向滚动：这种小控件里的横向滚动条用户基本发现不了，
        // 只会觉得「最后一个选项被切掉了」。
        flexWrap: 'wrap',
        gap: 0.5,
        p: 0.5,
        borderRadius: 2.5,
        bgcolor: 'action.hover',
      }}
    >
      {items.map((it) => {
        const active = it.value === value
        return (
          <ButtonBase
            key={it.value}
            role="tab"
            aria-selected={active}
            onClick={() => onChange(it.value)}
            sx={{
              flex: '0 0 auto',
              px: 1.5,
              py: 0.75,
              borderRadius: 2,
              fontSize: 13.5,
              fontWeight: active ? 700 : 500,
              whiteSpace: 'nowrap',
              color: active ? 'primary.main' : 'text.secondary',
              bgcolor: active ? 'background.paper' : 'transparent',
              boxShadow: active ? 1 : 0,
              transition: 'color 120ms, background-color 120ms',
            }}
          >
            {it.label}
          </ButtonBase>
        )
      })}
    </Box>
  )
}

type Mode = 'oauth' | 'header' | 'cookie'

function AccountFields({
  account,
  password,
  setAccount,
  setPassword,
}: {
  account: string
  password: string
  setAccount: (v: string) => void
  setPassword: (v: string) => void
}) {
  return (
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
  )
}

function ConnectCard({ info }: { info: McpInfo }) {
  const [mode, setMode] = useState<Mode>('oauth')
  const [account, setAccount] = useState('')
  const [password, setPassword] = useState('')

  const header = useMemo(() => {
    if (!account.trim() || !password) return ''
    return 'Basic ' + b64utf8(`${account.trim()}:${password}`)
  }, [account, password])

  const plainSnippet = useMemo(
    () =>
      [
        '{',
        '  "mcpServers": {',
        '    "jm-aura": {',
        '      "type": "http",',
        `      "url": "${info.endpoint}"`,
        '    }',
        '  }',
        '}',
      ].join('\n'),
    [info.endpoint],
  )

  const headerSnippet = useMemo(() => {
    if (!header) return plainSnippet
    return [
      '{',
      '  "mcpServers": {',
      '    "jm-aura": {',
      '      "type": "http",',
      `      "url": "${info.endpoint}",`,
      `      "headers": { "Authorization": "${header}" }`,
      '    }',
      '  }',
      '}',
    ].join('\n')
  }, [header, plainSnippet, info.endpoint])

  // 三种接法按「客户端能填什么」划分，而不是按协议划分：
  // 用户真正的问题永远是「我这个客户端只给我这几格，我该填什么」。
  const items: { value: Mode; label: string }[] = [
    { value: 'oauth', label: '地址 + 账号密码' },
    { value: 'header', label: '自定义请求头' },
    { value: 'cookie', label: '浏览器已登录' },
  ]

  return (
    <Card sx={{ borderRadius: 3 }}>
      <CardContent>
        <SectionTitle>接上去</SectionTitle>
        <Typography variant="caption" color="text.secondary" sx={{ display: 'block', mb: 1 }}>
          不确定选哪个？只给你「地址 + Client ID + 密码」三格的，选第一个；
          能贴 JSON 配置或自定义请求头的，选第二个。
        </Typography>
        <Segmented value={mode} onChange={setMode} items={items} />

        <Box sx={{ mt: 1.75 }}>
          {mode === 'oauth' && (
            <Stack spacing={1.5}>
              <Typography variant="body2" color="text.secondary" sx={{ lineHeight: 1.85 }}>
                Gemini、Claude 桌面这类客户端只给三格：<b>地址</b>、<b>Client ID</b>、
                <b>Client secret</b>。本站不用你去第三方注册 OAuth 应用 ——
                后两格直接填你的{' '}
                <Box component="span" sx={{ fontWeight: 700 }}>
                  Aura 账号和密码
                </Box>
                。
              </Typography>
              <Stack spacing={0.75}>
                <Typography variant="caption" color="text.secondary">
                  MCP Server URL
                </Typography>
                <AddressRow value={info.endpoint} />
                <Typography variant="caption" color="text.secondary">
                  Client ID / Client secret
                </Typography>
                <Typography variant="body2" sx={{ lineHeight: 1.8 }}>
                  分别填你的站点账号与密码。客户端随后会打开本站的授权页：
                  未登录会先让你登录一次，登录后点「授权并继续」即完成，之后它自己保存令牌。
                </Typography>
              </Stack>
              <Divider />
              <Stack direction="row" justifyContent="space-between" alignItems="center" spacing={1}>
                <Typography variant="subtitle2" fontWeight={700}>
                  客户端配置
                </Typography>
                <CopyButton text={plainSnippet} label="复制配置" />
              </Stack>
              <CodeBlock text={plainSnippet} />
              <Typography variant="caption" color="text.secondary" sx={{ lineHeight: 1.8 }}>
                令牌就是本站登录会话（7 天），退出登录即失效。密码只在服务端校验，不存明文、不回流。
              </Typography>
            </Stack>
          )}

          {mode === 'header' && (
            <Stack spacing={1.5}>
              <Typography variant="body2" color="text.secondary" sx={{ lineHeight: 1.85 }}>
                支持自定义请求头的老客户端（Claude Desktop、Cursor、Codex）用这条：
                填账号密码生成认证头。
                <Box component="span" sx={{ fontWeight: 700 }}>
                  只在这台设备的浏览器里计算
                </Box>
                ，不发送到任何地方，也不保存。
              </Typography>
              <AccountFields
                account={account}
                password={password}
                setAccount={setAccount}
                setPassword={setPassword}
              />
              {header && (
                <Stack direction="row" spacing={1} alignItems="center">
                  <Box sx={{ flex: 1, minWidth: 0, ...scrollXSx }}>{header}</Box>
                  <CopyButton text={header} />
                </Stack>
              )}
              <Stack direction="row" justifyContent="space-between" alignItems="center" spacing={1}>
                <Typography variant="subtitle2" fontWeight={700}>
                  客户端配置
                </Typography>
                <CopyButton text={headerSnippet} label="复制配置" />
              </Stack>
              <CodeBlock text={headerSnippet} />
            </Stack>
          )}

          {mode === 'cookie' && (
            <Stack spacing={1.5}>
              <Typography variant="body2" color="text.secondary" sx={{ lineHeight: 1.85 }}>
                在浏览器里已经登录本站时，客户端可以直接复用登录会话，不用再传密码：
                从开发者工具的 Cookie 里复制 <code>jm_aura_sid</code> 的值，作为请求头带上。
              </Typography>
              <CodeBlock text={`Cookie: jm_aura_sid=<从浏览器开发者工具复制的值>`} />
              <Typography variant="caption" color="text.secondary" sx={{ lineHeight: 1.8 }}>
                这等同于把登录凭证交给客户端：会话过期或被清掉就会失效，适合临时调试，不建议长期挂着。
              </Typography>
            </Stack>
          )}
        </Box>
      </CardContent>
    </Card>
  )
}

type ToolFilter = 'all' | 'anon' | 'auth'

function ToolsCard({ tools }: { tools: McpToolItem[] }) {
  const [filter, setFilter] = useState<ToolFilter>('all')

  const shown = useMemo(() => {
    if (filter === 'anon') return tools.filter((t) => !t.auth_required)
    if (filter === 'auth') return tools.filter((t) => t.auth_required)
    return tools
  }, [filter, tools])

  // 按名字分两组就够：小说工具都带 novel，漫画的都不带。
  // 不引入后端分组字段，避免为了页面美观去改协议层。
  const groups = useMemo(() => {
    const comic: McpToolItem[] = []
    const novel: McpToolItem[] = []
    for (const t of shown) (t.name.includes('novel') ? novel : comic).push(t)
    return [
      { title: '漫画', items: comic },
      { title: '小说', items: novel },
    ].filter((g) => g.items.length > 0)
  }, [shown])

  return (
    <Card sx={{ borderRadius: 3 }}>
      <CardContent>
        <Stack
          direction={{ xs: 'column', sm: 'row' }}
          justifyContent="space-between"
          alignItems={{ xs: 'stretch', sm: 'center' }}
          spacing={1.25}
          sx={{ mb: 1.5 }}
        >
          <Box sx={{ display: 'flex', alignItems: 'center', minWidth: 0 }}>
            <SectionTitle>
              可用工具
              <Chip
                size="small"
                // 筛选后显示「命中 / 总数」：只写命中数会让人以为工具变少了。
                label={
                  shown.length === tools.length
                    ? `${tools.length} 个`
                    : `${shown.length} / ${tools.length}`
                }
                sx={{ ml: 1 }}
              />
            </SectionTitle>
          </Box>
          <Segmented
            value={filter}
            onChange={setFilter}
            items={[
              { value: 'all', label: '全部' },
              { value: 'anon', label: '匿名可用' },
              { value: 'auth', label: '需登录' },
            ]}
          />
        </Stack>

        <Stack spacing={1.5}>
          {groups.map((g) => (
            <Box key={g.title}>
              <Typography variant="caption" color="text.secondary" sx={{ fontWeight: 700 }}>
                {g.title} · {g.items.length}
              </Typography>
              <Box
                sx={{
                  mt: 0.5,
                  display: 'grid',
                  // 桌面两列，窄屏一列；grid 自动换行，不需要 JS 测宽度。
                  gridTemplateColumns: { xs: '1fr', sm: '1fr 1fr' },
                  columnGap: 2,
                  rowGap: 0.25,
                }}
              >
                {g.items.map((t) => (
                  <Stack
                    key={t.name}
                    direction="row"
                    spacing={1}
                    alignItems="center"
                    sx={{ py: 0.75, minWidth: 0, borderBottom: 1, borderColor: 'divider' }}
                  >
                    <Box sx={{ flex: 1, minWidth: 0 }}>
                      <Typography variant="body2" fontWeight={600} noWrap>
                        {t.label || t.name}
                      </Typography>
                      <Typography
                        variant="caption"
                        color="text.secondary"
                        sx={{
                          display: 'block',
                          fontFamily: mono,
                          whiteSpace: 'nowrap',
                          overflowX: 'auto',
                          WebkitOverflowScrolling: 'touch',
                        }}
                      >
                        {t.name}
                      </Typography>
                    </Box>
                    {t.write ? (
                      <Chip size="small" color="warning" variant="outlined" label="写操作" />
                    ) : t.auth_required ? (
                      <Chip size="small" color="primary" variant="outlined" label="需登录" />
                    ) : (
                      <Typography variant="caption" color="text.disabled" sx={{ flexShrink: 0 }}>
                        匿名
                      </Typography>
                    )}
                  </Stack>
                ))}
              </Box>
            </Box>
          ))}
        </Stack>
      </CardContent>
    </Card>
  )
}

export default function McpPage() {
  const info = useAsync(async (signal) => normalize(await api.get('/api/mcp/info', { signal })), [])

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
        <Card sx={{ borderRadius: 3 }}>
          <CardContent>
            <Typography sx={{ lineHeight: 1.9 }}>
              本站当前未开启 MCP 接口。若这是你自己的部署，设置环境变量{' '}
              <code>JM_AURA_MCP_ENABLE=1</code> 后重建容器即可。
            </Typography>
          </CardContent>
        </Card>
      </Stack>
    )
  }

  return (
    <Stack spacing={2}>
      <SectionTitle>
        <SmartToyIcon sx={{ color: 'primary.main' }} /> MCP 接口
      </SectionTitle>

      {/* 概览：状态 + 一句话 + 端点。端点放最前面，因为这是 90% 的人唯一要复制的东西。 */}
      <Card sx={{ borderRadius: 3 }}>
        <CardContent>
          <Stack direction="row" spacing={1} flexWrap="wrap" useFlexGap sx={{ mb: 1.5 }}>
            <Chip size="small" color="success" label="已开启" />
            <Chip
              size="small"
              color={d.write_enabled ? 'warning' : 'default'}
              label={d.write_enabled ? '允许发评论' : '只读'}
            />
            {d.sponsor_only && <Chip size="small" color="warning" label="爱发电赞助者专享" />}
            <Chip size="small" variant="outlined" label={`协议 ${d.protocol}`} />
          </Stack>

          <Typography sx={{ lineHeight: 1.9, mb: 1.75 }}>
            这是给 AI 用的接口（Model Context Protocol）：接上之后，AI 能替你搜索作品、
            读简介与评论、逐页看漫画，也能读小说正文。下面选一种接法，把地址填进客户端即可。
          </Typography>

          <AddressRow value={d.endpoint} />

          {d.sponsor_only && (
            <Typography variant="caption" color="text.secondary" sx={{ display: 'block', mt: 1.25, lineHeight: 1.8 }}>
              该接口当前只对爱发电赞助者开放：要用本站账号连接，并先在「设置」里绑定赞助订单号。
              否则会返回 403 —— 那不是地址填错，也不是密码错。
            </Typography>
          )}
          <Typography variant="caption" color="text.secondary" sx={{ display: 'block', mt: 0.75 }}>
            只接受 POST、无状态：服务重启不会让已配置的客户端掉线。
          </Typography>
        </CardContent>
      </Card>

      <ConnectCard info={d} />
      <ToolsCard tools={d.tools} />

      <Card sx={{ borderRadius: 3 }}>
        <CardContent>
          <SectionTitle>限额与注意</SectionTitle>
          <Box
            sx={{
              display: 'grid',
              gridTemplateColumns: { xs: '1fr', sm: 'repeat(3, 1fr)' },
              gap: 1.25,
              mb: 1.75,
            }}
          >
            {d.limits.map((l) => (
              <Box key={l.label} sx={{ px: 1.25, py: 1, borderRadius: 2, bgcolor: 'action.hover' }}>
                <Typography variant="caption" color="text.secondary">
                  {l.label}
                </Typography>
                <Typography variant="body2" fontWeight={600}>
                  {l.value}
                </Typography>
              </Box>
            ))}
          </Box>
          <Stack spacing={0.75}>
            <Typography variant="body2" color="text.secondary" sx={{ lineHeight: 1.85 }}>
              · 取图按页进行：AI 先拿页码清单，再一页一页看。一章常有上百页，别指望一口气看完。
            </Typography>
            <Typography variant="body2" color="text.secondary" sx={{ lineHeight: 1.85 }}>
              · 认证头里带着你的密码（编码后仍然是密码），<b>只往 HTTPS 地址上填</b>，
              别贴进公开分享的配置里。
            </Typography>
            <Typography variant="body2" color="text.secondary" sx={{ lineHeight: 1.85 }}>
              · 发评论是<b>公开且不能撤回</b>的：会以你的账号出现在评论区。本站默认关闭该能力，
              开启后每次发送都写审计日志。
            </Typography>
          </Stack>
        </CardContent>
      </Card>
    </Stack>
  )
}