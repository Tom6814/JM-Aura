import { memo, useCallback, useEffect, useRef, useState } from 'react'
import Box from '@mui/material/Box'
import CircularProgress from '@mui/material/CircularProgress'
import Typography from '@mui/material/Typography'
import BrokenImageIcon from '@mui/icons-material/BrokenImage'
import { md5 } from '../md5'

// 阅读器图片组件（双通道）：
//
// 默认在**本机**用 canvas 完成 JM 分块乱序还原——解读码这部分 CPU 由用户自己的设备承担，
// 服务端只负责原样转发。只有当本机还原确实做不到时才回退到服务端反置乱
// （/api/chapter_image?scramble=...），也就是「前端优先、失败才上服务端」。
//
// 为什么需要回退：iOS Safari 对 canvas 总内存有硬上限（约设备内存 1/4），超限后
// getContext 返回 null 或画布被静默清空。这里用三个机制把失败概率压到最低：
//   1) 「保留范围」按屏高与页高自适应：视口带外 + 上方向保留 keepPages 页，
//      范围外的页面才交回位图（默认 2 页，可由阅读器设置改 1..4）；
//   2) 再加一层张数/字节预算，超预算时只回收「离视口最远且不在保留范围内」的画布；
//   3) 还原后读回一个像素校验，发现画布已被清空就判定失败。
// 一旦本设备连续失败，后续图片直接走服务端（熔断），避免每张图都白试一次。

// 默认保留「上方」页数；阅读器会把用户设置写进来（见 setKeepPages）。
export const DEFAULT_KEEP_PAGES = 2

// 设备级熔断状态：模块作用域，同一页面会话内共享。
let canvasFailCount = 0
let canvasDisabled = false
const CANVAS_FAIL_LIMIT = 2

// 换章时调用：一次偶发失败（某张图损坏等）不该让之后所有图片都改走服务端，
// 否则阅读链路的 CPU 又会全部压回后端。复位后最多再试 CANVAS_FAIL_LIMIT 张。
export function resetCanvasAvailability() {
  canvasFailCount = 0
  canvasDisabled = false
}

// 已解码画布列表（模块级），超出预算时释放，避免逼近 iOS canvas 总内存上限。
// 只限张数挡不住长条漫：单张 800×5000 就是 16MB，多张就是上百 MB，所以张数与总字节一起卡。
//
// 最关键的约束：**只回收不在保留范围内（keepElement=false）的画布**。
// 因为「不在保留范围才交回位图、回到保留范围才重解码」与这里用的 `active()` 是同一个判定，
// 回收与重解码天然互斥，不会出现「释放 A → A 仍在保留范围内 → 立刻重解码 → 又超预算
// → 再释放 A」这种自我激发的死循环。（旧实现「优先逐出离开视口的，一个都没有就逐出第一个」
// 正好会逐出仍在范围内的画布，于是读到后面几页就进入反复解码/建画布的抖动，
// 在 iOS 上表现为画面错乱、越读越卡。）
interface LiveCanvas {
  release: () => void
  /** 是否仍在保留范围内（与释放/重解码同一个信号）。 */
  active: () => boolean
  /** 与视口的垂直距离（px），越大越先被回收。 */
  distance: () => number
  /** 位图字节数（w*h*4），用于总量预算。 */
  bytes: number
}
const liveCanvases: LiveCanvas[] = []
// 张数/字节预算是「兜底阀门」，不是保留上限：真正的保留范围由 keepElement 决定，
// 且保留中的画布永远不回收（否则会立刻重解码 → 抖动）。所以这里按 keepPages 放宽，
// 只在异常路径（例如解码完成时页面已经被滚远）才回收离视口最远的画布。
function maxLiveCanvases(): number {
  return keepPagesSetting + 3
}
function maxLiveCanvasBytes(): number {
  return 16 * 1024 * 1024 * maxLiveCanvases()
}

// 明确标记「这张 canvas 已被丢弃」。位图统一放在 effect cleanup 里清空，
// 而 Dev 的 StrictMode 会把 effect 跑成 mount→cleanup→mount：
// 这种情况下同一张 canvas 会被重新挂回来，若 cleanup 无条件置零就会看到空白页。
const discardedCanvases = new WeakSet<HTMLCanvasElement>()

