// 「绑定拷贝漫画账号」弹窗：未绑定用户首次切到拷贝时弹出，内容与设置页一致。
import { useEffect, useState } from 'react'
import Button from '@mui/material/Button'
import Checkbox from '@mui/material/Checkbox'
import Dialog from '@mui/material/Dialog'
import DialogActions from '@mui/material/DialogActions'
import DialogContent from '@mui/material/DialogContent'
import DialogTitle from '@mui/material/DialogTitle'
import FormControlLabel from '@mui/material/FormControlLabel'
import Typography from '@mui/material/Typography'
import { CopyAccountPanel } from './CopyAccountPanel'

export function CopyBindDialog({
  open,
  onClose,
}: {
  open: boolean
  onClose: (dontAsk: boolean) => void
}) {
  const [dontAsk, setDontAsk] = useState(false)

  useEffect(() => {
    if (open) setDontAsk(false)
  }, [open])

  return (
    <Dialog open={open} onClose={() => onClose(dontAsk)} fullWidth maxWidth="sm">
      <DialogTitle sx={{ fontWeight: 700 }}>绑定拷贝漫画账号</DialogTitle>
      <DialogContent>
        <CopyAccountPanel onBound={() => onClose(dontAsk)} />
      </DialogContent>
      <DialogActions sx={{ px: 3, pb: 2, justifyContent: 'space-between' }}>
        <FormControlLabel
          control={
            <Checkbox
              size="small"
              checked={dontAsk}
              onChange={(e) => setDontAsk(e.target.checked)}
            />
          }
          label={<Typography variant="caption">不再提示</Typography>}
        />
        <Button onClick={() => onClose(dontAsk)}>关闭</Button>
      </DialogActions>
    </Dialog>
  )
}
