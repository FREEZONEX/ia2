// The IDE and standalone scanner are independent loopback processes.
// Only the SSH transport is replaced. Browser events carry live edge frames.
import assert from 'node:assert/strict'
import { webkit } from 'playwright-core'

const origin = process.env.SRV
assert.equal(process.env.IA2_ACCEPTANCE_WEB, '1')
assert.equal(process.env.HOME, process.env.IA2_ACCEPTANCE_HOME)
assert.match(origin, /^http:\/\/127\.0\.0\.1:\d+$/)
const root = origin + '/api/edges/fixture'
const headers = { 'X-IA2-Project': 'native_writes' }
const browser = await webkit.launch()
try {
  const page = await browser.newPage({ viewport: { width: 1640, height: 1300 } })
  page.setDefaultTimeout(8000)
  const errors = []
  page.on('pageerror', error => errors.push(error.message))
  await page.route('**/*', route => {
    const url = new URL(route.request().url())
    if (url.origin === origin || (url.hostname === '127.0.0.1' && url.pathname === '/events')) {
      return route.continue()
    }
    errors.push('external request ' + url.origin)
    return route.abort()
  })
  const status = await page.request.get(root + '/status?view=panel', { headers })
  assert.equal(status.status(), 200)
  const { run_id } = await status.json()
  assert.ok(run_id)
  await page.addInitScript(() => {
    window.EventSource = class extends EventSource {
      constructor(url, options) {
        super(url, options)
        if (new URL(url, location.href).pathname === '/events') {
          this.addEventListener('message', event => {
            const frame = JSON.parse(event.data)
            if (frame.run_id) window.edgeRun = frame.run_id
          })
        }
      }
    }
  })
  await page.goto(origin + '/?project=native_writes', { waitUntil: 'domcontentloaded' })
  await page.getByTitle('fixture.invalid', { exact: true }).click()
  const attach = page.getByRole('button', { name: 'Attach', exact: true })
  const detach = page.getByRole('button', { name: 'Detach', exact: true })
  const connect = async () => {
    await page.evaluate(() => { window.edgeRun = null })
    const pending = page.waitForResponse(root + '/attach')
    await attach.click()
    const result = await pending
    assert.equal(result.status(), 200)
    assert.match(await result.request().headerValue('if-match'), /^"[a-f0-9]{64}"$/)
    const receipt = await result.json()
    assert.ok(receipt.attachment_id)
    await detach.waitFor()
    await page.waitForFunction(id => window.edgeRun === id, run_id)
    await page.getByText('Remote values · read only').waitFor()
    return receipt.attachment_id
  }
  const first = await connect()
  // Another client drops this listener. The attached tab must see the
  // local mutation and return to its own IDE feed.
  const external = await page.request.post(root + '/detach?attachment_id=' + first, { headers })
  assert.equal(external.status(), 200)
  await attach.waitFor()
  const second = await connect()
  assert.notEqual(first, second)
  const receipt = page.waitForResponse(root + '/detach?attachment_id=' + second)
  await detach.click()
  assert.equal((await receipt).status(), 200)
  await attach.waitFor()
  const state = await page.request.get(root + '/attachment', { headers })
  assert.equal((await state.json()).attached, false)
  assert.deepEqual(errors, [])
  console.log('WebKit remote run identity, external detach, reconnect and conditional detach passed.')
} finally {
  await browser.close()
}
