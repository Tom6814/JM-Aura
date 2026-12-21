import { useEffect, useState } from 'react'
import Alert from '@mui/material/Alert'
import Box from '@mui/material/Box'
import Button from '@mui/material/Button'
import Chip from '@mui/material/Chip'
import Stack from '@mui/material/Stack'
import Typography from '@mui/material/Typography'
import HowToVoteOutlinedIcon from '@mui/icons-material/HowToVoteOutlined'
import RefreshOutlinedIcon from '@mui/icons-material/RefreshOutlined'
import { CenterLoading } from '../components'
import { PollCard } from '../components/PollCard'
import { fetchMyVote, fetchPolls, type MyVote, type Poll } from '../polls'

function VoteListCard({ poll, refreshKey }: { poll: Poll; refreshKey: number }) {
  const [current, setCurrent] = useState(poll)
  const [mine, setMine] = useState<MyVote | null>(null)

  useEffect(() => setCurrent(poll), [poll])
  useEffect(() => {
    let alive = true
    fetchMyVote(poll.id)
      .then((res) => { if (alive) setMine(res.vote ?? null) })
      .catch(() => undefined)
    return () => { alive = false }
  }, [poll.id, refreshKey])

  return (
    <PollCard
      poll={current}
      mine={mine}
      onChange={(next, vote) => {
        setCurrent(next)
        setMine(vote)
      }}
    />
  )
}

export default function Votes() {
  const [polls, setPolls] = useState<Poll[] | null>(null)
  const [error, setError] = useState('')
  const [refreshKey, setRefreshKey] = useState(0)

  const load = () => {
    setError('')
    fetchPolls()
      .then((res) => setPolls(res.polls ?? []))
      .catch((e) => {
        setPolls([])
        setError(e instanceof Error ? e.message : '加载失败')
      })
  }

  useEffect(() => {
    document.title = '功能投票 · JM-Aura'
    load()
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [refreshKey])

  return (
    <Box sx={{ maxWidth: 860, mx: 'auto' }}>
      <Stack direction="row" spacing={1.5} alignItems="center" sx={{ mb: 2.5 }}>
        <HowToVoteOutlinedIcon color="primary" sx={{ fontSize: 34 }} />
        <Box sx={{ flex: 1 }}>
          <Typography variant="h5" sx={{ fontWeight: 800, letterSpacing: '-0.02em' }}>功能投票</Typography>
          <Typography variant="body2" color="text.secondary">实验性公投页：查看最新功能方向并直接投票。</Typography>
        </Box>
        <Chip size="small" color="secondary" variant="outlined" label="实验性" />
        <Button size="small" variant="outlined" startIcon={<RefreshOutlinedIcon />} onClick={() => setRefreshKey((x) => x + 1)} sx={{ borderRadius: 999 }}>
          刷新
        </Button>
      </Stack>
      <Alert severity="info" variant="outlined" sx={{ mb: 2.5, borderRadius: 3 }}>
        这里还在试验阶段，暂时没有公开入口；投票结果只用于判断优先级，不代表一定立刻上线。
      </Alert>
      {polls === null ? (
        <CenterLoading />
      ) : error ? (
        <Alert severity="error" variant="outlined">{error}</Alert>
      ) : polls.length === 0 ? (
        <Alert severity="info" variant="outlined">目前还没有进行中的投票活动。</Alert>
      ) : (
        <Stack spacing={2.5}>
          {polls.map((poll) => <VoteListCard key={poll.id} poll={poll} refreshKey={refreshKey} />)}
        </Stack>
      )}
    </Box>
  )
}