/** 元素与视口的垂直距离（px）：0 表示与视口相交；仅用于预算回收时的优先级排序。 */
function viewportDistance(el: Element | null): number {
  if (!el || typeof el.getBoundingClientRect !== 'function') return Number.MAX_SAFE_INTEGER
  const rect = el.getBoundingClientRect()
  const vh = window.innerHeight || 0
  if (rect.bottom < 0) return -rect.bottom
  if (rect.top > vh) return rect.top - vh
  return 0
}

/** 视线带宽度（px）：带内即预载。按屏高自适应，手机上约 1.2 屏。 */
function bandPx(): number {
  const vh = typeof window === 'undefined' ? 800 : window.innerHeight || 800
  return Math.round(Math.min(2400, Math.max(900, vh * 1.2)))
}

// 上方向保留页数（1..4），由阅读器按用户设置写入。
let keepPagesSetting = DEFAULT_KEEP_PAGES

export function setKeepPages(n: number) {
  const v = Math.round(Number(n))
  keepPagesSetting = Number.isFinite(v) && v > 0 ? Math.min(4, v) : DEFAULT_KEEP_PAGES
}

/**
 * 该元素此刻是否应当持有画布。**载入与释放共用这一个判定**，所以二者天然互斥：
 * 「保留 && 未载入 → 载入」与「不保留 && 已载入 → 释放」不可能同时成立，
 * 也就不会出现自我激发的「释放 → 立刻重解码 → 再释放」抖动。
 *
 * 保留范围 = 视线带（下方 1.2 屏预载 + 上方 1.2 屏余量）∪ 视口上方「最近 keepPages 页」。
 * 后者用元素自身高度折算页数：长条漫一页好几屏，若只按固定像素判断，
 * 往下翻一屏就会把上一页丢掉——阅读器页面容器是黑底，看上去就是「上一页直接黑掉」。
 */
function keepElement(el: Element | null): boolean {
  if (!el || typeof el.getBoundingClientRect !== 'function') return true
  const rect = el.getBoundingClientRect()
  const vh = window.innerHeight || 0
  const band = bandPx()
  if (rect.bottom > -band && rect.top < vh + band) return true
  if (rect.bottom <= 0) {
    const h = rect.height || (el as HTMLElement).offsetHeight || 0
    return h > 0 && -rect.bottom <= h * keepPagesSetting
  }
  return false
}

// 共享节拍：滚动/尺寸变化后一帧内把所有已挂载图片一起重算一次。
// 取代逐张 IntersectionObserver——保留判定要随滚动连续变化，
// 而观察器只在跨越阈值时回调，跨过之后就不再通知，无法表达「已滚出多少页」。
const tickers = new Set<() => void>()
let tickQueued = false

export function notifyViewportChanged() {
  if (tickQueued) return
  tickQueued = true
  const run = () => {
    tickQueued = false
    for (const fn of Array.from(tickers)) fn()
  }
  if (typeof requestAnimationFrame === 'function') requestAnimationFrame(run)
  else setTimeout(run, 16)
}

function subscribeTick(fn: () => void): () => void {
  tickers.add(fn)
  return () => {
    tickers.delete(fn)
  }
}

// 视口高度变化（横竖屏切换、iOS 地址栏收起）也要重算。
if (typeof window !== 'undefined') {
  window.addEventListener('resize', notifyViewportChanged)
}

function retainCanvas(canvas: LiveCanvas) {
  liveCanvases.push(canvas)
  let bytes = liveCanvases.reduce((n, c) => n + c.bytes, 0)
  while (liveCanvases.length > maxLiveCanvases() || bytes > maxLiveCanvasBytes()) {
    let victimIndex = -1
    let worst = -1
    for (let i = 0; i < liveCanvases.length; i++) {
      const c = liveCanvases[i]
      // 刚挂上的这张、以及仍在保留范围内的图都不回收。一个可回收的都找不到时
      // 宁可暂时超出预算（保留范围本身已经把数量兜住），也不能把用户正在看/刚看过的页面逐出去。
      if (c === canvas || c.active()) continue
      const d = c.distance()
      if (d > worst) {
        worst = d
        victimIndex = i
      }
    }
    if (victimIndex < 0) break
    const victim = liveCanvases[victimIndex]
    liveCanvases.splice(victimIndex, 1)
    bytes -= victim.bytes
    victim.release()
  }
}

