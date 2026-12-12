// Exercise the real server, editor, SSE and scroll path on an isolated machine.
// Report latency without imposing a frame budget tied to the host or display.
import assert from 'node:assert/strict'
import { mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { webkit } from 'playwright-core'
import { startBackend } from './hmi-browser-fixture.mjs'

assert.notEqual(process.platform, 'win32', 'Run this isolated-server check on macOS or Linux')
const web = fileURLToPath(new URL('..', import.meta.url))
const target = process.env.CARGO_TARGET_DIR ?? resolve(web, '../../target')
const binary = resolve(process.argv[2] ?? join(target, 'release/server'))
const dist = resolve(process.argv[3] ?? join(web, 'dist'))
const home = await mkdtemp(join(tmpdir(), 'ia2-monitor-'))
const cleanup = []
try {
  const base = await startBackend(binary, ['--bind', '127.0.0.1:0', '--demo-modbus-addr', '', '--static-dir', dist], {
    cwd: home, env: { HOME: home, XDG_CONFIG_HOME: home, XDG_DATA_HOME: home, LSP_LAUNCHER: undefined },
  }, cleanup)
  const project = join(home, 'Scope')
  for (const dir of ['devices', 'edges', 'pous']) await mkdir(join(project, dir), { recursive: true })
  const vars = Array.from({ length: 1000 }, (_, i) => 'sample_' + String(i + 1).padStart(4, '0'))
  const source = [
    'PROGRAM main', 'VAR', ...vars.map(name => `  ${name} : INT;`), 'END_VAR',
    ...vars.map(name => `  ${name} := ${name} + 1;`), 'END_PROGRAM', '',
  ].join('\n')
  await writeFile(join(project, 'project.toml'), 'name="Scope"\nversion="0.1"\n')
  await writeFile(join(project, 'tasks.toml'),
    '[[tasks]]\nname="scan"\ninterval_ms=10\npriority=1\n[[programs]]\ninstance="main"\nprogram="main"\ntask="scan"\n')
  await writeFile(join(project, 'pous/main.st'), source)
  await writeFile(join(project, 'iomap.toml'), 'mappings=[]\n')

  async function post(path, body = {}) {
    const result = await fetch(base + '/api/' + path, {
      method: 'POST', body: JSON.stringify(body),
      headers: { 'Content-Type': 'application/json', 'X-IA2-Project': 'Scope', 'X-IA2-Origin': 'gui' },
    })
    assert.equal(result.status, 200, await result.text())
  }
  await post('projects/open', { path: project })
  const browser = await webkit.launch()
  cleanup.push(() => browser.close())
  const page = await browser.newPage({ viewport: { width: 1440, height: 960 }, reducedMotion: 'reduce' })
  page.setDefaultTimeout(15_000)
  const errors = []
  page.on('pageerror', error => errors.push(error.message))
  await page.goto(base + '/?project=Scope')
  await page.locator('.monaco-editor').first().waitFor()
  await post('run')
  const region = page.getByRole('region', { name: 'Monitor' })
  await region.locator('table tbody th').first().waitFor()
  await region.getByRole('button', { name: 'Focus monitor' }).click()
  await page.waitForTimeout(1400)
  const table = region.locator('table')
  const mounted = await table.locator('tbody th').count()
  const stats = await table.evaluate(async element => {
    const port = element.parentElement
    const times = []
    const start = performance.now()
    let last = start
    while (last - start < 2500) {
      await new Promise(resolve => requestAnimationFrame(resolve))
      const now = performance.now()
      times.push(now - last)
      port.scrollTop = (now - start) / 2500 * port.scrollHeight
      last = now
    }
    times.sort((a, b) => a - b)
    return { frames: times.length, elapsedMs: last - start, p95Ms: times[Math.floor(times.length * 0.95)], maxMs: times.at(-1) }
  })
  console.log(JSON.stringify({ webkit: browser.version(), mounted, ...stats }))
  await table.locator('th[title="sample_1000"]').waitFor()
  // Baseline mode is only for collecting timings against earlier releases.
  if (!process.argv.includes('--measure-only')) {
    assert.ok(mounted > 0 && mounted < 100)
    const editor = region.getByLabel('Value for sample_1000')
    await editor.fill('4870')
    await table.evaluate(t => { t.parentElement.scrollTop = 0 })
    await table.locator('th[title="sample_0001"]').waitFor()
    assert.equal(await editor.inputValue(), '4870')
    await editor.press('Escape')
    await region.getByLabel('Search variables').fill('sample_0872')
    await table.locator('th[title="sample_0872"]').waitFor()
    assert.equal(await table.locator('tbody th').count(), 1)
  }
  await post('stop')
  if (!process.argv.includes('--measure-only')) {
    await region.getByText(/Last scan #/).waitFor()
    assert.equal(await region.getByLabel('Value for sample_0872').count(), 0)
  }
  assert.deepEqual(errors, [])
} finally {
  try {
    for (const close of cleanup.reverse()) await close()
  } finally {
    await rm(home, { recursive: true, force: true })
  }
}
