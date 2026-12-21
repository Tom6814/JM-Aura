import { useEffect, useState } from 'react'
import Alert from '@mui/material/Alert'
import Box from '@mui/material/Box'
import Button from '@mui/material/Button'
import Card from '@mui/material/Card'
import CardContent from '@mui/material/CardContent'
import Chip from '@mui/material/Chip'
import Divider from '@mui/material/Divider'
import FormControlLabel from '@mui/material/FormControlLabel'
import IconButton from '@mui/material/IconButton'
import Stack from '@mui/material/Stack'
import Switch from '@mui/material/Switch'
import TextField from '@mui/material/TextField'
import Typography from '@mui/material/Typography'
import AddOutlinedIcon from '@mui/icons-material/AddOutlined'
import DeleteOutlineIcon from '@mui/icons-material/DeleteOutline'
import EditOutlinedIcon from '@mui/icons-material/EditOutlined'
import HowToVoteOutlinedIcon from '@mui/icons-material/HowToVoteOutlined'
import SaveOutlinedIcon from '@mui/icons-material/SaveOutlined'
import { SectionTitle } from '../components'
import type { Poll } from '../polls'
import { useToast } from '../toast'

interface Envelope<T> {
  st?: number
  msg?: string
  data?: T
}

async function pollRequest<T>(path: string, init: RequestInit = {}, csrf = ''): Promise<T> {
  const headers = new Headers(init.headers)
  headers.set('content-type', 'application/json')
  if (csrf) headers.set('x-admin-csrf', csrf)
  const res = await fetch('/api/sliverwhale' + path, { credentials: 'same-origin', ...init, headers })
  if (res.status === 404) throw new Error('unauthorized')
  const body = (await res.json().catch(() => ({}))) as Envelope<T>
  if (!res.ok || body.st !== 1001) throw new Error(body.msg || `请求失败（HTTP ${res.status}）`)
  return body.data as T
}

interface Draft {
  id: string
  title: string
  description: string
  optionsText: string
  multiple: boolean
  max_choices: number
  enabled: boolean
  ends_at_input: string
  lockedId?: boolean
}

const emptyDraft: Draft = {
  id: '',
  title: '',
  description: '',
  optionsText: '',
  multiple: false,
  max_choices: 1,
  enabled: true,
  ends_at_input: '',
}

