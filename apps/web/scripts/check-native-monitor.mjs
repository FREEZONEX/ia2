// The private server is already running the device-free native_writes project.
// A real scanner, HTTP server, SSE subscriber and per-connection LSP are required.
import assert from 'node:assert/strict'
import { mkdir } from 'node:fs/promises'
import { resolve } from 'node:path'
import { launchBrowser } from './acceptance-browser.mjs'
import { checkLanguageService } from './check-native-lsp.mjs'

const origin = process.env.SRV
assert.equal(process.env.IA2_ACCEPTANCE_WEB, '1')
assert.equal(process.env.HOME, process.env.IA2_ACCEPTANCE_HOME)
assert.match(origin, /^http:\/\/127\.0\.0\.1:\d+$/)
const errors = []
const browser = await launchBrowser()
try {
  const page = await browser.newPage({ viewport: { width: 1640, height: 1300 } })
  page.setDefaultTimeout(12_000)
  const subscriptions = []
  page.on('response', response => {
    if (new URL(response.url()).pathname === '/api/events') {
      subscriptions.push(response.headers()['content-encoding'])
    }
  })
  page.on('pageerror', error => errors.push(error.message))
  await page.route('**/*', route => {
    const url = new URL(route.request().url())
    if (url.origin === origin) return route.continue()
    errors.push('external request ' + url.origin)
    return route.abort()
  })
  await page.addInitScript(() => {
    // Count actual frames, then suppress one delivery without closing
    // the TCP connection. All bytes still come from the private server.
    const stream = window.streamCheck = { full: 0, deltas: 0, drop: false, dropped: false, recovery: 0 }
    window.EventSource = class extends EventSource {
      constructor(url, options) {
        super(url, options)
        const endpoint = new URL(url, location.href)
        if (endpoint.pathname !== '/api/events') return
        this.addEventListener('message', event => {
          const packet = JSON.parse(event.data)
          if (packet.type === 'snapshot_delta') {
            stream.deltas++
            if (stream.drop) {
              event.stopImmediatePropagation()
              stream.drop = false
              stream.dropped = true
            }
          } else if (packet.type === 'snapshot') {
            stream.full++
            if (stream.dropped && !endpoint.searchParams.has('delta')) stream.recovery++
          }
        })
      }
    }
    localStorage.setItem('ia2.shell.v.v4', JSON.stringify({ editor: 20, monitor: 80 }))
  })
  await page.goto(origin + '/?project=native_writes', { waitUntil: 'domcontentloaded' })
  const headers = { 'X-IA2-Project': 'native_writes', 'X-IA2-Origin': 'gui' }
  const status = await page.request.get(origin + '/api/runtime/status', { headers })
  const { run_id } = await status.json()
  assert.ok(run_id)
  const monitor = page.getByRole('region', { name: 'Monitor' })
  const row = name => monitor.locator('tr').filter({ has: page.locator('th[title="left.' + name + '"]') })
  await row('Sample').locator('polyline').first().waitFor({ state: 'attached' })
  for (const [name, text] of Object.entries({
    DayMark: 'D#2024-02-29', Delay: '1.25 ms', Sample: '-0.15625',
    Outside: '9007199254740993', Low: '-9007199254740993', MaxExact: '9007199254740991',
    LabelText: '"$52A0$6599$T"', Flags: '16#FE0012AB',
  })) {
    const input = row(name).getByRole('textbox')
    if (['Outside', 'Low', 'Sample'].includes(name)) assert.equal(await input.inputValue(), text)
    else await row(name).getByText(text, { exact: true }).first().waitFor()
  }
  for (const name of ['Outside', 'Low']) {
    assert.equal(await row(name).locator('polyline').count(), 0, name + ' precision loss')
  }
  assert.ok(await row('MaxExact').locator('polyline').count())
  // Static capabilities must match the command decoder and governance.
  await page.locator('.monaco-editor .view-line').first().waitFor()
  assert.equal(await row('Fixed').locator('input').count(), 0)
  assert.equal(await row('Fixed').getByRole('button', { name: 'Force left.Fixed' }).count(), 0)
  assert.equal(await row('Running').getByRole('button', { name: 'Toggle left.Running' }).count(), 0)
  await row('Running').getByRole('button', { name: 'Force left.Running' }).waitFor()

  const write = async (name, value, expected, sent = value | 0, applied = expected | 0) => {
    const input = row(name).getByRole('textbox')
    await input.fill(String(value))
    const received = page.waitForResponse(r => r.url().endsWith('/api/runtime/variables/left.' + name))
    await input.press('Enter')
    const receipt = await received
    assert.equal(receipt.status(), 200)
    assert.equal(await receipt.request().headerValue('x-ia2-run-id'), run_id)
    assert.equal(receipt.request().postDataJSON().value, sent)
    assert.equal((await receipt.json()).value, applied)
    await page.waitForFunction(({ name, expected }) =>
      document.querySelector('[aria-label="Value for left.' + name + '"]')?.value === String(expected),
      { name, expected })
  }
  // Integers pass through the editor and JSON without ever becoming JS numbers.
  await write('Outside', '18446744073709551614', '18446744073709551614',
    'ULINT#18446744073709551614', 'ULINT#18446744073709551614')
  await write('Low', '-9223372036854775808', '-9223372036854775808',
    'LINT#-9223372036854775808', 'LINT#-9223372036854775808')
  await write('Sample', '1.0000000000000002', '1.0000000000000002',
    'LREAL#1.0000000000000002', 'LREAL#1.0000000000000002')
  await write('WideFlags', '16#FFFFFFFFFFFFFFFE', '16#FFFFFFFFFFFFFFFE',
    'LWORD#16#FFFFFFFFFFFFFFFE', 'LWORD#16#FFFFFFFFFFFFFFFE')
  const force = page.waitForResponse(r => r.url().endsWith('/api/runtime/forces/left.Outside'))
  await row('Outside').getByRole('button', { name: 'Force left.Outside' }).click()
  const pinned = await force
  assert.equal(pinned.status(), 200)
  assert.equal(await pinned.request().headerValue('x-ia2-run-id'), run_id)
  assert.equal((await pinned.json()).value, 'ULINT#18446744073709551614')
  const unforce = page.waitForResponse(r => r.url().endsWith('/api/runtime/forces/left.Outside'))
  await row('Outside').getByRole('button', { name: 'Unforce left.Outside' }).click()
  assert.equal((await unforce).status(), 200)
  await write('Guarded', '9007199254740993', '9007199254740992',
    'ULINT#9007199254740993', 'ULINT#9007199254740992')
  await monitor.getByText(/Runtime applied 9007199254740992 .*requested 9007199254740993/).waitFor()
  await write('Count', 4_000_000_000, 4_000_000_000)
  await row('Echo').getByText('4000000000', { exact: true }).waitFor()
  await write('Capped', 4_000_000_000, 3_000_000_000)
  await monitor.getByText(/Runtime applied 3000000000 .*requested 4000000000/).waitFor()
  if (process.env.IA2_BROWSER_EVIDENCE_DIR) {
    await mkdir(process.env.IA2_BROWSER_EVIDENCE_DIR, { recursive: true })
    await page.screenshot({ path: resolve(process.env.IA2_BROWSER_EVIDENCE_DIR, 'native-monitor.png') })
  }

  await checkLanguageService(page)

  await page.waitForFunction(() => window.streamCheck.deltas >= 3)
  assert.ok(subscriptions.includes('gzip'), JSON.stringify(subscriptions))
  console.log('Decoded live gzip events before EOF.')
  const beforeLoss = await page.evaluate(() => {
    window.streamCheck.drop = true
    return window.streamCheck
  })
  assert.equal(beforeLoss.recovery, 0)
  await page.waitForFunction(() => window.streamCheck.dropped && window.streamCheck.recovery > 0)
  await row('Echo').getByText('4000000000', { exact: true }).waitFor()
  await write('Narrow', 37, 37)
  console.log('Restored a full snapshot after one omitted delivery.', await page.evaluate(() => window.streamCheck))

  // Hold an actual edit in transit. Replace the program with one using
  // exactly the same variable names, then release the delayed request.
  const edit = origin + '/api/runtime/variables/left.Count'
  let release
  const gate = new Promise(resolve => { release = resolve })
  await page.route(edit, async route => { await gate; await route.continue() }, { times: 1 })
  const arrival = page.waitForRequest(edit)
  const refusal = page.waitForResponse(edit)
  const count = row('Count').getByRole('textbox')
  await count.fill('42')
  await count.press('Enter')
  await arrival
  const replacement = await page.request.post(origin + '/api/run', { data: {}, headers })
  release()
  assert.equal(replacement.status(), 200)
  const successor = (await replacement.json()).run_id
  assert.ok(successor && successor !== run_id)
  const stale = await refusal
  assert.equal(await stale.request().headerValue('x-ia2-run-id'), run_id)
  assert.equal(stale.status(), 409)
  await page.waitForFunction(() =>
    document.querySelector('[aria-label="Value for left.Count"]')?.value === '0')
  const latest = await page.request.get(origin + '/api/runtime/snapshot', {
    headers: { ...headers, 'X-IA2-Run-Id': successor },
  })
  const frame = await latest.json()
  assert.equal(frame.run_id, successor)
  assert.equal(frame.vars.find(v => v.name === 'left.Count').value, '0')

  // The last live trip must survive Stop, then disappear on a clean run.
  const owned = { ...headers, 'X-IA2-Run-Id': successor }
  const injected = await page.request.post(origin + '/api/runtime/inject-scan-stall', {
    data: { stall_ms: 25 }, headers: owned,
  })
  assert.equal(injected.status(), 200)
  const alarm = monitor.getByRole('alert').filter({ hasText: 'scan watchdog' })
  await alarm.filter({ hasText: 'Normal output phase inhibited' }).first().waitFor()
  const active = await page.request.get(origin + '/api/runtime/status', { headers: owned })
  const { timer } = await active.json()
  assert.equal(timer.watchdog.misses.length, 5)
  async function inspectTrip(stopped) {
    const trigger = monitor.getByRole('button', {
      name: stopped ? 'Last scan watchdog' : 'Scan timing and Modbus diagnostics',
    })
    await trigger.press('Enter')
    const dialog = page.getByRole('dialog', { name: stopped ? 'Last scan watchdog' : 'Scan timing' })
    const table = dialog.getByRole('table', { name: 'Missed deadlines' })
    await table.waitFor()
    assert.equal(await table.getByRole('rowheader').count(), 5)
    for (const miss of timer.watchdog.misses) {
      const header = page.getByRole('rowheader', { name: '#' + miss.scan_count, exact: true })
      const row = table.getByRole('row').filter({ has: header })
      const values = await row.getByRole('cell').evaluateAll(cells => cells.map(c => c.title))
      assert.deepEqual(values, [miss.start_delay_ns + ' ns', miss.duration_ns + ' ns'])
    }
    assert.equal(await dialog.getByText('Observed rate').count(), stopped ? 0 : 1)
    if (!stopped && timer.windows_priority != null) {
      await dialog.getByText('+' + timer.windows_priority, { exact: true }).first().waitFor()
    }
    assert.ok(await dialog.evaluate(el => el.scrollWidth <= el.clientWidth + 1))
    if (process.env.IA2_BROWSER_EVIDENCE_DIR) {
      const name = stopped ? 'watchdog-stopped.png' : 'watchdog-live.png'
      await page.screenshot({ path: resolve(process.env.IA2_BROWSER_EVIDENCE_DIR, name) })
    }
    await page.keyboard.press('Escape')
    await dialog.waitFor({ state: 'detached' })
  }
  await alarm.filter({ hasText: "The run changed before the request arrived (409)" }).first().waitFor()
  await monitor.getByRole('button', { name: 'Dismiss command message' }).click()
  await alarm.filter({ hasText: 'Normal output phase inhibited' }).first().waitFor()
  assert.doesNotMatch(await alarm.first().innerText(), /Write left.Count/)
  await inspectTrip(false)
  const stopped = await page.request.post(origin + '/api/stop', { data: {}, headers: owned })
  assert.equal(stopped.status(), 200)
  await alarm.filter({ hasText: 'inhibited before shutdown' }).first().waitFor()
  const retired = await page.request.get(origin + '/api/runtime/status', { headers: owned })
  const receipt = (await retired.json()).teardown
  assert.equal(receipt.pending, false)
  assert.equal(receipt.watchdog_tripped, true)
  assert.match(receipt.latch_reason, /^scan watchdog/)
  assert.deepEqual(receipt.timer.watchdog, timer.watchdog)
  await inspectTrip(true)
  const restarted = await page.request.post(origin + '/api/run', { data: {}, headers })
  assert.equal(restarted.status(), 200)
  assert.notEqual((await restarted.json()).run_id, successor)
  await alarm.first().waitFor({ state: 'detached' })
  await monitor.getByRole('button', { name: 'Scan timing and Modbus diagnostics' }).click()
  const newTiming = page.getByRole('dialog', { name: 'Scan timing' })
  await newTiming.getByText('Observed rate').waitFor()
  assert.equal(await newTiming.getByRole('table', { name: 'Missed deadlines' }).count(), 0)
  await page.keyboard.press('Escape')
  console.log('Matched all five watchdog rows before and after Stop and cleared them on restart.')
  console.log('Displayed the active and retired latch and cleared it on the next run.')
  assert.deepEqual(errors, [])
  console.log('Live monitor, run replacement, access, exact 64-bit writes, forces, clamping, numeric gaps, calendar display and cross-file LSP navigation passed.')
} finally {
  await browser.close()
}
