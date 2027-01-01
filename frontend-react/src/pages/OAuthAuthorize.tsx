// OAuth 授权页（站内页面）。
//
// 为什么是一个 React 页面而不是服务端渲染的 HTML：授权界面就该是站点的一部分 ——
// 同一套主题、同一套组件、同一个登录态。服务端自己画一版必然风格不一致，
// 还要单独维护深浅色与交互细节（这一点已经被用户当面指出过一次）。
//
// 分工：
//   - 后端 /api/mcp/oauth/authorize 只负责「送到这里」（未登录则先送去登录页）；
//   - 本页负责展示与确认，点「授权」后调 /api/mcp/oauth/confirm 拿跳转地址；
//   - 浏览器整页跳到客户端回调（window.location.replace），离开 SPA。
import { useEffect, useMemo, useState } from 'react'
import { useNavigate, useSearchParams } from 'react-router-dom'
import Alert from '@mui/material/Alert'
import Box from '@mui/material/Box'
import Button from '@mui/material/Button'
import Card from '@mui/material/Card'
import CardContent from '@mui/material/CardContent'
import Chip from '@mui/material/Chip'
import CircularProgress from '@mui/material/CircularProgress'
import Divider from '@mui/material/Divider'
import Stack from '@mui/material/Stack'
import Typography from '@mui/material/Typography'
import CheckCircleIcon from '@mui/icons-material/CheckCircle'
import LockIcon from '@mui/icons-material/Lock'
import { BRAND_GRADIENT, HEADING_FONT } from '../theme'
import { api, ApiError } from '../api'
import { useAuth } from '../auth'
import { CenterLoading } from '../components'

interface ConfirmResponse {
  redirect: string
}

