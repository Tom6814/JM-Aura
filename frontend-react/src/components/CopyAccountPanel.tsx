import { useState } from 'react'
import Button from '@mui/material/Button'
import Chip from '@mui/material/Chip'
import Stack from '@mui/material/Stack'
import TextField from '@mui/material/TextField'
import Typography from '@mui/material/Typography'
import CloudIcon from '@mui/icons-material/Cloud'
import { api } from '../api'
import { CenterLoading, SectionTitle, useAsync } from '../components'
import { useToast } from '../toast'

function asRecord(v: unknown): Record<string, unknown> {
  return v && typeof v === 'object' ? (v as Record<string, unknown>) : {}
}

export function CopyAccountPanel() {
  const { toast } = useToast()
  const [tick, setTick] = useState(0)
  const [username, setUsername] = useState('')
  const [password, setPassword] = useState('')
  const [busy, setBusy] = useState(false)

  const info = useAsync(async (signal) => {
    const caps = asRecord(await api.get('/api/v2/copy/capabilities', { signal }))
    const loggedIn = Boolean(caps.logged_in)
    let nickname = ''
    if (loggedIn) {
      try {
        const p = asRecord(await api.get('/api/v2/copy/user/profile', { signal }))
        nickname = String(p.nickname ?? p.username ?? '')
      } catch {
        /* 资料拉取失败不影响登录态展示 */
      }
    }
    return { loggedIn, nickname }
  }, [tick])

  const login = async () => {
    if (!username.trim() || !password) {
      toast('请输入拷贝漫画用户名与密码')
      return
    }
    setBusy(true)
    try {
      await api.post('/api/v2/copy/auth/login', { username: username.trim(), password })
      toast('拷贝漫画账号已登录，收藏已可使用')
      setPassword('')
      setTick((t) => t + 1)
    } catch (e) {
      toast(e instanceof Error ? e.message : String(e))
    } finally {
      setBusy(false)
    }
  }

  const logout = async () => {
    if (!window.confirm('确认退出当前拷贝漫画账号？')) return
    setBusy(true)
    try {
      await api.post('/api/v2/copy/auth/logout', {})
      toast('已退出拷贝漫画账号')
      setTick((t) => t + 1)
    } catch (e) {
      toast(e instanceof Error ? e.message : String(e))
    } finally {
      setBusy(false)
    }
  }

  return (
    <>
      <SectionTitle
        action={
          <Chip
            size="small"
            color={info.data?.loggedIn ? 'success' : 'default'}
            label={info.data?.loggedIn ? '已登录' : '未登录'}
          />
        }
      >
        <CloudIcon /> 拷贝漫画账号
      </SectionTitle>
      {info.loading ? (
        <CenterLoading label="检测中…" />
      ) : info.data?.loggedIn ? (
        <Stack direction="row" alignItems="center" justifyContent="space-between" spacing={2}>
          <Typography variant="body2">账号：{info.data.nickname || '已绑定'}</Typography>
          <Button size="small" color="error" disabled={busy} onClick={() => void logout()}>
            退出登录
          </Button>
        </Stack>
      ) : (
        <Stack spacing={1.5}>
          <Typography variant="body2" color="text.secondary">
            登录你自己的拷贝漫画账号后即可使用云端收藏和评论浏览；账号绑定在当前 Aura 账号下，App 登录后会自动继承。
          </Typography>
          <Stack direction={{ xs: 'column', sm: 'row' }} spacing={1.5}>
            <TextField
              size="small"
              label="拷贝漫画用户名"
              value={username}
              onChange={(e) => setUsername(e.target.value)}
              autoComplete="username"
              fullWidth
            />
            <TextField
              size="small"
              type="password"
              label="密码"
              value={password}
              onChange={(e) => setPassword(e.target.value)}
              autoComplete="current-password"
              fullWidth
            />
          </Stack>
          <Stack direction="row" spacing={1.5}>
            <Button variant="contained" disabled={busy} onClick={() => void login()}>
              登录拷贝漫画
            </Button>
          </Stack>
        </Stack>
      )}
    </>
  )
}
