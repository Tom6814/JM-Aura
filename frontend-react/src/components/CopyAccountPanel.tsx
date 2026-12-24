// 拷贝漫画账号面板：设置页与「首次切到拷贝」弹窗共用同一份实现。
// 一键注册走后端后台任务，前端只做固定间隔轻量轮询。
import { useEffect, useRef, useState } from 'react'
import Box from '@mui/material/Box'
import Button from '@mui/material/Button'
import Chip from '@mui/material/Chip'
import LinearProgress from '@mui/material/LinearProgress'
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

interface CopyRegisterTask {
  task_id?: string
  state?: string
  step?: string
  attempt?: number
  max_attempts?: number
  account?: string
  error?: string
}

const POLL_MS = 1200

export function CopyAccountPanel({ onBound }: { onBound?: () => void }) {
  const { toast } = useToast()
  const [tick, setTick] = useState(0)
  const [username, setUsername] = useState('')
  const [password, setPassword] = useState('')
  const [busy, setBusy] = useState(false)
  const [task, setTask] = useState<CopyRegisterTask | null>(null)

  const aliveRef = useRef(true)
  const timerRef = useRef<ReturnType<typeof setTimeout> | null>(null)

  const info = useAsync(async (signal) => {
    const caps = asRecord(await api.get('/api/v2/copy/capabilities', { signal }))
    const loggedIn = Boolean(caps.logged_in)
    const capMap = asRecord(caps.caps)
    let nickname = ''
    if (loggedIn) {
      try {
        const p = asRecord(await api.get('/api/v2/copy/user/profile', { signal }))
        nickname = String(p.nickname ?? p.username ?? '')
      } catch {
        /* 资料拉取失败不影响登录态展示 */
      }
    }
    return { loggedIn, canRegister: Boolean(capMap.register), nickname }
  }, [tick])

  useEffect(() => {
    aliveRef.current = true
    return () => {
      aliveRef.current = false
      if (timerRef.current) clearTimeout(timerRef.current)
    }
  }, [])

  const stopPolling = () => {
    if (timerRef.current) clearTimeout(timerRef.current)
    timerRef.current = null
  }

  const finishBound = (message: string) => {
    toast(message)
    setTask(null)
    setTick((v) => v + 1)
    onBound?.()
  }

  const poll = (id: string) => {
    void api
      .get<CopyRegisterTask>(`/api/v2/copy/auth/register/${encodeURIComponent(id)}`)
      .then((t) => {
        if (!aliveRef.current) return
        setTask(t)
        if (t.state === 'running') {
          timerRef.current = setTimeout(() => poll(id), POLL_MS)
          return
        }
        stopPolling()
        if (t.state === 'done') {
          finishBound(t.account ? `已注册并绑定：${t.account}` : '已注册并绑定拷贝漫画账号')
          return
        }
        toast(String(t.error || '拷贝漫画注册失败'), 'error')
        setTask(null)
      })
      .catch((e) => {
        if (!aliveRef.current) return
        stopPolling()
        setTask(null)
        toast(e instanceof Error ? e.message : '查询注册进度失败', 'error')
      })
  }

  const register = async () => {
    if (!window.confirm('将在拷贝漫画为你创建一个新账号并绑定到当前站点账号，确定继续？')) return
    setBusy(true)
    try {
      const t = await api.post<CopyRegisterTask>('/api/v2/copy/auth/register', {})
      setTask(t)
      if (t.task_id && t.state === 'running') {
        poll(t.task_id)
      } else if (t.state === 'done') {
        finishBound(t.account ? `已注册并绑定：${t.account}` : '已注册并绑定拷贝漫画账号')
      }
    } catch (e) {
      toast(e instanceof Error ? e.message : String(e))
    } finally {
      setBusy(false)
    }
  }

  const login = async () => {
    if (!username.trim() || !password) {
      toast('请输入拷贝漫画用户名与密码')
      return
    }
    setBusy(true)
    try {
      await api.post('/api/v2/copy/auth/login', { username: username.trim(), password })
      setPassword('')
      finishBound('拷贝漫画账号已登录，收藏已可使用')
    } catch (e) {
      toast(e instanceof Error ? e.message : String(e))
    } finally {
      setBusy(false)
    }
  }

  const logout = async () => {
    if (!window.confirm('确认退出当前拷贝漫画账号？')) return
    stopPolling()
    setTask(null)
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

  const running = task?.state === 'running'
  const attempt = task?.attempt ?? 0
  const maxAttempts = task?.max_attempts ?? 0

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
            登录你自己的拷贝漫画账号后即可使用云端收藏和评论浏览；账号绑定在当前 Aura 账号下。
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
          <Stack direction="row" spacing={1.5} flexWrap="wrap" useFlexGap>
            <Button variant="contained" disabled={busy || running} onClick={() => void login()}>
              登录拷贝漫画
            </Button>
            {info.data?.canRegister && (
              <Button variant="outlined" disabled={busy || running} onClick={() => void register()}>
                {running ? '注册中…' : '一键注册并绑定'}
              </Button>
            )}
          </Stack>
          {running && (
            <Box>
              <LinearProgress sx={{ borderRadius: 999 }} />
              <Typography variant="caption" color="text.secondary" display="block" mt={0.75}>
                {task?.step || '处理中…'}
                {attempt > 1 && maxAttempts > 0 ? `（第 ${attempt}/${maxAttempts} 次尝试）` : ''}
              </Typography>
            </Box>
          )}
          {info.data?.canRegister && !running && (
            <Typography variant="caption" color="text.secondary">
              没有拷贝漫画账号？可一键注册一个新账号并绑定；注册在本站后台完成，账号密码由本站保管。
            </Typography>
          )}
        </Stack>
      )}
    </>
  )
}
