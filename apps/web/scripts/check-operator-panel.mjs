// One operator journey against a private runtime with no devices.
import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { once } from 'node:events'
import { access, copyFile, mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { createInterface } from 'node:readline'
import { fileURLToPath } from 'node:url'
import { webkit } from 'playwright-core'

const web = fileURLToPath(new URL('..', import.meta.url))
const root = resolve(web, '../..')
const dist = resolve(process.argv[2] ?? join(web, 'dist'))
const runtime = resolve(process.env.CARGO_TARGET_DIR ?? join(root, 'target'), 'debug',
  process.platform === 'win32' ? 'ia2-runtime.exe' : 'ia2-runtime')
await Promise.all([access(runtime), access(join(dist, 'hmi.html'))])
const dir = await mkdtemp(join(tmpdir(), 'ia2-operator-'))
let child, closed, browser
try {
  const project = join(dir, 'tank')
  await mkdir(join(project, 'pous'), { recursive: true })
  await mkdir(join(project, 'hmi'))
  for (const file of ['project.toml', 'tasks.toml', 'pous/main.st']) {
    await copyFile(join(root, 'examples/sim_smoke', file), join(project, file))
  }
  await writeFile(join(project, 'hmi/tank.hmi.json'), JSON.stringify({
    version: 1, name: 'tank', title: 'Tank', level: 2, grid: { w: 1280, h: 800, snap: 8 },
    root: { id: 'root', type: 'group', children: [{
      id: 'level', type: 'input', label: 'Tank level', x: 32, y: 32, w: 200, h: 36,
      bind: { value: 'level' }, action: { commit: { kind: 'set_value', variable: 'level', confirm: true } },
    }] },
  }))

  child = spawn(runtime, ['--project-dir', project, '--state-dir', join(dir, 'state'),
    '--static-dir', dist, '--bind', '127.0.0.1:0'], {
    env: { ...process.env, IA2_PRINT_LISTEN_ADDR: '1' }, stdio: ['ignore', 'pipe', 'inherit'],
  })
  closed = once(child, 'close')
  const lines = createInterface({ input: child.stdout, signal: AbortSignal.timeout(15_000) })
  let origin
  for await (const line of lines) {
    const address = /^IA2_LISTEN_ADDR=(127\.0\.0\.1:\d+)$/.exec(line)
    if (address) { origin = 'http://' + address[1]; break }
  }
  assert.ok(origin, 'runtime did not publish its loopback address')
  browser = await webkit.launch()
  console.log(`WebKit ${browser.version()} (${webkit.executablePath()}) · ${runtime} · ${dist}`)
  const page = await browser.newPage({ viewport: { width: 800, height: 480 }, hasTouch: true })
  const writes = []
  page.on('request', request => {
    if (request.method() === 'POST' && request.url() === origin + '/write') writes.push(request)
  })
  await page.goto(origin + '/hmi/tank')
  const input = page.locator('[data-hmi-id="level"] input')
  await page.waitForFunction(() => document.querySelector('[data-hmi-id="level"] input')?.placeholder === '0')
  await input.fill('23.75')
  await page.getByRole('button', { name: 'Controls', exact: true }).tap({ timeout: 5000 })
  await page.setViewportSize({ width: 480, height: 600 })
  assert.equal(await input.inputValue(), '23.75')
  const bounds = await input.boundingBox()
  assert.ok(bounds.height >= 44 && bounds.width >= 44, 'setpoint needs a touch-sized target')
  await input.press('Enter')
  const dialog = page.getByRole('dialog')
  await dialog.getByRole('button', { name: 'Cancel' }).waitFor()
  await page.keyboard.press('Shift+Tab')
  assert.equal(await dialog.getByRole('button', { name: 'Confirm' }).evaluate(el => el === document.activeElement), true)
  await page.keyboard.press('Escape')
  await dialog.waitFor({ state: 'detached' })
  assert.equal(writes.length, 0)
  await input.fill('23.75')
  await input.press('Enter')
  await page.setViewportSize({ width: 1024, height: 768 })
  await dialog.getByRole('button', { name: 'Confirm' }).tap()
  await page.waitForFunction(async () => {
    const status = await (await fetch('/status')).json()
    return status.last_snapshot?.vars.some(v => v.name === 'level' && Number(v.value) === 23.75)
  })
  assert.equal(writes.length, 1)
  console.log('Operator setpoint survived resize. Cancel sent nothing. Confirm wrote 23.75 once.')
} finally {
  try { await browser?.close() } finally {
    child?.kill()
    if (closed) await closed
    await rm(dir, { recursive: true, force: true })
  }
}
