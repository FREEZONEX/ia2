// The temporary screen and isolated scanner come from native_receipts.py.
import assert from 'node:assert/strict'
import { launchBrowser } from './acceptance-browser.mjs'

assert.equal(process.env.IA2_ACCEPTANCE_WEB, '1')
assert.equal(process.env.HOME, process.env.IA2_ACCEPTANCE_HOME)
assert.match(process.argv[2], /^127\.0\.0\.1:\d+$/)
const origin = 'http://' + process.argv[2]
const browser = await launchBrowser()
try {
  const page = await browser.newPage()
  const errors = []
  page.on('pageerror', error => errors.push(error.message))
  page.setDefaultTimeout(8000)
  await page.addInitScript(() => {
    window.mirrored = []
    window.EventSource = class extends EventSource {
      constructor(...args) {
        super(...args)
        this.addEventListener('message', event => {
          for (const [, row] of JSON.parse(event.data).changes ?? []) {
            if (row.name === 'Mirrored') window.mirrored.push(row.value)
          }
        })
      }
    }
  })
  await page.goto(origin + '/hmi/ownership', { waitUntil: 'domcontentloaded' })
  const check = value => page.waitForFunction(expected =>
    Object.entries(expected).every(([id, text]) =>
      document.querySelector(`[data-hmi-id="${id}"]`)?.textContent.trim() === text),
  { source: value, spare: '0', copy: value, absent: '—', ambiguous: '—' })
  await check('7')
  for (const value of [13, 16]) {
    const response = await page.request.post(origin + '/write', {
      headers: { 'X-IA2-Origin': 'gui' }, data: { name: 'MÜHLE_ΟΣ.value', value },
    })
    assert.equal(response.status(), 200)
    await check(String(value))
  }
  assert.ok(await page.evaluate(() => window.mirrored.length > 0))
  assert.deepEqual(errors, [])
  console.log('Verified distinct instance ownership, unknown and ambiguous names across deltas.')
} finally {
  await browser.close()
}