function dropCanvas(release: () => void) {
  const i = liveCanvases.findIndex((c) => c.release === release)
  if (i >= 0) liveCanvases.splice(i, 1)
}

function noteCanvasFailure() {
  canvasFailCount += 1
  if (canvasFailCount >= CANVAS_FAIL_LIMIT) canvasDisabled = true
}

// 直连图片 host 的自适应熔断：墙内/弱网环境下，直接等浏览器超时可能要几十秒。
// 这里只在「超时」上计数；普通 404/图片损坏立刻回落代理，但不会把整个 host 判死。
const DIRECT_TIMEOUT_MS = 4500
const DIRECT_BLOCK_MS = 15 * 60 * 1000
const directHostStats = new Map<string, { fails: number; blockedUntil: number }>()

function hostOf(url: string): string {
  try {
    return new URL(url).host.toLowerCase()
  } catch {
    return ''
  }
}

function directHostBlocked(host: string): boolean {
  if (!host) return false
  const x = directHostStats.get(host)
  return Boolean(x && x.blockedUntil > Date.now())
}

function noteDirectTimeout(host: string) {
  if (!host) return
  const nowTs = Date.now()
  const x = directHostStats.get(host)
  const fails = (x && x.blockedUntil < nowTs ? 0 : (x?.fails ?? 0)) + 1
  directHostStats.set(host, {
    fails,
    blockedUntil: fails >= 2 ? nowTs + DIRECT_BLOCK_MS : 0,
  })
}

function noteDirectSuccess(host: string) {
  if (host) directHostStats.delete(host)
}

/** 预加载和实际渲染共用的直连/代理选择：host 已被判定不可达时直接用代理。 */
export function preferredImageUrl(src: string, fallbackSrc?: string): string {
  if (fallbackSrc && fallbackSrc !== src && directHostBlocked(hostOf(src))) return fallbackSrc
  return src
}

// 小规模向前预取：只让浏览器拉压缩图，不创建 canvas/位图。异常章节切换最多浪费几张图，
// 但能把「翻到下一页才开始下载」的等待消掉；同时限制并发，避免低端机/弱网被预取打满。
const prefetching = new Map<string, HTMLImageElement>()
export function prefetchImage(url: string) {
  if (!url || prefetching.has(url)) return
  if (prefetching.size >= 8) {
    const first = prefetching.keys().next().value
    if (first) {
      const old = prefetching.get(first)
      prefetching.delete(first)
      if (old) {
        old.onload = null
        old.onerror = null
        if (!old.complete) old.src = ''
      }
    }
  }
  const image = new Image()
  image.decoding = 'async'
  const done = () => {
    image.onload = null
    image.onerror = null
    prefetching.delete(url)
  }
  image.onload = done
  image.onerror = done
  prefetching.set(url, image)
  image.src = url
}

function isGif(url: string): boolean {
  return url.toLowerCase().includes('.gif')
}

// 与后端解码及上游实现完全一致的切片口径（220980 / 268850 / 421926 三个阈值不可改）。
export function getSegmentationNum(
  epsId: string,
  scrambleId: string,
  pictureName: string,
): number {
  const sid = parseInt(scrambleId, 10) || 220980
  const eid = parseInt(epsId, 10)
  if (isNaN(eid)) return 0
  if (eid < sid) return 0
  if (eid < 268850) return 10
  const keyCode = md5(String(eid) + String(pictureName)).charCodeAt(32 - 1)
  if (eid > 421926) {
    return (keyCode % 8) * 2 + 2
  }
  return (keyCode % 10) * 2 + 2
}

interface DscImageProps {
  /** 原图地址（服务端原样转发，供本机 canvas 还原）。 */
  src: string
  /** 服务端已还原好的地址（兜底通道），缺省表示没有兜底可用。 */
  serverSrc?: string
  /** 直连失败时使用的本站代理地址（主要用于无需 canvas 还原的图源）。 */
  fallbackSrc?: string
  comicId: string
  scrambleId: string
  index?: number
  /** 超过该序号的图片进入视口后才真正加载（阅读器性能门控） */
  lazyAfter?: number
  /** 阅读器内解除 900px 上限，跟随容器宽度设置 */
  fullWidth?: boolean
}

