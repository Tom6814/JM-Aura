import { useEffect, useMemo, useState } from 'react'
import Alert from '@mui/material/Alert'
import Button from '@mui/material/Button'
import Card from '@mui/material/Card'
import CardContent from '@mui/material/CardContent'
import Checkbox from '@mui/material/Checkbox'
import Chip from '@mui/material/Chip'
import LinearProgress from '@mui/material/LinearProgress'
import Paper from '@mui/material/Paper'
import Radio from '@mui/material/Radio'
import Stack from '@mui/material/Stack'
import Typography from '@mui/material/Typography'
import HowToVoteOutlinedIcon from '@mui/icons-material/HowToVoteOutlined'
import { fmtPollTime, unvotePoll, votePoll, type MyVote, type Poll } from '../polls'
import { useToast } from '../toast'

interface PollCardProps {
  poll: Poll
  mine?: MyVote | null
  compact?: boolean
  onChange?: (poll: Poll, vote: MyVote) => void
}

export function PollCard({ poll, mine, compact = false, onChange }: PollCardProps) {
  const { toast } = useToast()
  const [selected, setSelected] = useState<string[]>(mine?.options ?? [])
  const [voted, setVoted] = useState<string[]>(mine?.options ?? [])
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  const maxChoices = Math.max(1, poll.max_choices || 1)
  const open = !!poll.open
  const multiple = !!poll.multiple

  useEffect(() => {
    const opts = mine?.options ?? []
    setVoted(opts)
    setSelected(opts)
  }, [mine?.voted_at, mine?.options])

  const totalVotes = useMemo(
    () => (poll.options ?? []).reduce((sum, x) => sum + (x.votes ?? 0), 0),
    [poll.options],
  )
  const voterBase = Math.max(1, poll.total_voters ?? totalVotes)
  const dirty = JSON.stringify([...selected].sort()) !== JSON.stringify([...voted].sort())

  const toggle = (id: string) => {
    if (!open || busy) return
    setError('')
    if (!multiple) {
      setSelected([id])
      return
    }
    if (selected.includes(id)) {
      setSelected(selected.filter((x) => x !== id))
      return
    }
    if (selected.length >= maxChoices) {
      setError(`最多只能选择 ${maxChoices} 项`)
      return
    }
    setSelected([...selected, id])
  }

  const submit = async () => {
    if (!selected.length || busy || !open) return
    setBusy(true)
    setError('')
    try {
      const res = await votePoll(poll.id, selected)
      setVoted(res.vote.options ?? selected)
      setSelected(res.vote.options ?? selected)
      onChange?.(res.poll, res.vote)
      toast('投票已记录', 'success')
    } catch (e) {
      const msg = e instanceof Error ? e.message : '投票失败'
      setError(msg)
    } finally {
      setBusy(false)
    }
  }

  const remove = async () => {
    if (busy || !voted.length) return
    setBusy(true)
    setError('')
    try {
      const res = await unvotePoll(poll.id)
      setVoted([])
      setSelected([])
      toast('已撤销投票', 'info')
      onChange?.(res.poll ?? { ...poll }, { options: [], voted_at: 0 })
    } catch (e) {
      setError(e instanceof Error ? e.message : '撤销失败')
    } finally {
      setBusy(false)
    }
  }

  return (
    <Card sx={{ borderRadius: compact ? 3.5 : 5 }}>
      <CardContent sx={{ p: compact ? 2 : { xs: 2.5, md: 3 } }}>
        <Stack direction="row" spacing={1} alignItems="center" sx={{ mb: 0.75 }}>
          <HowToVoteOutlinedIcon color="primary" fontSize={compact ? 'small' : 'medium'} />
          <Typography variant={compact ? 'subtitle1' : 'h6'} sx={{ flex: 1, minWidth: 0, fontWeight: 800, letterSpacing: '-0.01em' }}>
            {poll.title}
          </Typography>
          {poll.experimental && <Chip size="small" color="secondary" variant="outlined" label="实验性" />}
        </Stack>
        {!!poll.description && (
          <Typography variant="body2" color="text.secondary" sx={{ whiteSpace: 'pre-line', lineHeight: 1.75, mb: 1.5 }}>
            {poll.description}
          </Typography>
        )}
        <Stack direction="row" spacing={0.75} useFlexGap flexWrap="wrap" sx={{ mb: 1.5 }}>
          <Chip size="small" variant="outlined" label={`${poll.total_voters ?? 0} 人参与`} />
          <Chip size="small" variant="outlined" label={multiple ? `最多选 ${maxChoices} 项` : '单选'} />
          {!open && <Chip size="small" color="warning" variant="outlined" label="已结束/关闭" />}
          {!!poll.ends_at && <Chip size="small" variant="outlined" label={`截止 ${fmtPollTime(poll.ends_at)}`} />}
        </Stack>
        <Stack spacing={1}>
          {(poll.options ?? []).map((opt) => {
            const checked = selected.includes(opt.id)
            const percent = Math.min(100, ((opt.votes ?? 0) * 100) / voterBase)
            return (
              <Paper
                key={opt.id}
                variant="outlined"
                onClick={() => toggle(opt.id)}
                sx={{
                  p: 1,
                  borderRadius: 2.5,
                  cursor: open ? 'pointer' : 'default',
                  borderColor: checked ? 'primary.main' : undefined,
                  bgcolor: checked ? 'action.selected' : undefined,
                  opacity: open ? 1 : 0.86,
                }}
              >
                <Stack direction="row" spacing={0.5} alignItems="center">
                  {multiple ? <Checkbox size="small" checked={checked} tabIndex={-1} disableRipple /> : <Radio size="small" checked={checked} tabIndex={-1} disableRipple />}
                  <Typography variant="body2" sx={{ flex: 1, minWidth: 0, fontWeight: checked ? 700 : 500 }}>
                    {opt.text}
                  </Typography>
                  <Typography variant="caption" color="text.secondary">
                    {opt.votes ?? 0} 票 · {percent.toFixed(percent >= 10 ? 0 : 1)}%
                  </Typography>
                </Stack>
                <LinearProgress variant="determinate" value={percent} sx={{ mt: 0.6, ml: 4, height: 5, borderRadius: 3 }} />
              </Paper>
            )
          })}
        </Stack>
        {!!error && <Alert severity="error" variant="outlined" sx={{ mt: 1.5 }}>{error}</Alert>}
        {open && (
          <Stack direction="row" spacing={1} alignItems="center" sx={{ mt: 1.5 }}>
            <Button size="small" variant="contained" disabled={busy || !selected.length || !dirty} onClick={submit} sx={{ borderRadius: 999 }}>
              {busy ? '提交中…' : voted.length ? '更新投票' : '投票'}
            </Button>
            {voted.length > 0 && (
              <Button size="small" variant="text" color="error" disabled={busy} onClick={remove}>
                撤销
              </Button>
            )}
            <Typography variant="caption" color="text.secondary">可修改自己的选择；不会公开是谁投的。</Typography>
          </Stack>
        )}
      </CardContent>
    </Card>
  )
}
