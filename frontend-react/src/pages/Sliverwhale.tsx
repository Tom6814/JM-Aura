import { useEffect, useMemo, useRef, useState, type ReactNode } from 'react'
import Alert from '@mui/material/Alert'
import Box from '@mui/material/Box'
import Button from '@mui/material/Button'
import Card from '@mui/material/Card'
import CardContent from '@mui/material/CardContent'
import Chip from '@mui/material/Chip'
import Divider from '@mui/material/Divider'
import FormControlLabel from '@mui/material/FormControlLabel'
import MenuItem from '@mui/material/MenuItem'
import LinearProgress from '@mui/material/LinearProgress'
import Paper from '@mui/material/Paper'
import Stack from '@mui/material/Stack'
import Switch from '@mui/material/Switch'
import TextField from '@mui/material/TextField'
import Typography from '@mui/material/Typography'
import AddCircleOutlineIcon from '@mui/icons-material/AddCircleOutline'
import ArticleOutlinedIcon from '@mui/icons-material/ArticleOutlined'
import DashboardOutlinedIcon from '@mui/icons-material/DashboardOutlined'
import DownloadOutlinedIcon from '@mui/icons-material/DownloadOutlined'
import MemoryOutlinedIcon from '@mui/icons-material/MemoryOutlined'
import PeopleOutlineIcon from '@mui/icons-material/PeopleOutline'
import SearchOutlinedIcon from '@mui/icons-material/SearchOutlined'
import SpeedOutlinedIcon from '@mui/icons-material/SpeedOutlined'
import TrendingUpOutlinedIcon from '@mui/icons-material/TrendingUpOutlined'
import VisibilityOutlinedIcon from '@mui/icons-material/VisibilityOutlined'
import CampaignOutlinedIcon from '@mui/icons-material/CampaignOutlined'
import DeleteOutlineIcon from '@mui/icons-material/DeleteOutline'
import InfoOutlinedIcon from '@mui/icons-material/InfoOutlined'
import LogoutIcon from '@mui/icons-material/Logout'
import SaveOutlinedIcon from '@mui/icons-material/SaveOutlined'
import SecurityIcon from '@mui/icons-material/Security'
import VpnKeyIcon from '@mui/icons-material/VpnKey'
import { CenterLoading, SectionTitle } from '../components'
import { SafeMarkdown } from '../components/AnnouncementDialog'
import { useToast } from '../toast'

interface ContentBlock {
  key: string
  title: string
  content: string
  format: 'markdown' | 'text'
  enabled: boolean
  sort: number
  created_at?: number
  updated_at?: number
}

interface StatsSnapshot {
  generated_at?: number
  online?: {
    active_2m?: number
    active_5m?: number
    active_30m?: number
    guest_sessions_30m?: number
    logged_sessions_30m?: number
    logged_accounts_30m?: number
  }
  requests?: {
    total?: number
    errors?: number
    rps_10s?: number
    rps_60s?: number
    avg_ms?: number
    p95_ms?: number
    groups?: Array<{ group?: string; requests?: number; errors?: number; avg_ms?: number }>
  }
  process?: { rss_bytes?: number; cpu_percent?: number; downloads?: number }
  cache?: {
    upstream_api?: { entries?: number; bytes?: number; hits?: number; upstream_misses?: number; swr_hits?: number; singleflight_hits?: number }
    packed_responses?: { entries?: number; bytes?: number; hits?: number; misses?: number }
    images?: {
      raw_entries?: number
      raw_bytes?: number
      raw_hits?: number
      raw_misses?: number
      processed_entries?: number
      processed_bytes?: number
      processed_hits?: number
      processed_misses?: number
    }
  }
  top_works?: Array<{
    key?: string
    source?: string
    id?: string
    title?: string
    detail_24h?: number
    read_24h?: number
    download_24h?: number
    total_24h?: number
    detail_total?: number
    read_total?: number
    download_total?: number
  }>
  top_searches?: Array<{ key?: string; count?: number }>
}