type Phase = 'idle' | 'loading' | 'error' | 'done'

function DscImage({ src, serverSrc, fallbackSrc, comicId, scrambleId, index = 0, lazyAfter, fullWidth }: DscImageProps) {
  const [phase, setPhase] = useState<Phase>('idle')
  const [displaySrc, setDisplaySrc] = useState('')
  const [canvasEl, setCanvasEl] = useState<HTMLCanvasElement | null>(null)
  const [imgKey, setImgKey] = useState(0)
  // 本图是否已改走服务端兜底通道（本机还原失败或设备已熔断）。
  const [useServer, setUseServer] = useState(false)
  const canFallback = Boolean(fallbackSrc && fallbackSrc !== src)
  const initiallyFallback = canFallback && directHostBlocked(hostOf(src))
  // 直连图片失败/超时后切到本站代理。host 已被多次超时判死时直接从代理开始。
  const [useFallback, setUseFallback] = useState(initiallyFallback)
  // 原图尺寸：用于生成与真实渲染等高的 aspect-ratio 占位，加载/释放画布时滚动几何完全不变。
  const [natW, setNatW] = useState(0)
  const [natH, setNatH] = useState(0)

  const holderRef = useRef<HTMLDivElement | null>(null)
  const canvasContainerRef = useRef<HTMLDivElement | null>(null)
  const canvasElRef = useRef<HTMLCanvasElement | null>(null)
  canvasElRef.current = canvasEl
  const loadTokenRef = useRef(0)
  const retriesRef = useRef(0)
  const releaseRef = useRef<(() => void) | null>(null)
  // 当前是否应当持有画布：keepElement() 的缓存结果，供模块级存活表判断
  // 「这张画布是否还在保留范围内」，避免逐出用户正在看/刚看过的图。
  const keepRef = useRef(true)
  // 供共享节拍回调读取最新状态，避免闭包读到旧值。
  const phaseRef = useRef<Phase>('idle')
  phaseRef.current = phase
  const releaseCurrentRef = useRef<(() => void) | null>(null)
  // lazyAfter/index 仅用于保持调用方签名（实际门控由 keepElement() 的保留范围完成）。
  void lazyAfter
  void index

  useEffect(() => {
    setUseFallback(canFallback && directHostBlocked(hostOf(src)))
    setUseServer(false)
  }, [src, fallbackSrc, canFallback])

  const needDescramble = !isGif(src) && scrambleId !== '0'
  // 熔断后新进入的图片直接走服务端；没有兜底地址时只能继续尝试本机还原。
  const servedByServer = Boolean(serverSrc) && (useServer || canvasDisabled)

  // 视口门控：进入保留范围才持有实体，离开则释放画布位图，回来再还原。
  // 判定与释放共用 keepElement()，二者互斥，因此不会抖动。
  const evaluate = useCallback(() => {
    const keep = keepElement(holderRef.current)
    keepRef.current = keep
    if (keep) {
      if (phaseRef.current === 'idle') setPhase('loading')
      return
    }
    if (phaseRef.current === 'done') releaseCurrentRef.current?.()
  }, [])

  useEffect(() => {
    evaluate()
    return subscribeTick(evaluate)
  }, [evaluate])

  // 释放当前持有画布：回到占位态，等再次进入视口时重新还原。
  // 统一走 release()，这样「离开视口」这条最常见的路径也会在 DOM 摘除后立刻清空位图
  //（只靠 GC 回收不够及时，iOS 上尤其明显）。
  const releaseCurrent = useCallback(() => {
    const release = releaseRef.current
    if (release) {
      dropCanvas(release)
      releaseRef.current = null
      release()
      return
    }
    setCanvasEl(null)
    setDisplaySrc('')
    setPhase('idle')
  }, [])

  // 离开保留范围后释放位图，避免 canvas 位图随阅读进度无限累积。
  // （由 evaluate 统一驱动：保留 → 载入，不保留 → 释放。）
  // 直接同步赋值而不是放进 effect：evaluate 可能在 effect 之前就被共享节拍调用。
  releaseCurrentRef.current = releaseCurrent

  const cutImage = useCallback(
    (image: HTMLImageElement, token: number): boolean => {
      try {
        const width = image.naturalWidth
        const height = image.naturalHeight
        const pictureName = src.substring(src.lastIndexOf('/') + 1).split('?')[0].split('.')[0]
        const sliceCount = getSegmentationNum(comicId, scrambleId, pictureName)
        // 该图本就不需要还原：直接用原图（不是失败，也不要占用 canvas）。
        if (!width || !height || sliceCount <= 1 || height < sliceCount * 2) {
          setDisplaySrc(src)
          setCanvasEl(null)
          return true
        }

        const canvas = document.createElement('canvas')
        canvas.width = width
        canvas.height = height
        const context = canvas.getContext('2d')
        // 拿不到 2D 上下文是 iOS canvas 内存耗尽的典型信号：本机还原不了，交给服务端。
        if (!context) return false

        // 与旧版一致：先构建各块的 [startY, endY]，再从最后一块向前依次绘制
        const rem = height % sliceCount
        const copyHeight = Math.floor(height / sliceCount)
        const blocks: Array<[number, number]> = []
        let totalH = 0
        for (let i = 0; i < sliceCount; i++) {
          let h = copyHeight * (i + 1)
          if (i === sliceCount - 1) {
            h += rem
          }
          blocks.push([totalH, h])
          totalH = h
        }

        let destY = 0
        for (let i = blocks.length - 1; i >= 0; i--) {
          const start = blocks[i][0]
          const end = blocks[i][1]
          const sliceH = end - start
          context.drawImage(image, 0, start, width, sliceH, 0, destY, width, sliceH)
          destY += sliceH
        }

        // 校验：canvas 被静默清空时像素会全为 0。先读中心 1 个像素——
        // 常见路径只有这一次读取；中心透明时再取对角两点确认，
        // 避免把「中心本身就有透明像素」的图误判成画布失效。
        const cx = Math.floor(width / 2)
        const cy = Math.floor(height / 2)
        if (!context.getImageData(cx, cy, 1, 1).data[3]) {
          const leftTop = context.getImageData(0, 0, 1, 1).data[3]
          const rightBottom = context.getImageData(width - 1, height - 1, 1, 1).data[3]
          if (!leftTop && !rightBottom) return false
        }

        if (loadTokenRef.current !== token) return false
        // 直接挂载 canvas 元素，跳过 toDataURL 重编码，实现无损显示（兼容所有浏览器）
        setCanvasEl(canvas)
        setDisplaySrc('')
        return true
      } catch {
        return false
      }
    },
    [src, comicId, scrambleId],
  )

  // 自身几何变化（解码完成、占位换成实体）会改变保留范围，需要重算一次。
  useEffect(() => {
    evaluate()
  }, [evaluate, natW, natH])

  useEffect(() => {
    if (phase !== 'loading') return
    const token = ++loadTokenRef.current

    const bust = (u: string) => (imgKey > 0 ? `${u}${u.includes('?') ? '&' : '?'}retry=${imgKey}` : u)
    const direct = !needDescramble || servedByServer
    const activeSrc = useFallback && fallbackSrc ? fallbackSrc : src
    const url = direct && servedByServer && serverSrc ? bust(serverSrc) : bust(activeSrc)
    const externalDirect = Boolean(
      canFallback && !useFallback && !servedByServer && /^https?:\/\//i.test(activeSrc),
    )
    const directHost = externalDirect ? hostOf(activeSrc) : ''
    const image = new Image()
    image.decoding = 'async'
    // 只有需要本机 canvas 还原时才要求 CORS；普通直链展示不需要读像素，
    // 强行开 CORS 反而会让不支持 ACAO 的 CDN 图直接加载失败。
    if (!direct && /^https?:\/\//i.test(url) && !url.startsWith(window.location.origin)) {
      image.crossOrigin = 'anonymous'
    }

    const cleanup = () => {
      image.onload = null
      image.onerror = null
    }
    const abortLoad = () => {
      cleanup()
      if (!image.complete) {
        image.src = ''
      }
    }

    let directTimer = 0
    const clearDirectTimer = () => {
      if (directTimer) window.clearTimeout(directTimer)
      directTimer = 0
    }
    const fallbackNow = (timedOut: boolean) => {
      if (!canFallback || useFallback) return false
      clearDirectTimer()
      cleanup()
      if (timedOut) {
        noteDirectTimeout(directHost)
        if (!image.complete) image.src = ''
      }
      setUseFallback(true)
      return true
    }
    if (externalDirect) {
      directTimer = window.setTimeout(() => {
        if (loadTokenRef.current === token) fallbackNow(true)
      }, DIRECT_TIMEOUT_MS)
    }

    const retryOrFail = () => {
      if (retriesRef.current < 3) {
        retriesRef.current += 1
        setImgKey((k) => k + 1)
      } else {
        setPhase('error')
      }
    }

    image.onload = () => {
      clearDirectTimer()
      cleanup()
      if (externalDirect) noteDirectSuccess(directHost)
      if (loadTokenRef.current !== token) return
      const w = image.naturalWidth || 0
      const h = image.naturalHeight || 0
      if (w > 0 && h > 0) {
        setNatW(w)
        setNatH(h)
      }
      // 普通展示（不需要还原，或已切到服务端兜底通道）
      if (direct) {
        setDisplaySrc(url)
        setCanvasEl(null)
        setPhase('done')
        return
      }
      if (cutImage(image, token)) {
        setPhase('done')
        return
      }
      if (loadTokenRef.current !== token) return
      // 本机还原失败：有兜底就切到服务端通道，没有就只能继续重试。
      noteCanvasFailure()
      if (serverSrc) {
        // 只翻 useServer，让下面的加载 effect 以 serverSrc 重新走一遍管线，
        // 从而复用统一的错误处理与重试（直接塞 <img> 的话失败就没救了）。
        setUseServer(true)
        return
      }
      retryOrFail()
    }
    image.onerror = () => {
      clearDirectTimer()
      cleanup()
      if (loadTokenRef.current !== token) return
      if (fallbackNow(false)) return
      retryOrFail()
    }
    image.src = url
    return () => {
      clearDirectTimer()
      abortLoad()
    }
  }, [phase, imgKey, src, serverSrc, fallbackSrc, useFallback, canFallback, needDescramble, servedByServer, cutImage])

  // 组件卸载或换页时使进行中的任务失效，并释放持有的画布。
  useEffect(() => {
    return () => {
      loadTokenRef.current += 1
      if (releaseRef.current) {
        dropCanvas(releaseRef.current)
        releaseRef.current = null
      }
      const el = canvasElRef.current
      if (el) {
        setTimeout(() => {
          if (!el.isConnected) {
            discardedCanvases.delete(el)
            el.width = 0
            el.height = 0
          }
        }, 0)
      }
    }
  }, [])

  // 将 descramble 后的 canvas 元素直接挂载到容器，无损显示
  useEffect(() => {
    const container = canvasContainerRef.current
    if (!container || !canvasEl) return
    container.innerHTML = ''
    canvasEl.style.width = '100%'
    canvasEl.style.margin = '0 auto'
    canvasEl.style.display = 'block'
    canvasEl.style.userSelect = 'none'
    canvasEl.style.webkitUserSelect = 'none'
    container.appendChild(canvasEl)
    // 登记到模块级存活表：超出张数/字节预算时回收离视口最远的画布。
    const release = () => {
      // 这里只回退到占位态，位图清空交给下面的 effect cleanup（DOM 摘除之后）做。
      // 顺序很关键：在「还挂在页面上」的 canvas 上直接把宽高设成 0，会让它当场塌成 0 高，
      // 在两帧之间留下一次画面突变——iOS 上这一帧特别容易被看到。
      discardedCanvases.add(canvasEl)
      setCanvasEl(null)
      setDisplaySrc('')
      setPhase('idle')
    }
    releaseRef.current = release
    retainCanvas({
      release,
      bytes: canvasEl.width * canvasEl.height * 4,
      active: () => keepRef.current,
      distance: () => viewportDistance(holderRef.current),
    })
    // 解码期间可能已经滚远（长章节里很常见）：挂上时就不在保留范围内的话立刻回退，
    // 免得这张位图要等到下一次滚动才被回收。
    if (!keepRef.current) release()
    return () => {
      dropCanvas(release)
      if (releaseRef.current === release) releaseRef.current = null
      if (canvasEl.parentElement === container) container.removeChild(canvasEl)
      // 从 DOM 上摘掉之后再置零位图，让 iOS 立刻回收 canvas 显存
      //（只等 GC 不够及时，而 iOS 对 canvas 总内存有硬上限，正是「图片未解码」的根因）。
      // 只有确实被丢弃过（走过 release）的才置零，避免 StrictMode 重挂时把活的位图清掉。
      if (discardedCanvases.has(canvasEl)) {
        discardedCanvases.delete(canvasEl)
        canvasEl.width = 0
        canvasEl.height = 0
      }
    }
  }, [canvasEl])

  // 宽度上限只改样式，不再重挂 canvas：重挂会把上一步刚清空的位图又贴回去（页面变空白）。
  useEffect(() => {
    if (!canvasEl) return
    canvasEl.style.maxWidth = fullWidth ? 'none' : '900px'
  }, [canvasEl, fullWidth])

  const retry = () => {
    retriesRef.current = 0
    setImgKey(0)
    setDisplaySrc('')
    setCanvasEl(null)
    setUseServer(false)
    setPhase('idle')
  }

  // 已解码/已加载才展示实体；否则用等高占位顶住布局
  const hasBox = natW > 0 && natH > 0
  const showContent = phase === 'done' && Boolean(canvasEl || displaySrc)

  return (
    <Box
      ref={holderRef}
      sx={{
        position: 'relative',
        // 必须给 holder 确定宽度：父容器是 flex + justify-content:center，若此处为 auto，
        // 内部 width:100% 的等比占位会因宽度未定而塌陷成 0 高，造成占位与实体切换时高度突变、滚动跳顶。
        width: '100%',
        maxWidth: fullWidth ? 'none' : 900,
        mx: 'auto',
        minHeight: showContent || hasBox ? undefined : '40vh',
      }}
    >
      {showContent ? (
        canvasEl ? (
          <Box
            ref={canvasContainerRef}
            sx={{ width: '100%', aspectRatio: hasBox ? `${natW} / ${natH}` : undefined, display: 'flex', justifyContent: 'center' }}
          />
        ) : (
          <Box
            component="img"
            src={displaySrc}
            alt=""
            decoding="async"
            sx={{ display: 'block', width: '100%', maxWidth: fullWidth ? 'none' : 900, mx: 'auto', userSelect: 'none', WebkitUserSelect: 'none' }}
          />
        )
      ) : hasBox ? (
        <Box
          sx={{
            width: '100%',
            aspectRatio: `${natW} / ${natH}`,
            display: 'flex',
            alignItems: 'center',
            justifyContent: 'center',
          }}
        >
          {phase === 'error' ? (
            <Box
              onClick={retry}
              sx={{ py: 4, textAlign: 'center', color: 'text.secondary', cursor: 'pointer', '&:hover': { color: 'primary.main' } }}
            >
              <BrokenImageIcon sx={{ fontSize: 42, mb: 1 }} />
              <Typography variant="body2">图片加载失败，点击重试</Typography>
            </Box>
          ) : phase === 'loading' ? (
            <CircularProgress size={28} thickness={4} />
          ) : null}
        </Box>
      ) : phase === 'error' ? (
        <Box
          onClick={retry}
          sx={{
            py: 8,
            textAlign: 'center',
            color: 'text.secondary',
            cursor: 'pointer',
            '&:hover': { color: 'primary.main' },
          }}
        >
          <BrokenImageIcon sx={{ fontSize: 42, mb: 1 }} />
          <Typography variant="body2">图片加载失败，点击重试</Typography>
        </Box>
      ) : phase === 'loading' ? (
        <Box sx={{ py: 8, textAlign: 'center' }}>
          <CircularProgress size={28} thickness={4} />
          {needDescramble && !servedByServer && (
            <Typography variant="caption" color="text.secondary" display="block" mt={1}>
              解码中…
            </Typography>
          )}
        </Box>
      ) : null}
    </Box>
  )
}

// 属性均为原始值，浅比较即可稳定跳过未变化页面的重渲染
export default memo(DscImage)
