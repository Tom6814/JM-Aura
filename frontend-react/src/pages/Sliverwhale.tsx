import { useEffect, useRef, useState, type ReactNode } from 'react'
import Alert from '@mui/material/Alert'
import Box from '@mui/material/Box'
import Button from '@mui/material/Button'
import ButtonBase from '@mui/material/ButtonBase'
import Card from '@mui/material/Card'
import CardContent from '@mui/material/CardContent'
import Chip from '@mui/material/Chip'
import Divider from '@mui/material/Divider'
import FormControlLabel from '@mui/material/FormControlLabel'
import LinearProgress from '@mui/material/LinearProgress'
import Paper from '@mui/material/Paper'
import Stack from '@mui/material/Stack'
import Switch from '@mui/material/Switch'
import TextField from '@mui/material/TextField'
import Typography from '@mui/material/Typography'
import ArticleOutlinedIcon from '@mui/icons-material/ArticleOutlined'
import CampaignOutlinedIcon from '@mui/icons-material/CampaignOutlined'
import DashboardOutlinedIcon from '@mui/icons-material/DashboardOutlined'
import DownloadOutlinedIcon from '@mui/icons-material/DownloadOutlined'
import InfoOutlinedIcon from '@mui/icons-material/InfoOutlined'
import LogoutIcon from '@mui/icons-material/Logout'
import MemoryOutlinedIcon from '@mui/icons-material/MemoryOutlined'
import NewReleasesIcon from '@mui/icons-material/NewReleases'
import PeopleOutlineIcon from '@mui/icons-material/PeopleOutline'
import SaveOutlinedIcon from '@mui/icons-material/SaveOutlined'
import SearchOutlinedIcon from '@mui/icons-material/SearchOutlined'
import SecurityIcon from '@mui/icons-material/Security'
import SmartToyIcon from '@mui/icons-material/SmartToy'
import SpeedOutlinedIcon from '@mui/icons-material/SpeedOutlined'
import TrendingUpOutlinedIcon from '@mui/icons-material/TrendingUpOutlined'
import VpnKeyIcon from '@mui/icons-material/VpnKey'
import { parseChangelog, serializeChangelog, type ChangelogEntry } from '../changelog'
import { CenterLoading, SectionTitle } from '../components'
import { PollsAdmin } from '../components/PollsAdmin'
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

interface CountRow {
  key?: string
  count?: number
}

interface WorkRow {
  key?: string
  source?: string
  kind?: 'comic' | 'novel' | string
  id?: string
  title?: string
  detail_24h?: number
  read_24h?: number
  download_24h?: number
  total_24h?: number
  detail_total?: number
  read_total?: number
  download_total?: number
}

interface DownloadRow {
  task_id?: string
  kind?: string
  source?: string
  work_id?: string
  title?: string
  status?: string
  stage?: string
  message?: string
  percent?: number
  total?: number
  done?: number
  failed?: number
  owner?: string
  created_at?: number
}

interface OnlineUser {
  id?: string
  name?: string
  type?: 'guest' | 'account' | string
  last_seen?: number
  active_seconds?: number
  created_at?: number
  is_admin?: boolean
  afdian?: {
    bound?: boolean
    bound_at?: number
    amount?: string
    order_masked?: string
  }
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
    series_start?: number
    series?: number[]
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
  mcp?: {
    total?: number
    errors?: number
    methods?: CountRow[]
    tools?: CountRow[]
    authenticated?: number
    guest?: number
  }
  downloads?: {
    active?: number
    queued?: number
    running?: number
    comic_active?: number
    novel_active?: number
    items?: DownloadRow[]
  }
  users?: {
    registered_total?: number
    admin_total?: number
    afdian_bound_total?: number
    online?: OnlineUser[]
  }
  top_works?: WorkRow[]
  top_searches?: CountRow[]
}

interface Envelope<T> {
  st?: number
  msg?: string
  data?: T
}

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

