// 清理旧版前端可能残留的 Service Worker 与离线缓存；当前应用不使用 SW。
self.addEventListener('install', (event) => {
  self.skipWaiting()
  event.waitUntil(Promise.resolve())
})
self.addEventListener('activate', (event) => {
  event.waitUntil(
    (async () => {
      if ('caches' in self) {
        const keys = await caches.keys()
        await Promise.all(keys.map((key) => caches.delete(key)))
      }
      await self.clients.claim()
      await self.registration.unregister()
    })(),
  )
})
