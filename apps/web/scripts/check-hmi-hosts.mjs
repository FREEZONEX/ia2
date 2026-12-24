// The same device-free screen runs through the IDE server and operator runtime.
import assert from 'node:assert/strict'
import { createHash } from 'node:crypto'
import { access, cp, mkdir, mkdtemp, readFile, readdir, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { setTimeout as delay } from 'node:timers/promises'
import { fileURLToPath } from 'node:url'
import { browserName, browserPath, launchBrowser } from './acceptance-browser.mjs'
import { startBackend, streamGateway } from './hmi-browser-fixture.mjs'

const web = fileURLToPath(new URL('..', import.meta.url))
const root = resolve(web, '../..')
const dist = resolve(process.argv[2] ?? join(web, 'dist'))
const binaries = resolve(process.env.CARGO_TARGET_DIR ?? join(root, 'target'), 'debug')
const suffix = process.platform === 'win32' ? '.exe' : ''
const serverBinary = resolve(process.argv[3] ?? join(binaries, 'server' + suffix))
const runtimeBinary = resolve(process.argv[4] ?? join(binaries, 'ia2-runtime' + suffix))
await Promise.all([access(serverBinary), access(runtimeBinary), access(join(dist, 'hmi.html'))])
const sandbox = await mkdtemp(join(tmpdir(), 'ia2-hmi-hosts-'))
const evidence = process.env.IA2_BROWSER_EVIDENCE_DIR && join(process.env.IA2_BROWSER_EVIDENCE_DIR, 'hmi-hosts')
const profileDir = join(sandbox, 'profile')
const resources = []
const results = { browser: browserName, executable: browserPath, dist, entries: {} }
const hash = bytes => createHash('sha256').update(bytes).digest('hex')
const node = (page, id) => page.locator(`[data-hmi-id="${id}"]`)
const button = (page, name) => page.getByRole('button', { name, exact: true })
const log = (stage, data = {}) => console.log(JSON.stringify({
  at: new Date(Date.now() + 28_800_000).toISOString().replace('Z', '+08:00'), stage, ...data,
}))

function screen(title, children) {
  return {
    version: 1, title, level: 2, grid: { w: 840, h: 440, snap: 8 },
    root: { id: 'root', type: 'group', children },
  }
}

const label = text => ({ id: 'label', type: 'text', x: 24, y: 24, w: 242, h: 30, text })
const indicator = (id, y, bind, w = 300) => ({
  id, type: 'symbol', symbol: 'indicator', x: 24, y, w, h: 24, bind,
  props: { label: bind.alarm ? 'Overflow' : 'Inlet' },
})
const tank = screen('Tank controls', [
  label('Shared tank'),
  { id: 'level', type: 'input', label: 'Tank level', x: 24, y: 64, w: 224, h: 36,
    bind: { value: 'level' }, action: { commit: { kind: 'set_value', variable: 'level', confirm: true } } },
  indicator('feedback', 110, { on: 'inlet_cmd' }),
  indicator('alarm', 144, { alarm: 'overflow' }),
  indicator('compact_feedback', 171, { on: 'inlet_cmd' }, 140),
  indicator('compact_alarm', 195, { alarm: 'overflow' }, 140),
  { id: 'details', type: 'nav', label: 'Tank details', target: 'details', x: 24, y: 232, w: 225, h: 36 },
  { id: 'trend', type: 'trend', x: 340, y: 24, w: 460, h: 206, window_s: 30,
    series: [{ variable: 'MAIN.LEVEL', label: 'Level history' }] },
  { id: 'alarms', type: 'alarmlist', x: 340, y: 250, w: 460, h: 150, max_rows: 4 },
])

async function prepareProject(name, title) {
  const project = join(profileDir, 'Documents/IA2', name)
  await mkdir(join(project, 'pous'), { recursive: true })
  // Copy only the files with no I/O. Never load a device configuration here.
  for (const file of ['tasks.toml', 'alarms.toml', 'pous/main.st']) {
    await cp(join(root, 'examples/sim_smoke', file), join(project, file))
  }
  await writeFile(join(project, 'project.toml'), `name = "${name}"\nversion = "0.1"\n`)
  const docs = join(project, 'hmi')
  await mkdir(docs)
  await writeFile(join(docs, 'tank.hmi.json'), JSON.stringify({ ...tank, title }))
  await writeFile(join(docs, 'details.hmi.json'), JSON.stringify(screen('Details', [
    label('This is the detail screen'),
    { id: 'back', type: 'nav', label: 'Back to tank', target: 'tank', x: 24, y: 64, w: 225, h: 36 },
  ])))
  return project
}

async function readJson(url, init) {
  const response = await fetch(url, init)
  assert.ok(response.ok, `${response.status} ${url}: ${response.ok ? '' : await response.text()}`)
  return response.json()
}

async function waitValue(origin, entry, expected, name = 'level') {
  const path = entry === 'ide' ? '/api/runtime/snapshot' : '/status'
  let observed
  for (let attempt = 0; attempt < 50; attempt++) {
    const data = await readJson(origin + path)
    const snapshot = entry === 'ide' ? data : data.last_snapshot
    observed = snapshot?.vars.find(variable => variable.name === name)
    if (observed && Number(observed.value) === expected) return observed
    await delay(100)
  }
  assert.fail(`${entry} did not read back ${expected}: ${JSON.stringify(observed)}`)
}

function waitFeedback(page, id, state) {
  return page.locator(`[data-hmi-id="${id}"][data-hmi-feedback="${state}"]`).waitFor()
}

function updateFeedback(snapshot, { missing = false, mapped = false, staleTrend = false } = {}) {
  return { ...snapshot, vars: snapshot.vars.flatMap(variable => {
    if (missing && variable.name === 'inlet_cmd') return []
    if (variable.name === 'overflow') return [{ ...variable, value: 'TRUE', bits: 1, numeric: 1 }]
    if ((mapped && variable.name === 'inlet_cmd') || (staleTrend && variable.name === 'level')) {
      return [{ ...variable, input: { stale: true, device: 'simulated', channel: 'DI0' } }]
    }
    return [variable]
  }) }
}

async function checkGeometry(page, id, next) {
  // Measure in one browser frame because a zoom or scan render can run
  // between separate locator geometry queries.
  const { badge, row, icon, lamp, attribution } = await node(page, id).evaluate((el, nextId) => {
    const rect = item => item?.getBoundingClientRect().toJSON()
    const source = el.querySelector('[title^="Last-known input,"]')
    const next = el.parentElement.querySelector(`[data-hmi-id="${nextId}"] [data-hmi-alarm]`)
    return {
      badge: rect(source), row: rect(el), icon: rect(next), lamp: rect(el.querySelector('svg')),
      attribution: source?.textContent,
    }
  }, next)
  assert.equal(attribution, 'Stale · simulated/DI0')
  assert.ok(badge && row && icon && lamp, 'Mapped source, its lamp and next alarm icon must be visible')
  const bottom = rect => rect.y + rect.height
  const gap = icon.y - bottom(badge)
  assert.ok(gap >= -0.05, `Mapped source covers the next alarm icon by ${-gap} CSS px`)
  assert.ok(badge.y >= row.y - 0.05 && bottom(badge) <= bottom(row) + 0.05, JSON.stringify({ badge, row }))
  assert.ok(lamp.x + lamp.width <= badge.x + 0.05, 'Source notice covers the indicator lamp')
  return { badge, row, icon, lamp, gap }
}

async function openTank(page, entry, origin) {
  if (entry === 'ide') {
    await page.goto(origin + '/?project=hmi_browser')
    await button(page, 'tank L2').click()
  } else {
    await page.goto(origin + '/hmi/tank')
  }
}

async function navigate(page, name) {
  await button(page, name).click()
}

async function setPanelTheme(page, entry, theme) {
  if (entry === 'ide') {
    await button(page, 'Appearance').click()
    await page.getByRole('menuitem', { name: theme === 'dark' ? 'Dark' : 'Light', exact: true }).click()
  } else {
    await page.getByTitle('Toggle theme', { exact: true }).click()
  }
  await page.waitForFunction(dark => document.documentElement.classList.contains('dark') === dark, theme === 'dark')
}

async function writeJourney(browser, entry, upstream, gateway) {
  const context = await browser.newContext({
    viewport: { width: 1440, height: 900 }, reducedMotion: 'reduce', hasTouch: entry === 'panel',
  })
  await context.addInitScript(() => localStorage.setItem('ia2.theme', 'dark'))
  const page = await context.newPage()
  page.setDefaultTimeout(8000)
  const receipt = results.entries[entry] = { writes: [], pageErrors: [], geometry: [], refusals: {} }
  const documents = []
  const loaded = []
  page.on('pageerror', error => receipt.pageErrors.push(String(error)))
  page.on('request', request => {
    const path = new URL(request.url()).pathname
    if (request.method() === 'POST' && (path === '/write' || path.startsWith('/api/runtime/variables/'))) {
      receipt.writes.push({ path, body: request.postDataJSON() })
    }
  })
  page.on('response', response => {
    const url = new URL(response.url())
    const document = response.request().resourceType() === 'document'
    if (url.origin !== gateway.origin || (!document && !/\.(?:js|css)$/.test(url.pathname))) return
    const file = document ? (entry === 'ide' ? 'index.html' : 'hmi.html') : url.pathname.slice(1)
    const status = response.status()
    loaded.push({ file, status })
    if (!document || status === 304) return
    documents.push(response.body().then(
      body => ({ file, status, served: hash(body) }),
      error => ({ file, status, error: String(error) }),
    ))
  })

  const input = node(page, 'level').getByRole('textbox', { name: 'Tank level' })
  const dialog = page.getByRole('dialog', { name: 'Confirm action' })
  const visibleLevel = expected => page.waitForFunction(value =>
    document.querySelector('[data-hmi-id="level"] input')?.placeholder === value, expected)
  const openConfirm = async () => {
    await input.fill('42.25')
    await input.press('Enter')
    await dialog.waitFor()
  }
  const confirm = () => button(dialog, 'Confirm').click()
  const confirmWhile = async change => {
    await openConfirm()
    const hold = gateway.holdStatus()
    try {
      await confirm()
      await Promise.race([hold.captured, delay(1500, undefined, { ref: false }).then(() => {
        throw new Error('Confirmation did not make a status request')
      })])
      await change()
    } finally {
      hold.finish()
    }
    return hold.statusRequests
  }
  const heldRefusal = async (name, change) => {
    const status = await confirmWhile(change)
    const refusal = page.getByRole('alert').filter({ hasText: 'Live connection or run changed' })
    await refusal.waitFor()
    assert.ok(status.includes(200), 'The held status response must come from the running backend')
    assert.equal(receipt.writes.length, 0)
    receipt.refusals[name] = { message: await refusal.textContent(), status }
    log(name, { entry, ...receipt.refusals[name] })
  }
  try {
    await openTank(page, entry, gateway.origin)
    await page.waitForFunction(() => document.documentElement.classList.contains('dark'))
    await visibleLevel('0')
    await waitFeedback(page, 'feedback', 'off')
    await page.getByRole('button', { name: 'Controls', exact: true, pressed: true }).waitFor()
    assert.equal(await page.getByTestId('hmi-screen').evaluate(el => el.style.transform), '')
    if (evidence) await page.screenshot({ path: join(evidence, entry + '-controls.png') })

    gateway.setSnapshot(snapshot => updateFeedback(snapshot, { missing: true }))
    await waitFeedback(page, 'feedback', 'unknown')
    assert.equal(await node(page, 'feedback').locator('[data-hmi-feedback-notice]').textContent(), 'Unknown')
    assert.ok(await node(page, 'alarm').locator('[data-hmi-alarm]').isVisible())

    gateway.setSnapshot(snapshot => updateFeedback(snapshot, { mapped: true, staleTrend: true }))
    await waitFeedback(page, 'feedback', 'stale')
    await node(page, 'trend').locator('[title^="Last-known input,"]').waitFor()
    await page.setViewportSize({ width: 920, height: 550 })
    for (const theme of ['dark', 'light']) {
      if (theme === 'light') await setPanelTheme(page, entry, theme)
      await page.waitForFunction(() => document.fonts.ready.then(() => true))
      for (const view of ['Fit', '100%']) {
        await button(page, view).click()
        await page.getByRole('button', { name: view, exact: true, pressed: true }).waitFor()
        await page.waitForFunction(selectedView => {
          const screen = document.querySelector('[data-testid="hmi-screen"]')
          const zoomLabel = document.querySelector('[aria-label="Canvas zoom"]')
          if (!screen || !zoomLabel) return false
          const scale = screen.getBoundingClientRect().width / screen.offsetWidth
          const displayed = Number.parseFloat(zoomLabel.textContent) / 100
          return selectedView === 'Fit'
            ? scale < 0.995 && Math.abs(scale - displayed) <= 0.006
            : Math.abs(scale - 1) <= 0.001
        }, view)
        const zoom = await page.getByLabel('Canvas zoom', { exact: true }).textContent()
        for (const [id, next] of [['feedback', 'alarm'], ['compact_feedback', 'compact_alarm']]) {
          receipt.geometry.push({ id, theme, view, zoom, ...await checkGeometry(page, id, next) })
        }
      }
      if (evidence) await page.screenshot({ path: join(evidence, `${entry}-${theme}-mapped.png`) })
    }
    await setPanelTheme(page, entry, 'dark')
    await page.setViewportSize({ width: 1440, height: 900 })
    gateway.setSnapshot(snapshot => snapshot)
    await waitFeedback(page, 'feedback', 'off')
    await page.waitForFunction(() => document.querySelectorAll('[data-hmi-id="trend"] polyline').length >= 2)
    const beforeTrace = await node(page, 'trend').locator('polyline').count()

    await input.fill('42.25')
    await button(page, 'Controls').click()
    await page.setViewportSize({ width: entry === 'ide' ? 920 : 480, height: 650 })
    assert.equal(await input.inputValue(), '42.25')
    const resizedTrace = await node(page, 'trend').locator('polyline').count()
    assert.ok(resizedTrace >= beforeTrace)
    await page.setViewportSize({ width: 1440, height: 900 })
    await button(page, 'Fit').click()
    assert.equal(await input.inputValue(), '42.25')
    await navigate(page, 'Tank details')
    await page.getByText('This is the detail screen', { exact: true }).waitFor()
    const history = page.waitForResponse(response =>
      new URL(response.url()).pathname === (entry === 'ide' ? '/api/runtime/history' : '/history'))
    await navigate(page, 'Back to tank')
    await visibleLevel('0')
    // A live polyline alone cannot prove that backfill worked.
    const stored = await history
    assert.equal(stored.status(), 200)
    const params = new URL(stored.url()).searchParams
    assert.equal(params.get('vars'), 'level')
    const end = Number(params.get('to_us'))
    assert.ok(end > 0 && end - Number(params.get('from_us')) <= 31_000_000)
    const recording = await stored.json()
    assert.ok(recording.run_id && recording.run_id === stored.request().headers()['x-ia2-run-id'])
    assert.ok(recording.series[0].points.length)
    await node(page, 'trend').locator('polyline').first().waitFor({ state: 'attached' })
    receipt.trend = { segmentsBeforeResize: beforeTrace, segmentsAfterResize: resizedTrace, reseeded: true }
    if (entry === 'ide') {
      await button(page, 'Arrange').click()
      await button(page, 'Controls').waitFor({ state: 'detached' })
      await node(page, 'details').click()
      await page.getByRole('complementary', { name: 'Element properties' }).waitFor()
      assert.equal(receipt.writes.length, 0)
      await button(page, 'Operate').click()
    }

    await openConfirm()
    await button(dialog, 'Cancel').click()
    assert.equal(receipt.writes.length, 0)
    receipt.cancel = { writes: receipt.writes.length }
    const staleBanner = page.getByText('Live feedback stale · waiting for a fresh scan', { exact: true })
    await openConfirm()
    gateway.mute(true)
    await staleBanner.waitFor()
    await confirm()
    const expiry = page.getByRole('alert').filter({ hasText: 'No advancing live data' })
    await expiry.waitFor()
    receipt.refusals.expiry = { message: await expiry.textContent(), writes: receipt.writes.length }
    assert.equal(receipt.writes.length, 0)
    gateway.mute(false)
    await waitFeedback(page, 'feedback', 'off')

    // Keep one card open across expiry and recovery on the same SSE stream.
    await openConfirm()
    gateway.mute(true)
    await staleBanner.waitFor()
    gateway.mute(false)
    await waitFeedback(page, 'feedback', 'off')
    await confirm()
    const interrupted = page.getByRole('alert').filter({ hasText: 'Live data was interrupted' })
    await interrupted.waitFor()
    assert.equal(receipt.writes.length, 0)
    receipt.refusals.recovered = { message: await interrupted.textContent(), writes: receipt.writes.length }

    await heldRefusal('connection', async () => {
      gateway.disconnect()
      await page.getByText('Live connection lost · values frozen', { exact: true }).waitFor()
    })
    await waitFeedback(page, 'feedback', 'off')

    await heldRefusal('run', async () => {
      // A real transport stays up while its observed run counters reset.
      // Keep status and actual runtime writes/readbacks on the backend.
      let start
      gateway.setSnapshot(snapshot => {
        start ??= snapshot
        return {
          ...updateFeedback(snapshot), scan_count: snapshot.scan_count - start.scan_count + 1,
          timestamp_us: snapshot.timestamp_us - start.timestamp_us + 1,
        }
      })
      await waitFeedback(page, 'alarm', 'on')
    })
    await waitFeedback(page, 'feedback', 'off')

    if (entry === 'ide') {
      const modeStatus = await confirmWhile(async () => {
        await button(page, 'Arrange').click()
        await button(page, 'Controls').waitFor({ state: 'detached' })
        await button(page, 'Operate').click()
        await button(page, 'Controls').waitFor()
      })
      const modeRefusal = page.getByRole('alert').filter({ hasText: 'Screen changed' })
      await modeRefusal.waitFor()
      assert.ok(modeStatus.includes(200))
      assert.equal(receipt.writes.length, 0)
      receipt.refusals.mode = { status: modeStatus, message: await modeRefusal.textContent(), writes: receipt.writes.length }
      const status = await confirmWhile(async () => {
        await button(page, 'Switch project: hmi_browser').click()
        await page.getByRole('menuitem', { name: 'hmi_aux', exact: true }).click()
        await button(page, 'Switch project: hmi_aux').waitFor()
      })
      await button(page, 'tank L2').click()
      await page.getByText('Auxiliary tank', { exact: true }).waitFor()
      assert.equal(receipt.writes.length, 0)
      assert.ok(status.includes(200))
      receipt.refusals.project = { project: 'hmi_aux', status, writes: 0 }
      await button(page, 'Switch project: hmi_aux').click()
      await page.getByRole('menuitem', { name: 'hmi_browser', exact: true }).click()
      await button(page, 'tank L2').click()
      await visibleLevel('0')
    } else {
      const status = await confirmWhile(async () => {
        await page.goBack()
        await page.getByText('This is the detail screen', { exact: true }).waitFor()
      })
      assert.ok(status.includes(200))
      assert.equal(receipt.writes.length, 0)
      receipt.refusals.screen = { screen: 'details', status, writes: 0 }
      await navigate(page, 'Back to tank')
      await visibleLevel('0')
    }

    assert.equal(receipt.writes.length, 0)
    const before = await waitValue(upstream, entry, 0)
    await openConfirm()
    // Healthy advancing scans keep this original card usable beyond the base budget.
    await delay(2200)
    const sent = page.waitForResponse(response => response.request().method() === 'POST'
      && /\/(?:write|variables\/level)$/.test(new URL(response.url()).pathname))
    await confirm()
    const written = await sent
    assert.equal(written.status(), 200)
    const { run_id } = await readJson(upstream + (entry === 'ide' ? '/api/runtime/status' : '/status'))
    assert.ok(run_id)
    assert.equal(await written.request().headerValue('x-ia2-run-id'), run_id)
    const readback = await waitValue(upstream, entry, 42.25)
    await node(page, 'alarms').getByText('Tank level high — stop the inlet').waitFor()
    const acked = page.waitForResponse(r => r.request().method() === 'POST'
      && r.url().endsWith('/alarms/level_high/ack'))
    await node(page, 'alarms').getByRole('button', { name: 'ack', exact: true }).click()
    const ack = await acked
    assert.equal(ack.status(), 200)
    assert.equal(await ack.request().headerValue('x-ia2-run-id'), run_id)
    assert.equal((await ack.json()).acked, true)
    assert.equal(receipt.writes.length, 1)
    receipt.readback = { before, after: readback, alarm: 'level_high' }
    log('readback', { entry, writes: receipt.writes, ...receipt.readback })
    receipt.loaded = loaded
    receipt.assets = [...await Promise.all(documents), ...gateway.assets]
    assert.ok(loaded.some(asset => asset.file === (entry === 'ide' ? 'index.html' : 'hmi.html')))
    assert.ok(loaded.some(asset => asset.file.endsWith('.js')))
    const verified = new Set()
    for (const asset of receipt.assets) {
      if (asset.status === 304) continue
      assert.equal(asset.status, 200, asset.file)
      asset.local = hash(await readFile(join(dist, asset.file)))
      assert.equal(asset.served, asset.local, asset.error ?? asset.file)
      verified.add(asset.file)
    }
    for (const asset of [...loaded, ...gateway.assets]) {
      assert.ok(asset.status === 200 || asset.status === 304, `${asset.file}: ${asset.status}`)
      assert.ok(verified.has(asset.file), `No verified response for ${asset.file} in this journey`)
    }
    assert.deepEqual(receipt.pageErrors, [])
  } catch (error) {
    if (evidence) await page.screenshot({ path: join(evidence, `${entry}-failure.png`), timeout: 3000 }).catch(() => {})
    throw error
  } finally {
    await context.close()
  }
}

// Generate a real mixed drawing with the IDE, then open the exact file in
// an isolated, device-free operator runtime. No fixture-specific screen IDs
// are used by the layout planner.
async function responsiveOverview(browser, ide) {
  const project = join(profileDir, 'Documents/IA2/loop_overview')
  await mkdir(join(project, 'pous'), { recursive: true })
  for (const file of ['project.toml', 'tasks.toml', 'alarms.toml', 'pous/mixer.st']) {
    await cp(join(root, 'examples/loop_overview', file), join(project, file))
  }
  const headers = { 'Content-Type': 'application/json' }
  await readJson(ide + '/api/projects/open', { method: 'POST', headers, body: JSON.stringify({ path: project }) })
  const doc = await readJson(ide + '/api/hmi/overview/generate', {
    method: 'POST', headers: { ...headers, 'X-IA2-Project': 'loop_overview' }, body: JSON.stringify({ title: 'Blend vessel' }),
  })
  const origin = await startBackend(runtimeBinary, [
    '--project-dir', project, '--state-dir', join(sandbox, 'overview-state'), '--static-dir', dist, '--bind', '127.0.0.1:0',
  ], { cwd: profileDir }, resources)
  const page = await browser.newPage({ reducedMotion: 'reduce', hasTouch: true })
  page.setDefaultTimeout(8000)
  const writes = []
  page.on('request', request => { if (request.method() === 'POST') writes.push(request.url()) })
  try {
    await page.addInitScript(() => localStorage.setItem('ia2.theme', 'dark'))
    await page.goto(origin + '/hmi/overview')
    await page.getByRole('button', { name: 'Overview', pressed: true }).waitFor()
    const field = page.getByRole('textbox', { name: 'tank_level_sp' })
    const drawing = node(page, 'card_process_flow')
    await drawing.waitFor()
    await node(page, 'alarms').getByText('Running — no active faults').waitFor()
    await page.waitForFunction(() => document.fonts.ready.then(() => true))
    await node(page, 'trend_main').locator('polyline').first().waitFor({ state: 'attached' })
    const sizes = []
    const frame = doc.root.children.find(n => n.id === 'card_process_flow')
    for (const [width, height, vertical] of [
      [1440, 980, false], [1024, 768, false], [800, 480, false], [820, 1180, true],
      [320, 640, true], [844, 390, false], [390, 844, true],
    ]) {
      await page.setViewportSize({ width, height })
      await (vertical ? page.locator('.pd') : drawing).waitFor()
      if (vertical) {
        assert.equal(await button(page, 'Pan diagram right').count(), 0)
        assert.equal(await page.locator('[data-device]').count(), 5)
        assert.equal(await page.locator('.pd').evaluate(el => el.scrollWidth - el.clientWidth), 0)
      }
      if (width === 1024 || width === 800) {
        await button(page, 'Pan diagram right').click()
        await page.getByRole('button', { name: 'Pan diagram left', disabled: false }).waitFor()
        await button(page, 'Pan diagram left').click()
      }
      const bounds = await field.boundingBox()
      const metrics = await page.getByTestId('hmi-viewport').evaluate(el => ({
        overflow: el.scrollWidth - el.clientWidth,
        visible: Array.from(el.querySelectorAll('[data-hmi-id]')).filter(item => item.getClientRects().length).length,
      }))
      for (const item of doc.root.children) {
        if (vertical && item.y >= frame.y && item.y < frame.y + frame.h) continue
        if (item.type !== 'shape' || item.bind.flow) assert.ok(await node(page, item.id).isVisible(), item.id)
      }
      assert.equal(metrics.overflow, 0)
      assert.ok(bounds.height >= 44 && bounds.width >= 44)
      sizes.push({ width, height, vertical, bounds, ...metrics })
      if (evidence) await page.screenshot({ path: join(evidence, 'overview-' + width + '.png') })
    }
    const sheet = page.locator('.pd-sheet')
    await page.locator('[data-device="flow_tank_tank_level_pct"]').tap()
    await sheet.waitFor()
    const sheetBox = await sheet.boundingBox()
    assert.ok(Math.abs(sheetBox.y + sheetBox.height - 844) < 2)
    if (evidence) await page.screenshot({ path: join(evidence, 'equipment-sheet.png') })
    const sheetInput = sheet.getByRole('textbox', { name: 'tank_level_sp' })
    const sheetApply = sheet.getByRole('button', { name: 'Apply' })
    assert.equal(await sheetApply.isDisabled(), true)
    await sheetInput.fill('53.25')
    assert.equal(await sheetApply.isDisabled(), false)
    await sheetApply.tap()
    await button(page, 'Cancel').tap()
    // Cancelling confirmation preserves the typed draft until cleared or sheet closes.
    assert.equal(await sheetInput.inputValue(), '53.25')
    await sheetInput.press('Escape')
    assert.equal(await sheetInput.inputValue(), '')
    await sheet.getByRole('button', { name: 'Close' }).tap()
    // Verify Light theme on narrow vertical overview (including WebKit inherited foreground contrast).
    await setPanelTheme(page, 'panel', 'light')
    await page.waitForFunction(() => {
      const header = document.querySelector('header span.font-medium')
      const title = document.querySelector('.pd-body strong')
      return header && title &&
        getComputedStyle(header).color === 'rgb(5, 11, 20)' &&
        getComputedStyle(title).color === 'rgb(5, 11, 20)'
    })
    assert.equal(await page.getByTestId('hmi-viewport').evaluate(el => el.scrollWidth - el.clientWidth), 0)
    if (evidence) await page.screenshot({ path: join(evidence, 'overview-390-light.png') })
    await setPanelTheme(page, 'panel', 'dark')
    await page.locator('[data-device="flow_valve_outlet_valve_open"]').tap()
    await sheet.getByText(/Read only/).waitFor()
    await sheet.getByRole('button', { name: 'Close' }).tap()
    await page.locator('[data-device="flow_pump_inlet_pump_fb"]').tap()
    await sheet.getByRole('button', { name: 'inlet_pump_cmd' }).tap()
    await button(page, 'Cancel').tap()
    await sheet.getByRole('button', { name: 'Close' }).tap()
    await button(page, 'Controls').click()
    await page.getByRole('button', { name: 'Controls', exact: true, pressed: true }).waitFor()
    await page.waitForFunction(() => {
      const btn = Array.from(document.querySelectorAll('.hmi-view-bar button')).find(b => b.textContent?.trim() === 'Controls')
      return btn && getComputedStyle(btn).borderBottomColor !== 'rgba(0, 0, 0, 0)'
    })
    if (evidence) await page.screenshot({ path: join(evidence, 'controls-390.png') })
    await button(page, 'Overview').click()
    await field.fill('53.25')
    for (const view of ['Controls', 'Fit', 'Overview']) {
      await button(page, view).click()
      assert.equal(await field.inputValue(), '53.25')
      assert.equal(await drawing.isVisible(), view === 'Fit')
      assert.equal(await page.locator('.pd').isVisible(), view === 'Overview')
    }
    assert.deepEqual(writes, [])
    const navigationWrites = writes.length
    // The sheet uses the same write contract as the full control. Exercise
    // it on the isolated tank and verify the runtime, not just the draft.
    await page.locator('[data-device="flow_tank_tank_level_pct"]').tap()
    assert.equal(await sheetInput.inputValue(), '')
    await sheetInput.fill('53.25')
    await sheetApply.tap()
    assert.deepEqual(writes, [])
    await button(page.getByRole('dialog', { name: 'Confirm action' }), 'Confirm').tap()
    const confirmed = await waitValue(origin, 'panel', 53.25, 'tank_level_sp')
    await page.waitForFunction(() => document.querySelector('.pd-sheet input')?.value === '')
    assert.deepEqual(writes, [origin + '/write'])
    results.overview = { sizes, navigationWrites, writes, confirmed }
    log('responsiveOverview', results.overview)
  } finally {
    await page.close()
  }
}

async function editJourney(browser, origin, project) {
  const page = await browser.newPage({ viewport: { width: 1440, height: 900 }, reducedMotion: 'reduce' })
  page.setDefaultTimeout(8000)
  const screenPath = '/api/hmi/tank'
  const headers = { 'X-IA2-Project': 'hmi_browser' }
  const resource = join(project, 'hmi/tank.hmi.json')
  const saved = async () => JSON.parse(await readFile(resource, 'utf8')).root.children.find(n => n.id === 'label')
  const version = async () => (await fetch(origin + screenPath, { headers })).headers.get('ETag')
  const edit = async (token, text) => {
    const response = await fetch(origin + screenPath + '/ops', {
      method: 'POST',
      headers: { ...headers, 'Content-Type': 'application/json', 'If-Match': token },
      body: JSON.stringify({ ops: [{ op: 'update_node', id: 'label', patch: { text } }] }),
    })
    assert.ok(response.ok, await response.text())
    return response.headers.get('X-IA2-Version')
  }
  const labelNode = node(page, 'label')
  const submit = async (action, expectedStatus, expectedVersion) => {
    const sent = page.waitForResponse(r => r.request().method() === 'POST' && r.url() === origin + screenPath + '/ops')
    await action()
    const response = await sent
    const requestHeaders = await response.request().allHeaders()
    const status = response.status()
    const body = await response.text()
    assert.equal(status, expectedStatus, body)
    assert.equal(requestHeaders['if-match'], expectedVersion)
    assert.equal(requestHeaders['x-ia2-project'], 'hmi_browser')
    const versionAfter = (await response.allHeaders())['x-ia2-version']
    log('edit', { status, versionBefore: expectedVersion, versionAfter, body, sent: response.request().postDataJSON() })
    return { status, versionBefore: expectedVersion, versionAfter, body }
  }
  const recover = async token => {
    await button(page, 'Reload to review').click()
    return submit(() => button(page, 'Apply retained edits').click(), 200, token)
  }
  const conflict = page.getByRole('alert').filter({ hasText: /412: Changed on disk/ })
  try {
    await openTank(page, 'ide', origin)
    await button(page, 'Arrange').click()
    await labelNode.click()
    const inspector = page.getByRole('complementary', { name: 'Element properties' })
    const text = inspector.getByRole('textbox', { name: 'text', exact: true }).first()
    const original = await version()
    assert.ok(original)
    await text.fill('Retained property draft')
    const newer = await edit(original, 'Concurrent property change')
    await labelNode.getByText('Concurrent property change').waitFor()
    assert.equal(await text.inputValue(), 'Retained property draft')
    const textConflict = await submit(() => text.press('Enter'), 412, original)
    await conflict.waitFor()
    assert.equal((await saved()).text, 'Concurrent property change')
    assert.equal(await button(page, 'Apply retained edits').count(), 0)
    const textSaved = await recover(newer)
    await labelNode.getByText('Retained property draft').waitFor()
    assert.equal((await saved()).text, 'Retained property draft')

    await button(page, 'Reload to review').waitFor({ state: 'detached' })
    const { x, y } = (await saved())
    const box = await labelNode.boundingBox()
    assert.ok(box)
    await page.mouse.move(box.x + 10, box.y + 8)
    await page.mouse.down()
    await page.mouse.move(box.x + 55, box.y + 32, { steps: 4 })
    const duringDrag = await edit(textSaved.versionAfter, 'Concurrent drag change')
    await labelNode.getByText('Concurrent drag change').waitFor()
    const dragConflict = await submit(() => page.mouse.up(), 412, textSaved.versionAfter)
    await conflict.waitFor()
    const duringConflict = await saved()
    assert.deepEqual([duringConflict.x, duringConflict.y, duringConflict.text], [x, y, 'Concurrent drag change'])
    if (evidence) await page.screenshot({ path: join(evidence, 'ide-drag-conflict.png') })
    const dragSaved = await recover(duringDrag)
    const final = await saved()
    assert.notEqual(final.x, x)
    assert.equal(final.text, 'Concurrent drag change')
    results.edits = { textConflict, textSaved, dragConflict, dragSaved, final }
  } finally {
    await page.close()
  }
}

// The refusal cases above use a gateway that deliberately edits full
// snapshots. Here the browser talks directly to the real edge.
async function panelStream(browser, panel) {
  const page = await browser.newPage()
  page.setDefaultTimeout(8000)
  const statuses = []
  const streams = []
  const errors = []
  page.on('pageerror', error => errors.push(String(error)))
  page.on('request', request => {
    const url = new URL(request.url())
    if (url.pathname === '/status') statuses.push(url.search)
    if (url.pathname === '/events') streams.push(url.search)
  })
  await page.addInitScript(() => {
    window.deltas = []
    window.lastFrame = null
    window.EventSource = class extends EventSource {
      constructor(...args) {
        super(...args)
        this.addEventListener('message', event => {
          const frame = JSON.parse(event.data)
          window.lastFrame = frame.sequence
          for (const [, row] of frame.changes ?? []) {
            if (row.name === 'level') window.deltas.push(row.value)
          }
        })
      }
    }
  })
  try {
    const first = page.waitForResponse(r => new URL(r.url()).pathname === '/status')
    const connected = page.waitForResponse(r => new URL(r.url()).pathname === '/events')
    await openTank(page, 'panel', panel)
    const coding = (await connected).headers()['content-encoding']
    assert.equal(coding, 'gzip')
    const status = await (await first).json()
    assert.equal(status.last_snapshot, undefined)
    assert.equal(status.forces, undefined)
    assert.deepEqual(Object.keys(status.retain), ['attention'])
    await waitFeedback(page, 'feedback', 'off')
    const input = node(page, 'level').getByRole('textbox', { name: 'Tank level' })
    await page.waitForFunction(() => document.querySelector('[data-hmi-id="level"] input')?.placeholder === '42.25')
    // Leave room for the write before the next periodic full frame.
    await page.waitForFunction(() => window.lastFrame && window.lastFrame % 300 < 270)
    await input.fill('12.5')
    await input.press('Enter')
    const response = page.waitForResponse(r => r.url().endsWith('/write'))
    await button(page.getByRole('dialog', { name: 'Confirm action' }), 'Confirm').click()
    const written = await response
    assert.equal(written.status(), 200)
    assert.equal(await written.request().headerValue('x-ia2-run-id'), status.run_id)
    await page.waitForFunction(() => window.deltas.includes('12.5') &&
      document.querySelector('[data-hmi-id="level"] input')?.placeholder === '12.50')
    await waitValue(panel, 'panel', 12.5)
    assert.ok(statuses.length >= 2 && statuses.every(query => query === '?view=panel'))
    assert.deepEqual(streams, ['?delta=true'])
    assert.deepEqual(errors, [])
    results.panelStream = { statuses, streams, coding, deltas: await page.evaluate(() => window.deltas) }
    log('panelStream', results.panelStream)
  } catch (error) {
    log('panelStreamError', { errors, streams, statuses, ...await page.evaluate(() => ({
      lastFrame: window.lastFrame, deltas: window.deltas,
      value: document.querySelector('[data-hmi-id="level"] input')?.placeholder,
    })) })
    throw error
  } finally {
    await page.close()
  }
}

let browser
try {
  if (evidence) await mkdir(evidence, { recursive: true })
  const project = await prepareProject('hmi_browser', 'Tank controls')
  const aux = await prepareProject('hmi_aux', 'Auxiliary tank')
  const config = join(profileDir, '.config')
  await mkdir(config)
  await writeFile(join(config, 'user-dirs.dirs'), 'XDG_DOCUMENTS_DIR="$HOME/Documents"\n')
  results.binaries = Object.fromEntries(await Promise.all([serverBinary, runtimeBinary].map(async file => [
    file, hash(await readFile(file)),
  ])))
  results.fixture = { files: await readdir(project), screen: tank }
  const ide = await startBackend(serverBinary,
    ['--bind', '127.0.0.1:0', '--demo-modbus-addr', '', '--static-dir', dist],
    { cwd: profileDir, env: {
      HOME: profileDir, IA2_HOME: process.platform === 'win32' ? profileDir : undefined, XDG_CONFIG_HOME: config, IA2_LIBRARY_DIR: join(root, 'library'),
      LSP_LAUNCHER: undefined,
    } }, resources)
  for (const path of [project, aux]) {
    await readJson(ide + '/api/projects/open', {
      method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ path }),
    })
  }
  // Start precisely the loopback project by its explicit scope.
  await readJson(ide + '/api/run', {
    method: 'POST', headers: { 'Content-Type': 'application/json', 'X-IA2-Project': 'hmi_browser' },
    body: '{}',
  })
  const panel = await startBackend(runtimeBinary,
    ['--project-dir', project, '--state-dir', join(sandbox, 'state'), '--static-dir', dist, '--bind', '127.0.0.1:0'],
    { cwd: profileDir }, resources)
  const ideGateway = await streamGateway(ide, 'ide', resources)
  const panelGateway = await streamGateway(panel, 'panel', resources)
  const status = await readJson(panel + '/status')
  results.runtime = { buildCommit: status.build_commit, project: status.project }
  browser = await launchBrowser()
  results.version = browser.version()
  log('browser', { version: results.version, executable: results.executable, ...results.runtime })
  await writeJourney(browser, 'panel', panel, panelGateway)
  await panelStream(browser, panel)
  await writeJourney(browser, 'ide', ide, ideGateway)
  await editJourney(browser, ideGateway.origin, project)
  await readJson(ide + '/api/stop', { method: 'POST', headers: { 'X-IA2-Project': 'hmi_browser' } })
  await responsiveOverview(browser, ide)
  results.status = 'PASS'
} catch (error) {
  results.status = 'FAIL'
  results.error = error.stack ?? String(error)
  throw error
} finally {
  const cleanup = [
    ...await Promise.allSettled([browser?.close()]),
    ...await Promise.allSettled(resources.reverse().map(dispose => dispose())),
  ]
  const cleanupErrors = cleanup.flatMap(step => step.status === 'rejected' ? [String(step.reason)] : [])
  if (cleanupErrors.length) {
    results.status = 'FAIL'
    results.cleanupErrors = cleanupErrors
    process.exitCode = 1
    console.error(cleanupErrors.join('\n'))
  }
  try {
    if (evidence) await writeFile(join(evidence, 'result.json'), JSON.stringify(results, null, 2) + '\n')
  } finally {
    await rm(sandbox, { recursive: true, force: true })
  }
}
