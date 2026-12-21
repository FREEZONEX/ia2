// The peer in acceptance_modbus.py changes the actual FC03 response on return.
import assert from 'node:assert/strict'
import { mkdir, unlink, writeFile } from 'node:fs/promises'
import { basename, join } from 'node:path'
import { deferred, launchBrowser } from './acceptance-browser.mjs'

const { SRV: origin, HOME: home, IA2_BROWSER_EVIDENCE_DIR: evidence } = process.env
assert.equal(process.env.IA2_ACCEPTANCE_WEB, '1')
assert.equal(home, process.env.IA2_ACCEPTANCE_HOME)
assert.match(basename(home), /^ia2-local-.+$/)
assert.match(origin, /^http:\/\/127\.0\.0\.1:\d+$/)

const firstPoll = deferred()
const stream = deferred()
const browser = await launchBrowser()
try {
  const page = await browser.newPage({ viewport: { width: 580, height: 496 } })
  const errors = []
  page.setDefaultTimeout(10_000)
  page.on('pageerror', error => errors.push(error.message))
  let offline = false
  const status = r => r.url() === origin + '/status?view=panel'
  let releasedAt
  let recheckedAt
  const runs = new Set()
  const posts = []
  await page.route('**/*', async route => {
    const url = new URL(route.request().url())
    if (url.origin !== origin) return route.abort()
    if (url.pathname === '/events') await stream.promise
    if (status(route.request())) {
      if (releasedAt === undefined) {
        // Hold a real fault reply longer than the coalescing window.
        // The next successful FC03 and its diagnostics need time to arrive.
        const response = await route.fetch()
        await new Promise(resolve => setTimeout(resolve, 250))
        await unlink(join(home, 'pause-reads'))
        releasedAt = performance.now()
        return route.fulfill({ response })
      }
      recheckedAt ??= performance.now()
    }
    if (url.pathname.startsWith('/alarms')) runs.add(route.request().headers()['x-ia2-run-id'])
    if (url.pathname.endsWith('/ack') && route.request().method() === 'POST') {
      posts.push(url.pathname)
      if (posts.length === 1) {
        // The runtime applies the ACK. Lose its reply, then require the
        // panel to read back the result without issuing a second command.
        const applied = await route.fetch()
        assert.equal(applied.status(), 200)
        assert.ok((await applied.json()).acked)
        return route.fulfill({ status: 504, body: 'Acknowledgement response lost' })
      }
    }
    if (url.pathname === '/alarms' && route.request().method() === 'GET') {
      await firstPoll.promise
      if (offline) return route.fulfill({ status: 503, body: 'Alarm refresh paused' })
    }
    return route.continue()
  })

  const pane = page.locator('[data-hmi-id="current"]')
  const button = name => pane.getByRole('button', { name, exact: true })
  const rows = pane.getByRole('listitem').filter({ hasText: 'Level above' })
  async function acknowledge() {
    const message = await rows.first().getByText(/Level above/).innerText()
    const ack = rows.filter({ hasText: message }).getByRole('button', { name: 'ack', exact: true })
    const description = await ack.evaluate(el => el.getAttribute('aria-describedby')
      .split(' ').map(id => document.getElementById(id)?.textContent).join(' '))
    assert.ok(description.includes(message))
    assert.match(description, /awaiting ack/)
    const expected = posts.length + 1
    await ack.click()
    await ack.waitFor({ state: 'detached' })
    assert.equal(posts.length, expected)
  }

  async function turn(direction, range) {
    await button(direction + ' alarms').click()
    await pane.getByText(range, { exact: true }).waitFor()
  }

  // Hold the live stream so this fault is visible only to status. A
  // second read must confirm recovery before the normal two-second poll.
  const fault = page.getByTitle('Check I/O · loop (Inputs stale)', { exact: true })
  const [first] = await Promise.all([
    page.waitForResponse(status),
    page.goto(origin + '/hmi/level', { waitUntil: 'commit' }),
  ])
  const [recovered] = await Promise.all([
    page.waitForResponse(status, { timeout: 1500 }),
    fault.waitFor(),
  ])
  assert.ok((await first.json()).device_health[0].modbus.consecutive_failures)
  const failures = (await recovered.json()).device_health[0].modbus.consecutive_failures
  const gap = Math.round(recheckedAt - releasedAt)
  assert.ok(gap >= 150, `Recheck came only ${gap} ms after releasing the first response`)
  assert.equal(failures, 0, `Recheck after ${gap} ms still had ${failures} FC03 failures`)
  await fault.waitFor({ state: 'hidden' })
  console.log(`Modbus HMI recovered after FC03 exception without a snapshot (recheck after ${gap} ms)`)
  await pane.getByText('Loading alarms…', { exact: true }).waitFor()
  firstPoll.resolve()
  await rows.first().waitFor()
  assert.equal(await rows.count(), 2)
  await turn('Next', '3–4 / 5')
  // Status and the first alarm page arrive before the live stream. Opening
  // it must leave the current page in place and unlock the same run.
  assert.ok(await button('ack').first().isDisabled())
  stream.resolve()
  await pane.getByTitle('Acknowledge', { exact: true }).first().waitFor()
  await turn('Next', '5–5 / 5')
  assert.ok(await button('Next alarms').isDisabled())
  assert.equal(await rows.count(), 1)
  await turn('Previous', '3–4 / 5')
  await turn('Previous', '1–2 / 5')
  assert.ok(await button('Previous alarms').isDisabled())

  offline = true
  await pane.getByRole('alert').waitFor()
  assert.equal(await rows.count(), 2)
  assert.ok(await button('ack').first().isDisabled())
  offline = false
  await pane.getByRole('alert').waitFor({ state: 'detached' })
  await acknowledge()
  await rows.getByText('Active · acknowledged', { exact: true }).first().waitFor()
  assert.equal(await pane.getByRole('alert').count(), 0)
  await writeFile(join(home, 'returned'), '1', { flag: 'wx' })
  await rows.getByText('Returned · awaiting ack', { exact: true }).nth(1).waitFor()
  if (evidence) {
    await mkdir(evidence, { recursive: true })
    await page.screenshot({ path: join(evidence, 'modbus-alarms-returned.png') })
  }
  // Removing both rows from the last page must return to the first page.
  await turn('Next', '3–4 / 4')
  await acknowledge()
  await acknowledge()
  await button('Previous alarms').waitFor({ state: 'hidden' })
  await acknowledge()
  await acknowledge()
  await pane.getByText('No standing alarms', { exact: true }).waitFor()
  assert.equal(new Set(posts).size, 5)
  assert.equal(posts.length, 5)
  assert.equal(runs.size, 1)
  assert.ok([...runs][0])
  assert.deepEqual(errors, [])
  console.log('Modbus HMI verified five acknowledgements across three pages')
} finally {
  stream.resolve()
  firstPoll.resolve()
  await browser.close()
}