interface Envelope<T> {
  st?: number
  msg?: string
  data?: T
}

const PROTECTED_KEYS = new Set(['announcement', 'about', 'official_copy'])

async function swRequest<T>(path: string, init: RequestInit = {}, csrf = ''): Promise<T> {
  const headers = new Headers(init.headers)
  headers.set('content-type', 'application/json')
  if (csrf) headers.set('x-admin-csrf', csrf)
  const res = await fetch('/api/sliverwhale' + path, {
    credentials: 'same-origin',
    ...init,
    headers,
  })
  if (res.status === 404) throw new Error('unauthorized')
  const body = (await res.json().catch(() => ({}))) as Envelope<T>
  if (!res.ok || body.st !== 1001) throw new Error(body.msg || `请求失败（HTTP ${res.status}）`)
  return body.data as T
}

function fmtTime(sec?: number): string {
  if (!sec) return '尚未更新'
  return new Date(sec < 1_000_000_000_000 ? sec * 1000 : sec).toLocaleString()
}

function fmtNum(v?: number, digits = 0): string {
  return (v ?? 0).toLocaleString(undefined, { maximumFractionDigits: digits })
}

function fmtBytes(v?: number): string {
  const n = v ?? 0
  if (n >= 1024 ** 3) return `${(n / 1024 ** 3).toFixed(2)} GB`
  if (n >= 1024 ** 2) return `${(n / 1024 ** 2).toFixed(1)} MB`
  return `${(n / 1024).toFixed(0)} KB`
}

function hitRate(x?: { hits?: number; misses?: number }): number {
  const total = (x?.hits ?? 0) + (x?.misses ?? 0)
  return total ? ((x?.hits ?? 0) * 100) / total : 0
}

function blockIcon(key: string) {
  if (key === 'announcement') return <CampaignOutlinedIcon color="primary" />
  if (key === 'about' || key === 'official_copy') return <InfoOutlinedIcon color="primary" />
  return <ArticleOutlinedIcon color="primary" />
}

