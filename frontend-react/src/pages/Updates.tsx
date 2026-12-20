import Box from '@mui/material/Box'
import Card from '@mui/material/Card'
import CardContent from '@mui/material/CardContent'
import Chip from '@mui/material/Chip'
import Stack from '@mui/material/Stack'
import Typography from '@mui/material/Typography'
import NewReleasesIcon from '@mui/icons-material/NewReleases'
import { api } from '../api'
import { parseChangelog } from '../changelog'
import { CenterLoading, SectionTitle, useAsync } from '../components'
import { SafeMarkdown } from '../components/SafeMarkdown'

interface ChangelogBlock {
  title?: string
  content?: string
  updated_at?: number
}

export default function Updates() {
  const block = useAsync<ChangelogBlock | null>(async (signal) => {
    try {
      return await api.get<ChangelogBlock>('/api/content/changelog', { signal })
    } catch {
      return null
    }
  }, [])
  const entries = parseChangelog((block.data?.content ?? '').trim())

  return (
    <Box sx={{ maxWidth: 760, mx: 'auto' }}>
      <SectionTitle>
        <NewReleasesIcon sx={{ color: 'primary.main' }} /> 更新日志
      </SectionTitle>
      {block.loading ? (
        <Card sx={{ borderRadius: 5 }}>
          <CardContent sx={{ p: { xs: 3, md: 4 } }}>
            <CenterLoading />
          </CardContent>
        </Card>
      ) : entries.length ? (
        <Stack spacing={2}>
          {entries.map((entry, index) => (
            <Card key={`${index}-${entry.title}`} sx={{ borderRadius: 5 }}>
              <CardContent sx={{ p: { xs: 2.5, md: 3.25 } }}>
                <Stack direction="row" spacing={1} alignItems="center" sx={{ mb: entry.body ? 1.5 : 0 }}>
                  <Typography variant="h6" sx={{ flex: 1, minWidth: 0, fontWeight: 800, letterSpacing: '-0.01em' }}>
                    {entry.title || `更新 ${entries.length - index}`}
                  </Typography>
                  <Chip size="small" variant="outlined" label={`#${entries.length - index}`} />
                </Stack>
                {entry.body && (
                  <Box sx={{ color: 'text.secondary', '& p': { lineHeight: 1.9, mb: 1.2 }, '& p:last-child': { mb: 0 } }}>
                    <SafeMarkdown content={entry.body} />
                  </Box>
                )}
              </CardContent>
            </Card>
          ))}
        </Stack>
      ) : (
        <Card sx={{ borderRadius: 5 }}>
          <CardContent sx={{ p: { xs: 3, md: 4 } }}>
            <Typography color="text.secondary" sx={{ lineHeight: 1.9 }}>
              暂无更新日志。
            </Typography>
          </CardContent>
        </Card>
      )}
    </Box>
  )
}
