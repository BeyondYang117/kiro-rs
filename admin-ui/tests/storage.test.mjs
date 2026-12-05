import test from 'node:test'
import assert from 'node:assert/strict'

test('admin credentials are cleared from old stores, remain in memory, and disappear on reload', async () => {
  const local = new Map([['adminApiKey', 'legacy-test-value']])
  const session = new Map([['adminApiKey', 'legacy-session-value']])
  globalThis.window = {
    localStorage: { removeItem: key => local.delete(key) },
    sessionStorage: { removeItem: key => session.delete(key) },
  }
  const { storage } = await import('../src/lib/storage.ts?first')
  assert.equal(local.has('adminApiKey'), false)
  assert.equal(session.has('adminApiKey'), false)
  assert.equal(storage.getApiKey(), null)
  storage.setApiKey('synthetic-test-value')
  assert.equal(storage.getApiKey(), 'synthetic-test-value')
  assert.equal(local.size + session.size, 0)
  const reloaded = await import('../src/lib/storage.ts?reload')
  assert.equal(reloaded.storage.getApiKey(), null)
  storage.removeApiKey()
  assert.equal(storage.getApiKey(), null)
})

test('disabled browser storage does not prevent memory-only login', async () => {
  globalThis.window = new Proxy({}, { get() { throw new Error('disabled') } })
  const { storage } = await import('../src/lib/storage.ts?disabled')
  storage.setApiKey('synthetic')
  assert.equal(storage.getApiKey(), 'synthetic')
  storage.removeApiKey()
})
