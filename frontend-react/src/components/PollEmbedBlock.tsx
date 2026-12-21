import { lazy, Suspense } from 'react'
import Box from '@mui/material/Box'
import CircularProgress from '@mui/material/CircularProgress'

const PollEmbed = lazy(() => import('./PollEmbed'))

export function PollEmbedBlock({ id }: { id: string }) {
  return (
    <Suspense
      fallback={
        <Box sx={{ display: 'flex', justifyContent: 'center', py: 2 }}>
          <CircularProgress size={22} />
        </Box>
      }
    >
      <PollEmbed pollId={id} />
    </Suspense>
  )
}