export default function OAuthAuthorize() {
  const [params] = useSearchParams()
  const navigate = useNavigate()
  const { user, loading } = useAuth()
  const [error, setError] = useState('')
  const [busy, setBusy] = useState(false)

  // 把授权参数原样收好：确认时整包发回服务端，由后端做唯一一次校验。
  const payload = useMemo(
    () => ({
      response_type: params.get('response_type') ?? '',
      client_id: params.get('client_id') ?? '',
      redirect_uri: params.get('redirect_uri') ?? '',
      state: params.get('state') ?? '',
      code_challenge: params.get('code_challenge') ?? '',
      code_challenge_method: params.get('code_challenge_method') ?? '',
      scope: params.get('scope') ?? '',
    }),
    [params],
  )

  const isApp = payload.client_id === 'auraapp-official' || payload.scope.split(/\s+/).includes('app')
  const clientName = isApp ? 'Aura App' : payload.client_id || '一个 MCP 客户端'

  const host = useMemo(() => {
    try {
      return new URL(payload.redirect_uri).host
    } catch {
      return ''
    }
  }, [payload.redirect_uri])

  // 未登录：把当前整串地址作为 next 交给登录页，登录完自动回来。
  useEffect(() => {
    if (loading || user) return
    const next = window.location.pathname + window.location.search
    navigate('/login?next=' + encodeURIComponent(next), { replace: true })
  }, [loading, navigate, user])

  const confirm = async () => {
    setError('')
    setBusy(true)
    try {
      const res = await api.post<ConfirmResponse>('/api/mcp/oauth/confirm', payload)
      if (!res || !res.redirect) {
        setError('服务端没有返回跳转地址，请重试')
        return
      }
      // 整页跳转：这里必须离开 SPA，把 code 交给客户端。
      window.location.replace(res.redirect)
    } catch (err) {
      setError(err instanceof ApiError ? err.message : '授权失败，请重试')
    } finally {
      setBusy(false)
    }
  }

  if (loading) return <CenterLoading label="检查登录状态…" />
  if (!user) return <CenterLoading label="正在前往登录…" />

  if (!payload.redirect_uri) {
    return (
      <Card sx={{ maxWidth: 460, mx: 'auto', mt: { xs: 3, md: 6 }, borderRadius: 4 }}>
        <Box sx={{ height: 4, background: BRAND_GRADIENT }} />
        <CardContent sx={{ p: { xs: 3, sm: 4 } }}>
          <Typography variant="h6" sx={{ fontFamily: HEADING_FONT, mb: 1 }}>
            链接不完整
          </Typography>
          <Typography variant="body2" color="text.secondary" sx={{ lineHeight: 1.8 }}>
            这个授权链接缺少必要的参数。请回到你的 AI 客户端重新发起连接，
            或者直接访问站内「MCP 接口」页重新复制地址。
          </Typography>
        </CardContent>
      </Card>
    )
  }

  return (
    <Card
      sx={{ maxWidth: 460, mx: 'auto', mt: { xs: 3, md: 6 }, borderRadius: 4, overflow: 'hidden' }}
    >
      <Box sx={{ height: 4, background: BRAND_GRADIENT }} />
      <CardContent sx={{ p: { xs: 3, sm: 4 } }}>
        <Stack direction="row" spacing={1} alignItems="center" sx={{ mb: 2 }}>
          <LockIcon fontSize="small" sx={{ color: 'primary.main' }} />
          <Typography variant="h6" sx={{ fontFamily: HEADING_FONT, fontWeight: 600 }}>
            授权登录
          </Typography>
        </Stack>

        <Typography variant="body2" color="text.secondary" sx={{ lineHeight: 1.9 }}>
          <Box component="span" sx={{ fontWeight: 700, color: 'text.primary' }}>
            {clientName}
          </Box>{' '}
          请求以你的站点账号身份访问。
        </Typography>

        {(host || isApp) && (
          <Stack direction="row" spacing={1} alignItems="center" sx={{ mt: 1 }} flexWrap="wrap" useFlexGap>
            <Typography variant="caption" color="text.secondary">
              授权后返回
            </Typography>
            <Chip size="small" variant="outlined" label={isApp ? 'Aura App' : host} />
          </Stack>
        )}

        <Divider sx={{ my: 2.5 }} />

        <Stack direction="row" spacing={1} alignItems="center" sx={{ mb: 0.5 }}>
          <CheckCircleIcon fontSize="small" sx={{ color: 'success.main' }} />
          <Typography variant="body2">
            当前账号：
            <Box component="span" sx={{ fontWeight: 700 }}>
              {user.username}
            </Box>
          </Typography>
        </Stack>
        <Typography variant="caption" color="text.secondary" sx={{ lineHeight: 1.8 }}>
          {isApp
            ? '授权后 App 可获取服务器上已绑定的 JM / 哔咔 / 拷贝账号凭据，用于在这台设备上自动登录；请确认这是你自己的设备。'
            : '授权后该客户端可读取你的收藏与阅读历史；若站点开放写操作，也能以你的身份发表评论。'}
          想换账号请先到站点退出登录再来一次。
        </Typography>

        {error && (
          <Alert severity="error" sx={{ mt: 2, borderRadius: 3 }}>
            {error}
          </Alert>
        )}

        <Stack direction="row" spacing={1.5} sx={{ mt: 3 }}>
          <Button
            fullWidth
            size="large"
            variant="contained"
            onClick={confirm}
            disabled={busy}
            startIcon={busy ? <CircularProgress size={18} color="inherit" /> : <LockIcon />}
            sx={{ borderRadius: 3 }}
          >
            授权并继续
          </Button>
          <Button
            size="large"
            variant="outlined"
            onClick={() => navigate('/')}
            disabled={busy}
            sx={{ borderRadius: 3, flexShrink: 0 }}
          >
            取消
          </Button>
        </Stack>

        <Typography variant="caption" color="text.secondary" sx={{ display: 'block', mt: 2.5, lineHeight: 1.8 }}>
          {isApp
            ? '密码不会经过 App 输入框；授权会得到 7 天登录会话和 30 天刷新凭据，你可以在站点退出登录使其失效。'
            : '密码不会被交给客户端；授权得到的是站点登录会话（7 天），你随时可以在站点退出登录使其失效。'}
        </Typography>
      </CardContent>
    </Card>
  )
}