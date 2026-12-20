import assert from 'node:assert/strict'
import test from 'node:test'
import { createServer } from 'vite'

const server = await createServer({
  configFile: false,
  optimizeDeps: { noDiscovery: true },
  server: { middlewareMode: true, hmr: false, watch: null },
})
const { api } = await server.ssrLoadModule('/src/api.ts')
await server.close()

const path = '/api/content'
const response = (data) => Response.json({ st: 1001, data })

test('an old GET cannot replace data fetched after a write', async (t) => {
  let resolveOld
  const old = new Promise((resolve) => { resolveOld = resolve })
  const fetch = t.mock.method(globalThis, 'fetch', async () => response('new'))
  fetch.mock.mockImplementationOnce(() => old)
  const first = api.get(path)
  const duplicate = api.get(path)
  assert.equal(fetch.mock.callCount(), 1)
  await api.post('/api/settings', {})
  assert.equal(await api.get(path), 'new')
  resolveOld(response('old'))
  await Promise.all([first, duplicate])
  assert.equal(await api.get(path), 'new')
  assert.equal(fetch.mock.callCount(), 3)
})

test('aborting while reading the body does not cache an empty result', async (t) => {
  api.clearCache()
  const controller = new AbortController()
  const fetch = t.mock.method(globalThis, 'fetch', async () => response('retry'))
  fetch.mock.mockImplementationOnce(async (_, { signal }) => ({
    ok: true,
    json: async () => {
      assert.equal(signal, controller.signal)
      controller.abort()
      throw new DOMException('Aborted', 'AbortError')
    },
  }))
  await assert.rejects(api.get(path, { signal: controller.signal }), { name: 'AbortError' })
  assert.equal(await api.get(path), 'retry')
})
