import Box from '@mui/material/Box'
import Card from '@mui/material/Card'
import CardContent from '@mui/material/CardContent'
import Typography from '@mui/material/Typography'
import NewReleasesIcon from '@mui/icons-material/NewReleases'
import { api } from '../api'
import { CenterLoading, SectionTitle, useAsync } from '../components'
import { SafeMarkdown } from '../components/AnnouncementDialog'

interface ChangelogBlock {
  title?: string
  content?: string
  updated_at?: number
}

export default function Updates() {
  const block = useAsync<ChangelogBlock | null>(async () => {
    try {
      return await api.get<ChangelogBlock>('/api/content/changelog')
    } catch {
      return null
    }
  }, [])
  const content = (block.data?.content ?? '').trim()

  return (
    <Box sx={{ maxWidth: 760, mx: 'auto' }}>
      <SectionTitle>
        <NewReleasesIcon sx={{ color: 'primary.main' }} /> 更新日志
      </SectionTitle>
      <Card sx={{ borderRadius: 5 }}>
        <CardContent sx={{ p: { xs: 3, md: 4 } }}>
          {block.loading ? (
            <CenterLoading />
          ) : content ? (
            <Box sx={{ color: 'text.secondary', '& p': { lineHeight: 1.9 } }}>
              <SafeMarkdown content={content} />
            </Box>
          ) : (
            <Typography color="text.secondary" sx={{ lineHeight: 1.9 }}>
              暂无更新日志。
            </Typography>
          )}
        </CardContent>
      </Card>
    </Box>
  )
}
