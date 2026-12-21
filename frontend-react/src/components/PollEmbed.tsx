import { useEffect, useState } from 'react'
import Box from '@mui/material/Box'
import Button from '@mui/material/Button'
import Typography from '@mui/material/Typography'
import CircularProgress from '@mui/material/CircularProgress'
import { Link as RouterLink } from 'react-router-dom'
import { fetchMyVote, fetchPoll, type MyVote, type Poll } from '../polls'
import { PollCard } from './PollCard'

export default function PollEmbed({ pollId }: { pollId: string }) {
  const [poll, setPoll] = useState<Poll | null>(null)
  const [mine, setMine] = useState<MyVote | null>(null)
  const [failed, setFailed] = useState(false)

  useEffect(() => {
    let alive = true
    setFailed(false)
    fetchPoll(pollId)
      .then((res) => {
        if (!alive) return
        setPoll(res.poll)
        fetchMyVote(pollId)
          .then((mineRes) => { if (alive) setMine(mineRes.vote ?? null) })
          .catch(() => undefined)
      })
      .catch(() => {
        if (alive) setFailed(true)
      })
    return () => {
      alive = false
    }
  }, [pollId])

  if (failed) {
    return (
      <Box sx={{ my: 1.5, p: 1.5, border: '1px dashed', borderColor: 'divider', borderRadius: 2 }}>
        <Typography variant="body2" color="text.secondary">投票不存在或已结束。</Typography>
      </Box>
    )
  }
  if (!poll) return <Box sx={{ py: 2, display: 'flex', justifyContent: 'center' }}><CircularProgress size={22} /></Box>
  return (
    <Box sx={{ my: 1.5 }}>
      <PollCard compact poll={poll} mine={mine} onChange={(next, vote) => { setPoll(next); setMine(vote) }} />
      <Button component={RouterLink} to="/votes" size="small" sx={{ mt: 0.75, borderRadius: 999 }}>
        查看全部功能投票
      </Button>
    </Box>
  )
}