export default function Sliverwhale() {
  const { toast } = useToast()
  const csrfRef = useRef('')
  const [stage, setStage] = useState<'loading' | 'login' | 'ready'>('loading')
  const [token, setToken] = useState('')
  const [blocks, setBlocks] = useState<ContentBlock[]>([])
  const [stats, setStats] = useState<StatsSnapshot | null>(null)
  const [statsEnabled, setStatsEnabled] = useState(true)
  const [drafts, setDrafts] = useState<Record<string, ContentBlock>>({})
  const [newKey, setNewKey] = useState('')
  const [newTitle, setNewTitle] = useState('')
  const [busy, setBusy] = useState(false)

  const applyBlocks = (items: ContentBlock[]) => {
    const sorted = [...items].sort((a, b) => a.sort - b.sort || a.key.localeCompare(b.key))
    setBlocks(sorted)
    setDrafts(Object.fromEntries(sorted.map((b) => [b.key, { ...b }])))
  }

  const failAuth = () => {
    csrfRef.current = ''
    setStage('login')
  }

  const loadStats = async () => {
    const data = await swRequest<{ stats: StatsSnapshot; csrf?: string }>('/stats')
    if (data.csrf) csrfRef.current = data.csrf
    setStats(data.stats || null)
  }

  const load = async () => {
    const data = await swRequest<{ blocks: ContentBlock[]; csrf?: string; stats_enabled?: boolean }>('/content')
    if (data.csrf) csrfRef.current = data.csrf
    setStatsEnabled(data.stats_enabled !== false)
    applyBlocks(data.blocks || [])
    setStage('ready')
    if (data.stats_enabled !== false) await loadStats().catch(() => undefined)
  }

  useEffect(() => {
    document.title = '内容运营 · JM-Aura'
    load().catch(() => setStage('login'))
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [])

  useEffect(() => {
    if (stage !== 'ready' || !statsEnabled) return undefined
    const timer = window.setInterval(() => {
      loadStats().catch((e) => {
        if (e instanceof Error && e.message === 'unauthorized') failAuth()
      })
    }, 10_000)
    return () => window.clearInterval(timer)
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [stage, statsEnabled])

  const login = async () => {
    if (!token.trim() || busy) return
    setBusy(true)
    try {
      const data = await swRequest<{ csrf?: string }>('/session', {
        method: 'POST',
        body: JSON.stringify({ token: token.trim() }),
      })
      csrfRef.current = data.csrf || ''
      setToken('')
      await load()
      toast('已进入内容运营后台')
    } catch {
      toast('登录失败：令牌错误、后台未启用或请求已被限速', 'error')
    } finally {
      setBusy(false)
    }
  }

  const logout = async () => {
    setBusy(true)
    try {
      await swRequest('/session', { method: 'DELETE' })
    } catch {
      /* 退出失败也清掉本地状态 */
    }
    csrfRef.current = ''
    setBlocks([])
    setStats(null)
    setStatsEnabled(true)
    setDrafts({})
    setStage('login')
    setBusy(false)
    toast('已退出管理会话', 'info')
  }

  const updateDraft = (key: string, patch: Partial<ContentBlock>) => {
    setDrafts((d) => ({ ...d, [key]: { ...d[key], ...patch } }))
  }

  const save = async (key: string) => {
    const block = drafts[key]
    if (!block || busy) return
    setBusy(true)
    try {
      const saved = await swRequest<ContentBlock>(
        '/content',
        { method: 'POST', body: JSON.stringify(block) },
        csrfRef.current,
      )
      setDrafts((d) => ({ ...d, [key]: { ...saved } }))
      setBlocks((items) => items.map((x) => (x.key === key ? saved : x)))
      toast(`已保存「${saved.title || saved.key}」`)
    } catch (e) {
      if (e instanceof Error && e.message === 'unauthorized') failAuth()
      else toast(e instanceof Error ? e.message : '保存失败', 'error')
    } finally {
      setBusy(false)
    }
  }

  const createBlock = async () => {
    const key = newKey.trim()
    const title = newTitle.trim()
    if (!key || !title || busy) return
    setBusy(true)
    try {
      const created = await swRequest<ContentBlock>(
        '/content',
        {
          method: 'POST',
          body: JSON.stringify({ key, title, content: '', format: 'markdown', enabled: false, sort: 100 }),
        },
        csrfRef.current,
      )
      applyBlocks([...blocks.filter((b) => b.key !== created.key), created])
      setNewKey('')
      setNewTitle('')
      toast('新板块已创建，保存内容并启用后才会公开')
    } catch (e) {
      if (e instanceof Error && e.message === 'unauthorized') failAuth()
      else toast(e instanceof Error ? e.message : '创建失败', 'error')
    } finally {
      setBusy(false)
    }
  }

  const removeBlock = async (key: string) => {
    if (!window.confirm(`确定删除板块「${key}」？此操作不可撤销。`)) return
    setBusy(true)
    try {
      await swRequest(`/content/${encodeURIComponent(key)}`, { method: 'DELETE' }, csrfRef.current)
      setBlocks((items) => items.filter((x) => x.key !== key))
      setDrafts((d) => {
        const next = { ...d }
        delete next[key]
        return next
      })
      toast('板块已删除', 'info')
    } catch (e) {
      if (e instanceof Error && e.message === 'unauthorized') failAuth()
      else toast(e instanceof Error ? e.message : '删除失败', 'error')
    } finally {
      setBusy(false)
    }
  }

  const enabledCount = useMemo(() => blocks.filter((b) => b.enabled).length, [blocks])

  if (stage === 'loading') return <CenterLoading label="正在检查管理会话…" />

  if (stage === 'login') {
    return (
      <Box sx={{ maxWidth: 520, mx: 'auto', pt: { xs: 2, md: 6 } }}>
        <Card sx={{ borderRadius: 4 }}>
          <CardContent sx={{ p: { xs: 2.5, sm: 4 } }}>
            <Stack spacing={2.5} component="form" onSubmit={(e) => { e.preventDefault(); void login() }}>
              <Box sx={{ textAlign: 'center' }}>
                <Box sx={{ display: 'inline-grid', placeItems: 'center', width: 64, height: 64, borderRadius: 4, bgcolor: 'aura.secondaryContainer', color: 'aura.onSecondaryContainer', mb: 1.5 }}>
                  <SecurityIcon sx={{ fontSize: 34 }} />
                </Box>
                <Typography variant="h5" fontWeight={700}>内容运营</Typography>
                <Typography variant="body2" color="text.secondary" sx={{ mt: 0.75 }}>
                  使用独立管理令牌进入；不会使用或覆盖漫画站账号。
                </Typography>
              </Box>
              <TextField
                label="管理令牌"
                type="password"
                value={token}
                autoComplete="current-password"
                onChange={(e) => setToken(e.target.value)}
                fullWidth
                autoFocus
              />
              <Button type="submit" variant="contained" size="large" disabled={busy || !token.trim()} startIcon={<VpnKeyIcon />}>
                进入后台
              </Button>
              <Alert severity="info" variant="outlined">
                会话仅保存在服务器内存中，12 小时过期；令牌不会被写入浏览器存储。
              </Alert>
            </Stack>
          </CardContent>
        </Card>
      </Box>
    )
  }

  return (
    <Stack spacing={2.5} sx={{ maxWidth: 1080, mx: 'auto' }}>
      <SectionTitle
        action={
          <Stack direction="row" spacing={1} alignItems="center">
            <Chip size="small" color={enabledCount ? 'primary' : 'default'} label={`${enabledCount}/${blocks.length} 已启用`} />
            <Button variant="outlined" color="inherit" startIcon={<LogoutIcon />} onClick={() => void logout()} disabled={busy}>
              退出
            </Button>
          </Stack>
        }
      >
        <SecurityIcon sx={{ color: 'primary.main' }} /> 内容运营
      </SectionTitle>
      <Typography variant="body2" color="text.secondary" sx={{ mt: -1 }}>
        管理公告、关于页正文、官语及未来扩展板块。公开接口只返回已启用内容；所有写操作都经过独立会话与 CSRF 校验。
      </Typography>

      {statsEnabled && <Dashboard stats={stats} />}

      <Card sx={{ borderRadius: 3 }}>
        <CardContent>
          <SectionTitle>
            <AddCircleOutlineIcon /> 新增板块
          </SectionTitle>
          <Stack direction={{ xs: 'column', md: 'row' }} spacing={1.5} alignItems={{ md: 'flex-end' }}>
            <TextField
              label="Key"
              size="small"
              value={newKey}
              onChange={(e) => setNewKey(e.target.value)}
              placeholder="notice_bar"
              helperText="2-32 位英文、数字、_ 或 -"
              sx={{ flex: 1 }}
            />
            <TextField
              label="标题"
              size="small"
              value={newTitle}
              onChange={(e) => setNewTitle(e.target.value)}
              placeholder="新板块"
              sx={{ flex: 1 }}
            />
            <Button variant="contained" onClick={() => void createBlock()} disabled={busy || !newKey.trim() || !newTitle.trim()}>
              创建
            </Button>
          </Stack>
        </CardContent>
      </Card>

      {blocks.map((base) => {
        const b = drafts[base.key] || base
        const protectedKey = PROTECTED_KEYS.has(b.key)
        return (
          <Card key={b.key} sx={{ borderRadius: 3 }}>
            <CardContent>
              <Stack spacing={2}>
                <Stack direction={{ xs: 'column', sm: 'row' }} justifyContent="space-between" spacing={1.5}>
                  <Box>
                    <Typography variant="h6" sx={{ display: 'flex', alignItems: 'center', gap: 1 }}>
                      {blockIcon(b.key)} {b.title || b.key}
                    </Typography>
                    <Typography variant="caption" color="text.secondary">
                      {b.key} · 更新于 {fmtTime(b.updated_at)} · {b.content.length} 字
                    </Typography>
                  </Box>
                  <Chip size="small" color={b.enabled ? 'success' : 'default'} label={b.enabled ? '已启用' : '已停用'} />
                </Stack>
                <Divider />
                <TextField label="标题" size="small" value={b.title} onChange={(e) => updateDraft(b.key, { title: e.target.value })} />
                <TextField
                  label="内容"
                  value={b.content}
                  onChange={(e) => updateDraft(b.key, { content: e.target.value })}
                  multiline
                  minRows={7}
                  maxRows={18}
                  fullWidth
                  helperText="支持自写 Markdown 与少量白名单 HTML；脚本、事件和危险 URL 会在前端渲染时被剥离。"
                />
                {b.format === 'markdown' && b.content.trim() && (
                  <Paper variant="outlined" sx={{ p: 2, borderRadius: 2, bgcolor: 'aura.surfaceContainerLow' }}>
                    <Typography variant="caption" color="text.secondary">安全渲染预览</Typography>
                    <Box sx={{ mt: 1, '& img': { maxWidth: '100%' }, '& p': { lineHeight: 1.8 } }}>
                      <SafeMarkdown content={b.content} />
                    </Box>
                  </Paper>
                )}
                <Stack direction={{ xs: 'column', md: 'row' }} spacing={1.5} alignItems={{ md: 'center' }}>
                  <TextField
                    select
                    label="格式"
                    size="small"
                    value={b.format}
                    onChange={(e) => updateDraft(b.key, { format: e.target.value as ContentBlock['format'] })}
                    sx={{ minWidth: 190 }}
                  >
                    <MenuItem value="markdown">Markdown / 白名单 HTML</MenuItem>
                    <MenuItem value="text">纯文本</MenuItem>
                  </TextField>
                  <TextField
                    label="排序"
                    type="number"
                    size="small"
                    value={b.sort}
                    onChange={(e) => updateDraft(b.key, { sort: Number(e.target.value) })}
                    sx={{ width: 130 }}
                  />
                  <FormControlLabel
                    control={<Switch checked={b.enabled} onChange={(e) => updateDraft(b.key, { enabled: e.target.checked })} />}
                    label="公开启用"
                  />
                  <Box sx={{ flexGrow: 1 }} />
                  <Button
                    color="error"
                    variant="outlined"
                    startIcon={<DeleteOutlineIcon />}
                    disabled={busy || protectedKey}
                    onClick={() => void removeBlock(b.key)}
                  >
                    删除
                  </Button>
                  <Button variant="contained" startIcon={<SaveOutlinedIcon />} disabled={busy} onClick={() => void save(b.key)}>
                    保存
                  </Button>
                </Stack>
                {protectedKey && (
                  <Typography variant="caption" color="text.secondary">
                    内置板块不能删除；不想展示时请关闭「公开启用」。
                  </Typography>
                )}
              </Stack>
            </CardContent>
          </Card>
        )
      })}
    </Stack>
  )
}

function MetricCard({ icon, label, value, hint }: { icon: ReactNode; label: string; value: string; hint: string }) {
  return (
    <Card sx={{ borderRadius: 3, height: '100%' }}>
      <CardContent sx={{ p: 2 }}>
        <Stack direction="row" spacing={1.25} alignItems="center">
          <Box sx={{ display: 'grid', placeItems: 'center', width: 42, height: 42, borderRadius: 2, bgcolor: 'aura.secondaryContainer', color: 'aura.onSecondaryContainer', flexShrink: 0 }}>
            {icon}
          </Box>
          <Box sx={{ minWidth: 0 }}>
            <Typography variant="caption" color="text.secondary">{label}</Typography>
            <Typography variant="h6" fontWeight={800} noWrap>{value}</Typography>
            <Typography variant="caption" color="text.secondary" noWrap>{hint}</Typography>
          </Box>
        </Stack>
      </CardContent>
    </Card>
  )
}

function Dashboard({ stats }: { stats: StatsSnapshot | null }) {
  if (!stats) {
    return (
      <Card sx={{ borderRadius: 3 }}>
        <CardContent>
          <SectionTitle><DashboardOutlinedIcon /> 仪表盘</SectionTitle>
          <Typography variant="body2" color="text.secondary">正在加载低开销运行统计…</Typography>
          <LinearProgress sx={{ mt: 2, borderRadius: 1 }} />
        </CardContent>
      </Card>
    )
  }
  const online = stats.online || {}
  const req = stats.requests || {}
  const proc = stats.process || {}
  const cache = stats.cache || {}
  const images = cache.images || {}
  const packedHit = hitRate(cache.packed_responses)
  const upstreamHit = hitRate({ hits: cache.upstream_api?.hits, misses: cache.upstream_api?.upstream_misses })
  const rawImgHit = hitRate({ hits: images.raw_hits, misses: images.raw_misses })
  const outImgHit = hitRate({ hits: images.processed_hits, misses: images.processed_misses })
  const works = stats.top_works || []
  const maxWork = Math.max(1, ...works.slice(0, 8).map((x) => x.total_24h || 0))
  const groups = (req.groups || []).slice(0, 6)
  const searches = stats.top_searches || []

  return (
    <Card sx={{ borderRadius: 3 }}>
      <CardContent>
        <Stack spacing={2}>
          <SectionTitle action={<Typography variant="caption" color="text.secondary">更新于 {fmtTime(stats.generated_at)}</Typography>}>
            <DashboardOutlinedIcon /> 仪表盘
          </SectionTitle>
          <Box sx={{ display: 'grid', gridTemplateColumns: { xs: '1fr', sm: 'repeat(2, 1fr)', lg: 'repeat(4, 1fr)' }, gap: 1.5 }}>
            <MetricCard icon={<PeopleOutlineIcon />} label="活跃会话" value={fmtNum(online.active_2m)} hint={`5分钟 ${fmtNum(online.active_5m)} · 30分钟 ${fmtNum(online.active_30m)}`} />
            <MetricCard icon={<SpeedOutlinedIcon />} label="请求速度" value={`${fmtNum(req.rps_10s, 1)}/s`} hint={`60秒均值 ${fmtNum(req.rps_60s, 1)}/s · p95 ${fmtNum(req.p95_ms)}ms`} />
            <MetricCard icon={<MemoryOutlinedIcon />} label="进程资源" value={fmtBytes(proc.rss_bytes)} hint={`CPU ${fmtNum(proc.cpu_percent, 1)}% · 下载任务 ${fmtNum(proc.downloads)}`} />
            <MetricCard icon={<VisibilityOutlinedIcon />} label="账号构成" value={fmtNum(online.logged_accounts_30m)} hint={`登录会话 ${fmtNum(online.logged_sessions_30m)} · 游客 ${fmtNum(online.guest_sessions_30m)}`} />
          </Box>

          <Box sx={{ display: 'grid', gridTemplateColumns: { xs: '1fr', md: '1.3fr 1fr' }, gap: 1.5 }}>
            <Paper variant="outlined" sx={{ p: 2, borderRadius: 2 }}>
              <Typography variant="subtitle1" fontWeight={700} sx={{ display: 'flex', gap: 1, alignItems: 'center' }}>
                <TrendingUpOutlinedIcon color="primary" /> 24小时热门作品
              </Typography>
              {works.length === 0 ? (
                <Typography variant="body2" color="text.secondary" sx={{ mt: 1.5 }}>还没有聚合数据；统计从现在开始累积。</Typography>
              ) : (
                <Stack spacing={1.25} sx={{ mt: 1.5 }}>
                  {works.slice(0, 8).map((w) => (
                    <Box key={w.key}>
                      <Stack direction="row" spacing={1} alignItems="baseline" justifyContent="space-between">
                        <Typography variant="body2" fontWeight={600} noWrap sx={{ maxWidth: '78%' }}>
                          {w.title || w.id} <Typography component="span" variant="caption" color="text.secondary">{w.source} #{w.id}</Typography>
                        </Typography>
                        <Typography variant="body2" fontWeight={800}>{fmtNum(w.total_24h)}</Typography>
                      </Stack>
                      <LinearProgress variant="determinate" value={((w.total_24h || 0) * 100) / maxWork} sx={{ height: 6, borderRadius: 3, mt: 0.5 }} />
                      <Typography variant="caption" color="text.secondary">
                        详情 {fmtNum(w.detail_24h)} · 阅读 {fmtNum(w.read_24h)} · 下载 {fmtNum(w.download_24h)} · 累计 {fmtNum((w.detail_total || 0) + (w.read_total || 0) + (w.download_total || 0))}
                      </Typography>
                    </Box>
                  ))}
                </Stack>
              )}
            </Paper>

            <Stack spacing={1.5}>
              <Paper variant="outlined" sx={{ p: 2, borderRadius: 2 }}>
                <Typography variant="subtitle1" fontWeight={700} sx={{ display: 'flex', gap: 1, alignItems: 'center' }}>
                  <DownloadOutlinedIcon color="primary" /> 缓存与请求健康
                </Typography>
                <Stack spacing={1} sx={{ mt: 1 }}>
                  {[
                    ['预压缩响应', packedHit, fmtBytes(cache.packed_responses?.bytes)],
                    ['上游 API', upstreamHit, fmtBytes(cache.upstream_api?.bytes)],
                    ['原图缓存', rawImgHit, fmtBytes(images.raw_bytes)],
                    ['处理后图片', outImgHit, fmtBytes(images.processed_bytes)],
                  ].map(([label, rate, size]) => (
                    <Box key={String(label)}>
                      <Stack direction="row" justifyContent="space-between"><Typography variant="caption">{label}</Typography><Typography variant="caption">{fmtNum(Number(rate), 1)}% · {size}</Typography></Stack>
                      <LinearProgress variant="determinate" value={Number(rate) || 0} sx={{ height: 5, borderRadius: 3 }} />
                    </Box>
                  ))}
                  <Typography variant="caption" color="text.secondary">
                    总请求 {fmtNum(req.total)} · 5xx {fmtNum(req.errors)} · 平均 {fmtNum(req.avg_ms)}ms
                  </Typography>
                </Stack>
              </Paper>

              <Paper variant="outlined" sx={{ p: 2, borderRadius: 2 }}>
                <Typography variant="subtitle1" fontWeight={700} sx={{ display: 'flex', gap: 1, alignItems: 'center' }}>
                  <SearchOutlinedIcon color="primary" /> 热门搜索与入口
                </Typography>
                <Stack direction="row" spacing={0.75} useFlexGap flexWrap="wrap" sx={{ mt: 1 }}>
                  {searches.slice(0, 8).map((x) => <Chip key={x.key} size="small" label={`${(x.key || '').replace(/^[^:]+:/, '')} ×${fmtNum(x.count)}`} />)}
                  {searches.length === 0 && <Typography variant="caption" color="text.secondary">暂无搜索统计</Typography>}
                </Stack>
                <Divider sx={{ my: 1.25 }} />
                <Stack spacing={0.5}>
                  {groups.map((g) => (
                    <Stack key={g.group} direction="row" justifyContent="space-between">
                      <Typography variant="caption" color="text.secondary">{g.group}</Typography>
                      <Typography variant="caption">{fmtNum(g.requests)} 次 · {fmtNum(g.avg_ms)}ms</Typography>
                    </Stack>
                  ))}
                </Stack>
              </Paper>
            </Stack>
          </Box>
        </Stack>
      </CardContent>
    </Card>
  )
}