function toLocalInput(ms?: number): string {
  if (!ms) return ''
  const d = new Date(ms)
  const pad = (x: number) => String(x).padStart(2, '0')
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}T${pad(d.getHours())}:${pad(d.getMinutes())}`
}

function fromLocalInput(v: string): number {
  if (!v) return 0
  const ms = new Date(v).getTime()
  return Number.isFinite(ms) ? ms : 0
}

function draftFromPoll(p: Poll): Draft {
  return {
    id: p.id,
    title: p.title,
    description: p.description || '',
    optionsText: (p.options || []).map((x) => x.text).join('\n'),
    multiple: !!p.multiple,
    max_choices: p.max_choices || 1,
    enabled: !!p.enabled,
    ends_at_input: toLocalInput(p.ends_at),
    lockedId: true,
  }
}

function fmtTime(ms?: number): string {
  return ms ? new Date(ms).toLocaleString() : '—'
}

export function PollsAdmin() {
  const { toast } = useToast()
  const [polls, setPolls] = useState<Poll[] | null>(null)
  const [csrf, setCsrf] = useState('')
  const [draft, setDraft] = useState<Draft | null>(null)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')

  const load = async () => {
    const data = await pollRequest<{ polls: Poll[]; csrf?: string }>('/polls')
    if (data.csrf) setCsrf(data.csrf)
    setPolls(data.polls || [])
  }

  useEffect(() => {
    load().catch((e) => setError(e instanceof Error ? e.message : '加载投票失败'))
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [])

  const save = async () => {
    if (!draft || busy) return
    const lines = draft.optionsText.split('\n').map((x) => x.trim()).filter(Boolean)
    const existing = polls?.find((x) => x.id === draft.id)
    const options = lines.map((text, index) => ({ id: existing?.options?.[index]?.id || '', text }))
    setBusy(true)
    try {
      const data = await pollRequest<{ poll: Poll }>('/polls', {
        method: 'POST',
        body: JSON.stringify({
          id: draft.id,
          title: draft.title,
          description: draft.description,
          options,
          multiple: draft.multiple,
          max_choices: draft.max_choices,
          enabled: draft.enabled,
          ends_at: fromLocalInput(draft.ends_at_input),
        }),
      }, csrf)
      setPolls((items) => {
        const cur = items || []
        const found = cur.some((x) => x.id === data.poll.id)
        return found ? cur.map((x) => (x.id === data.poll.id ? data.poll : x)) : [data.poll, ...cur]
      })
      setDraft(null)
      toast('投票已保存并即时生效')
    } catch (e) {
      toast(e instanceof Error ? e.message : '保存投票失败', 'error')
    } finally {
      setBusy(false)
    }
  }

  const remove = async (poll: Poll) => {
    if (busy || !window.confirm(`确定删除投票「${poll.title}」？投票记录也会删除。`)) return
    setBusy(true)
    try {
      await pollRequest(`/polls/${encodeURIComponent(poll.id)}`, { method: 'DELETE' }, csrf)
      setPolls((items) => (items || []).filter((x) => x.id !== poll.id))
      if (draft?.id === poll.id) setDraft(null)
      toast('投票已删除')
    } catch (e) {
      toast(e instanceof Error ? e.message : '删除失败', 'error')
    } finally {
      setBusy(false)
    }
  }

  return (
    <Box sx={{ mt: 4 }}>
      <SectionTitle>
        <HowToVoteOutlinedIcon sx={{ color: 'primary.main' }} /> 功能投票（实验性）
      </SectionTitle>
      {!!error && <Alert severity="error" variant="outlined" sx={{ mb: 2 }}>{error}</Alert>}
      <Stack direction="row" spacing={1} alignItems="center" sx={{ mb: 2 }}>
        <Typography variant="body2" color="text.secondary" sx={{ flex: 1 }}>
          投票页路径是 /votes，暂无公开导航入口；在公告/关于/更新日志里单独一行写 {'{{vote:投票id}}'} 即可嵌入。
        </Typography>
        <Button variant="contained" startIcon={<AddOutlinedIcon />} onClick={() => setDraft(emptyDraft)} sx={{ borderRadius: 999 }}>
          新建投票
        </Button>
      </Stack>

      {draft && (
        <Card sx={{ borderRadius: 4, mb: 2.5, border: '1px solid', borderColor: 'primary.main' }}>
          <CardContent sx={{ p: { xs: 2, md: 2.5 } }}>
            <Stack spacing={1.5}>
              <Typography variant="h6" sx={{ fontWeight: 800 }}>{draft.id ? `编辑投票 ${draft.id}` : '新建投票'}</Typography>
              <Stack direction={{ xs: 'column', md: 'row' }} spacing={1.5}>
                <TextField label="投票 id（留空自动生成）" value={draft.id} size="small" disabled={!!draft.lockedId} onChange={(e) => setDraft({ ...draft, id: e.target.value.trim() })} sx={{ width: { md: 260 } }} />
                <TextField label="标题" value={draft.title} size="small" fullWidth inputProps={{ maxLength: 100 }} onChange={(e) => setDraft({ ...draft, title: e.target.value })} />
              </Stack>
              <TextField label="说明（纯文本显示）" value={draft.description} multiline minRows={3} maxRows={8} fullWidth inputProps={{ maxLength: 5000 }} onChange={(e) => setDraft({ ...draft, description: e.target.value })} />
              <TextField label="选项（一行一个，2-12 个）" value={draft.optionsText} multiline minRows={4} maxRows={10} fullWidth onChange={(e) => setDraft({ ...draft, optionsText: e.target.value })} />
              <Stack direction={{ xs: 'column', md: 'row' }} spacing={2} alignItems={{ md: 'center' }}>
                <FormControlLabel control={<Switch checked={draft.enabled} onChange={(e) => setDraft({ ...draft, enabled: e.target.checked })} />} label="启用" />
                <FormControlLabel control={<Switch checked={draft.multiple} onChange={(e) => setDraft({ ...draft, multiple: e.target.checked, max_choices: e.target.checked ? Math.max(2, draft.max_choices) : 1 })} />} label="多选" />
                {draft.multiple && (
                  <TextField label="最多选项" type="number" size="small" value={draft.max_choices} inputProps={{ min: 1, max: 12 }} onChange={(e) => setDraft({ ...draft, max_choices: Number(e.target.value) || 1 })} sx={{ width: 110 }} />
                )}
                <TextField label="截止时间（可空）" type="datetime-local" size="small" value={draft.ends_at_input} onChange={(e) => setDraft({ ...draft, ends_at_input: e.target.value })} InputLabelProps={{ shrink: true }} />
              </Stack>
              <Stack direction="row" spacing={1}>
                <Button variant="contained" startIcon={<SaveOutlinedIcon />} disabled={busy || draft.title.trim().length < 2 || draft.optionsText.split('\n').filter((x) => x.trim()).length < 2} onClick={save} sx={{ borderRadius: 999 }}>
                  保存投票
                </Button>
                <Button variant="text" disabled={busy} onClick={() => setDraft(null)}>取消</Button>
              </Stack>
            </Stack>
          </CardContent>
        </Card>
      )}

      <Stack spacing={1.5}>
        {(polls || []).map((poll) => (
          <Card key={poll.id} variant="outlined" sx={{ borderRadius: 3.5 }}>
            <CardContent sx={{ p: 2 }}>
              <Stack direction={{ xs: 'column', md: 'row' }} spacing={1.5} alignItems={{ md: 'center' }}>
                <Box sx={{ flex: 1, minWidth: 0 }}>
                  <Stack direction="row" spacing={0.75} alignItems="center" useFlexGap flexWrap="wrap">
                    <Typography variant="subtitle1" sx={{ fontWeight: 800 }}>{poll.title}</Typography>
                    <Chip size="small" variant="outlined" label={poll.id} />
                    <Chip size="small" color={poll.open ? 'success' : 'default'} variant="outlined" label={poll.open ? '进行中' : '已关闭'} />
                    {!poll.enabled && <Chip size="small" color="warning" variant="outlined" label="已停用" />}
                  </Stack>
                  <Typography variant="caption" color="text.secondary">
                    {poll.total_voters ?? 0} 人参与 · {poll.options?.length ?? 0} 个选项 · 创建于 {fmtTime(poll.created_at)}{poll.ends_at ? ` · 截止 ${fmtTime(poll.ends_at)}` : ''}
                  </Typography>
                </Box>
                <Button size="small" startIcon={<EditOutlinedIcon />} onClick={() => setDraft(draftFromPoll(poll))}>编辑</Button>
                <IconButton size="small" color="error" onClick={() => remove(poll)} aria-label="删除投票"><DeleteOutlineIcon /></IconButton>
              </Stack>
              <Divider sx={{ my: 1.25 }} />
              <Stack direction="row" spacing={0.75} useFlexGap flexWrap="wrap">
                {(poll.options || []).map((opt) => <Chip key={opt.id} size="small" variant="outlined" label={`${opt.text}: ${opt.votes ?? 0}`} />)}
              </Stack>
            </CardContent>
          </Card>
        ))}
        {polls?.length === 0 && <Alert severity="info" variant="outlined">还没有投票活动。点击“新建投票”创建第一个实验性公投。</Alert>}
      </Stack>
    </Box>
  )
}
