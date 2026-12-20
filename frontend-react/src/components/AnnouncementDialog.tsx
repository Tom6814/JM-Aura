import Button from '@mui/material/Button'
import Dialog from '@mui/material/Dialog'
import DialogContent from '@mui/material/DialogContent'
import { SafeMarkdown } from './SafeMarkdown'

interface AnnouncementDialogProps {
  content: string
  onDismiss: () => void
}

export default function AnnouncementDialog({ content, onDismiss }: AnnouncementDialogProps) {
  const rendered = <SafeMarkdown content={content} />

  return (
    <Dialog
      open
      onClose={onDismiss}
      fullWidth
      maxWidth="sm"
      slotProps={{
        paper: {
          sx: {
            display: 'flex',
            flexDirection: 'column',
            maxHeight: { xs: '82vh', sm: '70vh' },
            '@supports (max-height: 100dvh)': { maxHeight: { xs: '82dvh', sm: '70dvh' } },
            borderRadius: 4,
            overflow: 'hidden',
          },
        },
      }}
    >
      <DialogContent sx={{ flex: '1 1 auto', minHeight: 0, overflowY: 'auto', p: { xs: 2.5, sm: 3.5 } }}>
        {rendered}
      </DialogContent>
      <Button
        fullWidth
        onClick={onDismiss}
        variant="contained"
        disableElevation
        sx={{ flexShrink: 0, borderRadius: 0, py: 1.2 }}
      >
        不再提示
      </Button>
    </Dialog>
  )
}