function sourceChip(source?: string): { label: string; color: 'primary' | 'secondary' | 'warning' } {
  if (source === 'copy') return { label: '拷贝', color: 'warning' }
  if (source === 'bika') return { label: '哔咔', color: 'secondary' }
  return { label: 'JM', color: 'primary' }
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

function fmtAgo(sec?: number): string {
  const n = sec ?? 0
  if (n < 60) return `${n} 秒前`
  if (n < 3600) return `${Math.floor(n / 60)} 分钟前`
  return `${Math.floor(n / 3600)} 小时前`
}

function hitRate(x?: { hits?: number; misses?: number }): number {
  const total = (x?.hits ?? 0) + (x?.misses ?? 0)
  return total ? ((x?.hits ?? 0) * 100) / total : 0
}

function blockIcon(key: string) {
  if (key === 'announcement') return <CampaignOutlinedIcon color="primary" />
  if (key === 'about') return <InfoOutlinedIcon color="primary" />
  if (key === 'changelog') return <NewReleasesIcon color="primary" />
  return <ArticleOutlinedIcon color="primary" />
}

function Metric({ icon, label, value, hint }: { icon: ReactNode; label: string; value: string; hint?: string }) {
  return (
    <Card sx={{ borderRadius: 4, height: '100%' }}>
      <CardContent sx={{ p: 2.25 }}>
        <Stack direction="row" spacing={1.25} alignItems="center" sx={{ mb: 1 }}>
          {icon}
          <Typography variant="body2" color="text.secondary">{label}</Typography>
        </Stack>
        <Typography variant="h5" sx={{ fontWeight: 800, letterSpacing: '-0.02em' }}>{value}</Typography>
        {hint && <Typography variant="caption" color="text.secondary">{hint}</Typography>}
      </CardContent>
    </Card>
  )
}

function Panel({ icon, title, action, children }: { icon: ReactNode; title: string; action?: ReactNode; children: ReactNode }) {
  return (
    <Card sx={{ borderRadius: 4 }}>
      <CardContent sx={{ p: { xs: 2, md: 2.5 } }}>
        <Stack direction="row" spacing={1.25} alignItems="center" sx={{ mb: 1.5 }}>
          {icon}
          <Typography variant="h6" sx={{ fontWeight: 700, flex: 1 }}>{title}</Typography>
          {action}
        </Stack>
        {children}
      </CardContent>
    </Card>
  )
}

function ScrollBox({ children, maxHeight = 360 }: { children: ReactNode; maxHeight?: number }) {
  return (
    <Box
      sx={{
        maxHeight,
        overflowY: 'auto',
        pr: 0.5,
        scrollbarWidth: 'thin',
        '&::-webkit-scrollbar': { width: 8 },
        '&::-webkit-scrollbar-thumb': { bgcolor: 'action.selected', borderRadius: 4 },
      }}
    >
      {children}
    </Box>
  )
}

function MiniBars({ values, height = 52 }: { values: number[]; height?: number }) {
  const max = Math.max(1, ...values)
  return (
    <Box sx={{ display: 'flex', alignItems: 'end', gap: 0.35, height, mt: 1 }} aria-label="最近 60 秒请求柱状图">
      {values.map((v, i) => (
        <Box
          key={i}
          sx={{
            flex: 1,
            minWidth: 2,
            height: `${Math.max(4, (v / max) * 100)}%`,
            borderRadius: 0.6,
            bgcolor: v ? 'primary.main' : 'action.hover',
            opacity: v ? 0.45 + (v / max) * 0.55 : 0.5,
          }}
        />
      ))}
    </Box>
  )
}

function RankRows({ rows, empty, renderMeta }: { rows: CountRow[]; empty: string; renderMeta?: (row: CountRow) => string }) {
  const max = Math.max(1, ...rows.map((x) => x.count ?? 0))
  if (!rows.length) return <Typography variant="body2" color="text.secondary">{empty}</Typography>
  return (
    <ScrollBox maxHeight={300}>
      <Stack spacing={1}>
        {rows.slice(0, 8).map((row) => (
          <Box key={row.key}>
            <Stack direction="row" spacing={1} alignItems="center">
              <Typography variant="body2" noWrap sx={{ flex: 1, minWidth: 0 }}>{row.key}</Typography>
              {renderMeta && <Typography variant="caption" color="text.secondary">{renderMeta(row)}</Typography>}
              <Chip size="small" label={fmtNum(row.count)} variant="outlined" />
            </Stack>
            <LinearProgress variant="determinate" value={((row.count ?? 0) / max) * 100} sx={{ mt: 0.5, height: 5, borderRadius: 3 }} />
          </Box>
        ))}
      </Stack>
    </ScrollBox>
  )
}

function WorkList({ title, rows }: { title: string; rows: WorkRow[] }) {
  const max = Math.max(1, ...rows.map((x) => x.total_24h ?? 0))
  return (
    <Box>
      <Typography variant="subtitle2" sx={{ mb: 1, fontWeight: 700 }}>{title}</Typography>
      {!rows.length ? (
        <Typography variant="body2" color="text.secondary">暂无 24 小时数据</Typography>
      ) : (
        <ScrollBox maxHeight={320}>
          <Stack spacing={1.1}>
            {rows.slice(0, 8).map((w) => (
              <Box key={w.key}>
                <Stack direction="row" spacing={0.75} alignItems="center">
                  <Chip size="small" label={sourceChip(w.source).label} color={sourceChip(w.source).color} variant="outlined" />
                  <Typography variant="body2" noWrap sx={{ flex: 1, minWidth: 0 }}>{w.title || w.id}</Typography>
                  <Typography variant="caption" color="text.secondary">看 {fmtNum(w.read_24h)} · 下 {fmtNum(w.download_24h)}</Typography>
                  <Chip size="small" label={fmtNum(w.total_24h)} />
                </Stack>
                <LinearProgress variant="determinate" value={((w.total_24h ?? 0) / max) * 100} sx={{ mt: 0.45, height: 5, borderRadius: 3 }} />
              </Box>
            ))}
          </Stack>
        </ScrollBox>
      )}
    </Box>
  )
}

function ChangelogEditor({ value, onChange }: { value: string; onChange: (value: string) => void }) {
  const parsed = parseChangelog(value)
  const entries: ChangelogEntry[] = parsed.length ? parsed : [{ title: '', body: '' }]
  const commit = (next: ChangelogEntry[]) => onChange(serializeChangelog(next))
  const patch = (index: number, part: Partial<ChangelogEntry>) => {
    commit(entries.map((entry, i) => (i === index ? { ...entry, ...part } : entry)))
  }
  const add = () => {
    const day = new Date().toISOString().slice(0, 10)
    commit([{ title: `${day} 更新`, body: '' }, ...entries])
  }
  return (
    <Stack spacing={1.25}>
      <ScrollBox maxHeight={560}>
        <Stack spacing={1.25}>
          {entries.map((entry, index) => (
            <Paper key={index} variant="outlined" sx={{ p: 1.25, borderRadius: 3 }}>
              <Stack direction="row" spacing={1} alignItems="center" sx={{ mb: 1 }}>
                <Typography variant="subtitle2" sx={{ flex: 1, fontWeight: 700 }}>第 {index + 1} 条</Typography>
                <Button size="small" color="error" variant="text" onClick={() => commit(entries.filter((_, i) => i !== index))}>
                  删除
                </Button>
              </Stack>
              <TextField
                label="条目标题"
                size="small"
                fullWidth
                value={entry.title}
                inputProps={{ maxLength: 80 }}
                onChange={(e) => patch(index, { title: e.target.value })}
                sx={{ mb: 1 }}
              />
              <TextField
                label="条目内容（支持安全 Markdown）"
                fullWidth
                multiline
                minRows={4}
                maxRows={10}
                value={entry.body}
                onChange={(e) => patch(index, { body: e.target.value })}
              />
            </Paper>
          ))}
        </Stack>
      </ScrollBox>
      <Stack direction="row" spacing={1} alignItems="center">
        <Button variant="outlined" size="small" onClick={add} sx={{ borderRadius: 999 }}>新增一条到顶部</Button>
        <Typography variant="caption" color="text.secondary">公开页会把每一条单独渲染成一张卡片。</Typography>
      </Stack>
    </Stack>
  )
}

function DownloadsPanel({ data }: { data?: StatsSnapshot['downloads'] }) {
  const items = data?.items ?? []
  return (
    <Panel icon={<DownloadOutlinedIcon color="primary" />} title="下载任务" action={<Chip size="small" label={`漫画 ${fmtNum(data?.comic_active)} / 小说 ${fmtNum(data?.novel_active)}`} variant="outlined" />}>
      <Box sx={{ display: 'grid', gridTemplateColumns: { xs: 'repeat(3,1fr)' }, gap: 1, mb: 1.5 }}>
        <Paper variant="outlined" sx={{ p: 1.25, borderRadius: 3 }}><Typography variant="caption" color="text.secondary">进行中</Typography><Typography variant="h6" fontWeight={800}>{fmtNum(data?.running)}</Typography></Paper>
        <Paper variant="outlined" sx={{ p: 1.25, borderRadius: 3 }}><Typography variant="caption" color="text.secondary">排队中</Typography><Typography variant="h6" fontWeight={800}>{fmtNum(data?.queued)}</Typography></Paper>
        <Paper variant="outlined" sx={{ p: 1.25, borderRadius: 3 }}><Typography variant="caption" color="text.secondary">活动总数</Typography><Typography variant="h6" fontWeight={800}>{fmtNum(data?.active)}</Typography></Paper>
      </Box>
      {!items.length ? (
        <Typography variant="body2" color="text.secondary">当前没有进行或排队的下载任务。</Typography>
      ) : (
        <ScrollBox maxHeight={360}>
          <Stack spacing={1.2}>
            {items.map((t) => (
              <Paper key={t.task_id} variant="outlined" sx={{ p: 1.25, borderRadius: 3 }}>
                <Stack direction="row" spacing={0.75} alignItems="center" sx={{ mb: 0.5 }}>
                  <Chip size="small" label={t.kind === 'novel' ? '小说' : '漫画'} color={t.kind === 'novel' ? 'secondary' : 'primary'} variant="outlined" />
                  <Chip size="small" label={sourceChip(t.source).label} color={sourceChip(t.source).color} variant="outlined" />
                  <Typography variant="body2" noWrap sx={{ flex: 1, minWidth: 0, fontWeight: 600 }}>{t.title || t.work_id}</Typography>
                  <Typography variant="caption" color="text.secondary">{t.status}/{t.stage}</Typography>
                </Stack>
                <LinearProgress variant="determinate" value={Math.max(0, Math.min(100, t.percent ?? 0))} sx={{ height: 6, borderRadius: 3 }} />
                <Stack direction="row" spacing={1} sx={{ mt: 0.5 }}>
                  <Typography variant="caption" color="text.secondary" sx={{ flex: 1 }}>{fmtNum(t.done)}/{fmtNum(t.total)}{t.failed ? ` · 失败 ${fmtNum(t.failed)}` : ''}</Typography>
                  <Typography variant="caption" color="text.secondary">{t.owner || '未知用户'}</Typography>
                </Stack>
              </Paper>
            ))}
          </Stack>
        </ScrollBox>
      )}
    </Panel>
  )
}

function McpPanel({ mcp }: { mcp?: StatsSnapshot['mcp'] }) {
  const total = mcp?.total ?? 0
  const errors = mcp?.errors ?? 0
  const success = total ? ((total - errors) * 100) / total : 100
  return (
    <Panel icon={<SmartToyIcon color="primary" />} title="MCP 接口" action={<Chip size="small" label={`成功率 ${fmtNum(success, 1)}%`} color={errors ? 'warning' : 'success'} variant="outlined" />}>
      <Box sx={{ display: 'grid', gridTemplateColumns: 'repeat(2,1fr)', gap: 1, mb: 1.5 }}>
        <Paper variant="outlined" sx={{ p: 1.25, borderRadius: 3 }}><Typography variant="caption" color="text.secondary">调用总数</Typography><Typography variant="h6" fontWeight={800}>{fmtNum(total)}</Typography></Paper>
        <Paper variant="outlined" sx={{ p: 1.25, borderRadius: 3 }}><Typography variant="caption" color="text.secondary">错误数</Typography><Typography variant="h6" fontWeight={800}>{fmtNum(errors)}</Typography></Paper>
      </Box>
      <Typography variant="caption" color="text.secondary" sx={{ display: 'block', mb: 1.5 }}>登录调用 {fmtNum(mcp?.authenticated)} · 游客/未认证 {fmtNum(mcp?.guest)}</Typography>
      <Typography variant="subtitle2" sx={{ fontWeight: 700, mb: 1 }}>热门工具</Typography>
      <RankRows rows={mcp?.tools ?? []} empty="暂无 MCP 工具调用" />
      <Divider sx={{ my: 1.5 }} />
      <Typography variant="subtitle2" sx={{ fontWeight: 700, mb: 1 }}>方法分布</Typography>
      <Stack direction="row" spacing={0.75} useFlexGap flexWrap="wrap">
        {(mcp?.methods ?? []).slice(0, 8).map((x) => <Chip key={x.key} size="small" label={`${x.key} ${fmtNum(x.count)}`} variant="outlined" />)}
        {!(mcp?.methods ?? []).length && <Typography variant="body2" color="text.secondary">暂无数据</Typography>}
      </Stack>
    </Panel>
  )
}

function UsersPanel({ users }: { users?: StatsSnapshot['users'] }) {
  const [open, setOpen] = useState('')
  const rows = users?.online ?? []
  return (
    <Panel icon={<PeopleOutlineIcon color="primary" />} title="用户统计" action={<Chip size="small" label={`爱发电 ${fmtNum(users?.afdian_bound_total)}/${fmtNum(users?.registered_total)}`} variant="outlined" />}>
      <Box sx={{ display: 'grid', gridTemplateColumns: 'repeat(3,1fr)', gap: 1, mb: 1.5 }}>
        <Paper variant="outlined" sx={{ p: 1.25, borderRadius: 3 }}><Typography variant="caption" color="text.secondary">注册账号</Typography><Typography variant="h6" fontWeight={800}>{fmtNum(users?.registered_total)}</Typography></Paper>
        <Paper variant="outlined" sx={{ p: 1.25, borderRadius: 3 }}><Typography variant="caption" color="text.secondary">赞助激活</Typography><Typography variant="h6" fontWeight={800}>{fmtNum(users?.afdian_bound_total)}</Typography></Paper>
        <Paper variant="outlined" sx={{ p: 1.25, borderRadius: 3 }}><Typography variant="caption" color="text.secondary">管理员</Typography><Typography variant="h6" fontWeight={800}>{fmtNum(users?.admin_total)}</Typography></Paper>
      </Box>
      {!rows.length ? (
        <Typography variant="body2" color="text.secondary">最近 30 分钟暂无活跃用户。</Typography>
      ) : (
        <ScrollBox maxHeight={430}>
          <Stack spacing={0.75}>
            {rows.map((u) => {
              const expanded = open === u.id
              return (
                <Paper key={u.id} variant="outlined" sx={{ borderRadius: 3, overflow: 'hidden' }}>
                  <ButtonBase onClick={() => setOpen(expanded ? '' : (u.id || ''))} sx={{ width: '100%', p: 1.25, textAlign: 'left', alignItems: 'center' }}>
                    <Stack direction="row" spacing={0.75} alignItems="center" sx={{ width: '100%', minWidth: 0 }}>
                      <Chip size="small" label={u.type === 'guest' ? '游客' : '账号'} color={u.type === 'guest' ? 'default' : 'primary'} variant="outlined" />
                      <Typography variant="body2" noWrap sx={{ flex: 1, minWidth: 0, fontWeight: 600 }}>{u.name}</Typography>
                      <Typography variant="caption" color="text.secondary">{fmtAgo(u.active_seconds)}</Typography>
                    </Stack>
                  </ButtonBase>
                  {expanded && (
                    <Box sx={{ px: 1.25, pb: 1.25 }}>
                      <Divider sx={{ mb: 1 }} />
                      <Stack direction="row" spacing={0.75} useFlexGap flexWrap="wrap">
                        <Chip size="small" label={u.afdian?.bound ? '爱发电已激活' : '爱发电未激活'} color={u.afdian?.bound ? 'success' : 'default'} variant={u.afdian?.bound ? 'filled' : 'outlined'} />
                        {u.is_admin && <Chip size="small" color="secondary" label="管理员" />}
                        {u.created_at ? <Chip size="small" variant="outlined" label={`注册 ${fmtTime(u.created_at)}`} /> : null}
                        {u.afdian?.bound_at ? <Chip size="small" variant="outlined" label={`绑定 ${fmtTime(u.afdian.bound_at)}`} /> : null}
                        {u.afdian?.amount ? <Chip size="small" variant="outlined" label={`金额 ${u.afdian.amount}`} /> : null}
                        {u.afdian?.order_masked ? <Chip size="small" variant="outlined" label={`订单 ${u.afdian.order_masked}`} /> : null}
                      </Stack>
                    </Box>
                  )}
                </Paper>
              )
            })}
          </Stack>
        </ScrollBox>
      )}
    </Panel>
  )
}

function Dashboard({ stats }: { stats: StatsSnapshot | null }) {
  if (!stats) return <CenterLoading />
  const works = stats.top_works ?? []
  const comics = works.filter((x) => x.kind !== 'novel')
  const novels = works.filter((x) => x.kind === 'novel')
  const upstream = stats.cache?.upstream_api
  const upstreamTotal = (upstream?.hits ?? 0) + (upstream?.upstream_misses ?? 0) + (upstream?.swr_hits ?? 0) + (upstream?.singleflight_hits ?? 0)
  const upstreamHit = upstreamTotal ? (((upstream?.hits ?? 0) + (upstream?.swr_hits ?? 0) + (upstream?.singleflight_hits ?? 0)) * 100) / upstreamTotal : 0
  return (
    <Stack spacing={2.5} sx={{ mb: 3 }}>
      <Box sx={{ display: 'grid', gridTemplateColumns: { xs: '1fr 1fr', md: 'repeat(4,1fr)' }, gap: 1.5 }}>
        <Metric icon={<PeopleOutlineIcon color="primary" />} label="当前在线（2 分钟）" value={fmtNum(stats.online?.active_2m)} hint={`30 分钟 ${fmtNum(stats.online?.active_30m)} · 登录 ${fmtNum(stats.online?.logged_accounts_30m)}`} />
        <Metric icon={<SpeedOutlinedIcon color="primary" />} label="请求速率" value={`${fmtNum(stats.requests?.rps_60s, 1)}/s`} hint={`p95 ${fmtNum(stats.requests?.p95_ms)}ms · 错误 ${fmtNum(stats.requests?.errors)}`} />
        <Metric icon={<MemoryOutlinedIcon color="primary" />} label="内存 / CPU" value={fmtBytes(stats.process?.rss_bytes)} hint={`CPU ${fmtNum(stats.process?.cpu_percent, 1)}%`} />
        <Metric icon={<TrendingUpOutlinedIcon color="primary" />} label="上游缓存命中" value={`${fmtNum(upstreamHit, 1)}%`} hint={`单飞 ${fmtNum(upstream?.singleflight_hits)} · SWR ${fmtNum(upstream?.swr_hits)}`} />
      </Box>

      <Panel icon={<DashboardOutlinedIcon color="primary" />} title="请求趋势" action={<Typography variant="caption" color="text.secondary">60 秒</Typography>}>
        <MiniBars values={stats.requests?.series ?? []} />
      </Panel>

      <Box sx={{ display: 'grid', gridTemplateColumns: { xs: '1fr', lg: '1fr 1fr' }, gap: 2 }}>
        <DownloadsPanel data={stats.downloads} />
        <McpPanel mcp={stats.mcp} />
      </Box>

      <Box sx={{ display: 'grid', gridTemplateColumns: { xs: '1fr', lg: '1.2fr 1fr' }, gap: 2 }}>
        <Panel icon={<TrendingUpOutlinedIcon color="primary" />} title="24 小时热门作品">
          <Stack spacing={2}>
            <WorkList title="漫画（含哔咔/拷贝）" rows={comics} />
            <Divider />
            <WorkList title="小说" rows={novels} />
          </Stack>
        </Panel>
        <UsersPanel users={stats.users} />
      </Box>

      <Box sx={{ display: 'grid', gridTemplateColumns: { xs: '1fr', lg: '1fr 1fr' }, gap: 2 }}>
        <Panel icon={<MemoryOutlinedIcon color="primary" />} title="缓存与端点">
          <Stack spacing={1.2}>
            <Box>
              <Stack direction="row"><Typography variant="body2" sx={{ flex: 1 }}>响应包缓存</Typography><Typography variant="caption" color="text.secondary">{fmtBytes(stats.cache?.packed_responses?.bytes)} · {fmtNum(hitRate(stats.cache?.packed_responses), 1)}%</Typography></Stack>
              <LinearProgress variant="determinate" value={hitRate(stats.cache?.packed_responses)} sx={{ mt: 0.5, height: 5, borderRadius: 3 }} />
            </Box>
            <Box>
              <Stack direction="row"><Typography variant="body2" sx={{ flex: 1 }}>图片原图缓存</Typography><Typography variant="caption" color="text.secondary">{fmtBytes(stats.cache?.images?.raw_bytes)} · {fmtNum(hitRate({ hits: stats.cache?.images?.raw_hits, misses: stats.cache?.images?.raw_misses }), 1)}%</Typography></Stack>
              <LinearProgress variant="determinate" value={hitRate({ hits: stats.cache?.images?.raw_hits, misses: stats.cache?.images?.raw_misses })} sx={{ mt: 0.5, height: 5, borderRadius: 3 }} />
            </Box>
            <Divider />
            <Stack spacing={0.6}>
              {(stats.requests?.groups ?? []).slice(0, 7).map((g) => (
                <Stack key={g.group} direction="row" spacing={1}>
                  <Typography variant="caption" sx={{ width: 104, color: 'text.secondary' }}>{g.group}</Typography>
                  <Typography variant="caption" sx={{ flex: 1 }}>{fmtNum(g.requests)} 次</Typography>
                  <Typography variant="caption" color="text.secondary">{fmtNum(g.avg_ms)}ms</Typography>
                </Stack>
              ))}
            </Stack>
          </Stack>
        </Panel>
        <Panel icon={<SearchOutlinedIcon color="primary" />} title="热门搜索">
          <RankRows rows={(stats.top_searches ?? []).map((x) => ({ ...x, key: (x.key || '').replace(/^[^:]+:/, '') }))} empty="暂无搜索统计" />
        </Panel>
      </Box>
    </Stack>
  )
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

  if (stage === 'loading') {
    return <Box sx={{ py: 8 }}><CenterLoading /></Box>
  }

  if (stage === 'login') {
    return (
      <Box sx={{ maxWidth: 460, mx: 'auto', mt: { xs: 2, md: 5 } }}>
        <Card sx={{ borderRadius: 5 }}>
          <CardContent sx={{ p: { xs: 3, md: 4 } }}>
            <Stack spacing={2.2}>
              <Stack direction="row" spacing={1.5} alignItems="center">
                <SecurityIcon color="primary" sx={{ fontSize: 34 }} />
                <Box>
                  <Typography variant="h5" sx={{ fontWeight: 800, letterSpacing: '-0.02em' }}>内容运营</Typography>
                  <Typography variant="body2" color="text.secondary">使用独立管理令牌进入</Typography>
                </Box>
              </Stack>
              <Alert severity="info" variant="outlined">管理接口使用独立令牌、内存会话、CSRF、限速和审计；路径本身不是安全边界。</Alert>
              <TextField
                label="管理令牌"
                type="password"
                value={token}
                autoFocus
                fullWidth
                onChange={(e) => setToken(e.target.value)}
                onKeyDown={(e) => { if (e.key === 'Enter') login() }}
                InputProps={{ startAdornment: <VpnKeyIcon color="action" sx={{ mr: 1 }} /> }}
              />
              <Button variant="contained" size="large" disabled={!token.trim() || busy} onClick={login} sx={{ borderRadius: 3, fontWeight: 700 }}>
                {busy ? '验证中…' : '进入后台'}
              </Button>
            </Stack>
          </CardContent>
        </Card>
      </Box>
    )
  }

  return (
    <Box>
      <Stack direction="row" alignItems="center" spacing={1.5} sx={{ mb: 2.5 }}>
        <DashboardOutlinedIcon color="primary" sx={{ fontSize: 32 }} />
        <Box sx={{ flex: 1 }}>
          <Typography variant="h5" sx={{ fontWeight: 800, letterSpacing: '-0.02em' }}>内容运营</Typography>
          <Typography variant="body2" color="text.secondary">公告、关于与更新日志立即生效；仪表盘只读且低开销。</Typography>
        </Box>
        <Button variant="outlined" startIcon={<LogoutIcon />} onClick={logout} disabled={busy} sx={{ borderRadius: 999 }}>退出</Button>
      </Stack>

      {statsEnabled ? <Dashboard stats={stats} /> : (
        <Alert severity="info" variant="outlined" sx={{ mb: 3 }}>仪表盘统计当前未启用。生产默认关闭，只有配置 JM_AURA_DASHBOARD 后才会收集低开销聚合数据。</Alert>
      )}

      <SectionTitle>
        <ArticleOutlinedIcon sx={{ color: 'primary.main' }} /> 内容板块
      </SectionTitle>
      <Stack spacing={2.5}>
        {blocks.map((b) => {
          const d = drafts[b.key] || b
          const dirty = JSON.stringify({ ...d, updated_at: 0 }) !== JSON.stringify({ ...b, updated_at: 0 })
          return (
            <Card key={b.key} sx={{ borderRadius: 4 }}>
              <CardContent sx={{ p: { xs: 2, md: 2.5 } }}>
                <Stack direction={{ xs: 'column', md: 'row' }} spacing={2}>
                  <Box sx={{ width: { md: 260 }, flexShrink: 0 }}>
                    <Stack direction="row" spacing={1} alignItems="center" sx={{ mb: 1 }}>
                      {blockIcon(b.key)}
                      <Typography variant="h6" sx={{ fontWeight: 700 }}>{b.title || b.key}</Typography>
                      {dirty && <Chip size="small" color="warning" label="未保存" />}
                    </Stack>
                    <Typography variant="caption" color="text.secondary" sx={{ display: 'block', mb: 1.5 }}>
                      key: {b.key} · 更新于 {fmtTime(b.updated_at)}
                    </Typography>
                    <FormControlLabel
                      control={<Switch checked={!!d.enabled} onChange={(e) => updateDraft(b.key, { enabled: e.target.checked })} />}
                      label="启用"
                    />
                  </Box>
                  <Box sx={{ flex: 1, minWidth: 0 }}>
                    <TextField
                      label="标题"
                      value={d.title || ''}
                      fullWidth
                      size="small"
                      inputProps={{ maxLength: 80 }}
                      onChange={(e) => updateDraft(b.key, { title: e.target.value })}
                      sx={{ mb: 1.5 }}
                    />
                    {b.key === 'changelog' ? (
                      <ChangelogEditor value={d.content || ''} onChange={(content) => updateDraft(b.key, { content })} />
                    ) : (
                      <TextField
                        label="内容（支持安全 Markdown）"
                        value={d.content || ''}
                        fullWidth
                        multiline
                        minRows={b.key === 'announcement' ? 5 : 9}
                        maxRows={18}
                        onChange={(e) => updateDraft(b.key, { content: e.target.value })}
                      />
                    )}
                    <Stack direction="row" spacing={1} alignItems="center" sx={{ mt: 1.5 }}>
                      <Button variant="contained" startIcon={<SaveOutlinedIcon />} disabled={busy || !dirty} onClick={() => save(b.key)} sx={{ borderRadius: 999 }}>
                        保存
                      </Button>
                      <Typography variant="caption" color="text.secondary">固定内置板块，只能启停和编辑，不能删除。</Typography>
                    </Stack>
                  </Box>
                </Stack>
              </CardContent>
            </Card>
          )
        })}
      </Stack>

      <PollsAdmin />
    </Box>
  )
}
