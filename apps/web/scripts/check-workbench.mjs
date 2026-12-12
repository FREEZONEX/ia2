// One engineering session against a private, device-free IA2 project.
import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { once } from 'node:events'
import { access, cp, mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { createInterface } from 'node:readline'
import { setTimeout as delay } from 'node:timers/promises'
import { fileURLToPath } from 'node:url'
import { webkit } from 'playwright-core'

const web = fileURLToPath(new URL('..', import.meta.url))
const root = resolve(web, '../..')
const binary = resolve(process.env.CARGO_TARGET_DIR ?? join(root, 'target'), 'debug/server')
const dist = resolve(process.argv[2] ?? join(web, 'dist'))

// Observe the editor's own WebSocket. Each request, reply and acknowledgement
// must belong to the same connection, in that order.
function observeEditorLsp(page, url) {
  const ready = Promise.withResolvers()
  const sessions = []
  page.on('websocket', socket => {
    if (socket.url() !== url) return
    const session = { requestId: null, response: null, initialized: false, closed: false }
    sessions.push(session)
    function frame(payload) {
      try { return JSON.parse(payload) } catch { return null }
    }
    socket.on('framesent', ({ payload }) => {
      const message = frame(payload)
      if (message?.jsonrpc !== '2.0') return
      if (message.method === 'initialize' && message.id != null) {
        session.requestId = message.id
        session.response = null
      }
      if (message.method === 'initialized' && message.id === undefined && session.response?.capabilities) {
        session.initialized = true
        ready.resolve(session)
      }
    })
    socket.on('framereceived', ({ payload }) => {
      const message = frame(payload)
      if (message?.jsonrpc !== '2.0' || session.requestId === null || message.id !== session.requestId) return
      const capabilities = message.result?.capabilities
      const valid = !message.error && capabilities && typeof capabilities === 'object' && !Array.isArray(capabilities)
      session.response = { id: message.id, capabilities: valid ? Object.keys(capabilities).sort() : null,
        error: message.error?.message }
    })
    socket.on('close', () => { session.closed = true })
  })
  return async () => {
    const receipt = await Promise.race([ready.promise, delay(8000, null, { ref: false })])
    assert.ok(receipt, `Editor LSP initialization failed on ${url}: ${JSON.stringify(sessions)}`)
    console.log('Editor LSP handshake', JSON.stringify({ url, ...receipt }))
  }
}

// The server uses OS Known Folders on Windows. A child HOME isolates its store on POSIX.
assert.notEqual(process.platform, 'win32', 'Run this isolated-server check on macOS or Linux')
await Promise.all([access(binary), access(join(dist, 'index.html'))])
const home = await mkdtemp(join(tmpdir(), 'ia2-workbench-'))
const project = join(home, 'Documents/IA2/sim_smoke')
let server, closed, browser
try {
  await cp(join(root, 'examples/sim_smoke'), project, { recursive: true })
  const other = join(home, 'Documents/IA2/other_project')
  await cp(project, other, { recursive: true })
  await writeFile(join(other, 'project.toml'), 'name = "other_project"\nversion = "0.1"\n')
  const config = join(home, '.config')
  await mkdir(config)
  await writeFile(join(config, 'user-dirs.dirs'), 'XDG_DOCUMENTS_DIR="$HOME/Documents"\n')
  server = spawn(binary, ['--bind', '127.0.0.1:0', '--demo-modbus-addr', '', '--static-dir', dist], {
    cwd: home, env: {
      ...process.env, HOME: home, XDG_CONFIG_HOME: config, IA2_PRINT_LISTEN_ADDR: '1',
      IA2_LIBRARY_DIR: join(root, 'library'),
      LSP_LAUNCHER: undefined, // Exercise the server's default sibling lookup.
    },
    stdio: ['ignore', 'pipe', 'inherit'],
  })
  closed = once(server, 'close')
  const lines = createInterface({ input: server.stdout, signal: AbortSignal.timeout(15000) })
  let origin
  for await (const line of lines) {
    const match = /^IA2_LISTEN_ADDR=(127\.0\.0\.1:\d+)$/.exec(line)
    if (match) { origin = 'http://' + match[1]; break }
  }
  assert.ok(origin, 'Server did not publish its loopback address')
  browser = await webkit.launch()
  console.log(`WebKit ${browser.version()} (${webkit.executablePath()}) · ${binary} · ${dist}`)
  const page = await browser.newPage({ viewport: { width: 1280, height: 800 }, reducedMotion: 'reduce' })
  page.setDefaultTimeout(8000)
  const errors = []
  let sourceWrites = 0
  page.on('request', request => {
    if (request.method() === 'PUT' && new URL(request.url()).pathname === '/api/pous/main') sourceWrites++
  })
  page.on('pageerror', error => errors.push(error.message))
  const button = name => page.getByRole('button', {name, exact: true})
  const screen = width => page.setViewportSize({width, height: 800})
  await page.goto(origin)
  const checkLsp = observeEditorLsp(page, origin.replace('http:', 'ws:') + '/api/lsp')
  await page.getByRole('button', {name: 'sim_smoke', exact: true}).click()
  await button('Expand Monitor').waitFor()
  await checkLsp()
  const sourceFile = join(project, 'pous/main.st')
  const original = await readFile(sourceFile, 'utf8')
  await page.locator('.monaco-editor .view-lines').first().click()
  await page.keyboard.press('Home')
  await page.keyboard.insertText(' ')
  await button('Unsaved changes').waitFor()
  await page.getByRole('tab', {name: 'Source'}).focus()
  await page.keyboard.press('ArrowRight')
  await page.getByRole('rowheader', {name: 'level', exact: true}).waitFor()
  await page.getByRole('tab', {name: 'Source'}).click()
  await button('Focus monitor').click()
  await page.keyboard.press('Control+s')
  assert.equal(await readFile(sourceFile, 'utf8'), original)
  await page.keyboard.press('Control+p')
  await page.getByRole('combobox', {name:'Search project resources'}).fill('main')
  await page.keyboard.press('Enter')
  await button('Save').click()
  await page.waitForFunction(() => [...document.querySelectorAll('button')].some(b => b.textContent.trim() === 'Save' && b.disabled))
  assert.notEqual(await readFile(sourceFile, 'utf8'), original)
  assert.equal(sourceWrites, 1, 'Only the explicit Save should write the source')

  await button('New POU').click()
  const name = page.getByRole('dialog').getByLabel('Name', {exact: true})
  await name.fill('draft_program')
  await page.keyboard.press('Control+b')
  await screen(767)
  assert.equal(await name.inputValue(), 'draft_program')
  await page.keyboard.press('Escape')
  await button('Show project explorer').click()
  const drawer = page.getByRole('dialog', {name:'Project explorer'})
  await drawer.getByRole('button', {name:/^Tasks\b/}).click()
  await drawer.waitFor({state:'detached'})
  const instance = page.getByRole('textbox', {name:'Instance name', exact:true}).first()
  await instance.focus()
  await instance.press('End')
  await page.keyboard.type('_unit')
  assert.equal(await instance.inputValue(), 'main_unit')
  await button('Save changes').click()
  await page.waitForFunction(() => [...document.querySelectorAll('button')].some(b => b.textContent.trim() === 'Save changes' && b.disabled))
  assert.match(await readFile(join(project, 'tasks.toml'), 'utf8'), /main_unit/)
  await screen(768)
  const observer = await browser.newPage({ viewport: { width: 1024, height: 800 }, reducedMotion: 'reduce' })
  observer.setDefaultTimeout(8000)
  observer.on('pageerror', error => errors.push(error.message))
  await observer.goto(origin)
  await observer.getByRole('button', {name:'Switch project: sim_smoke'}).click()
  await observer.getByRole('menuitem', {name:'other_project', exact:true}).click()
  await observer.getByRole('button', {name:'Switch project: other_project'}).waitFor()
  await observer.getByRole('button', {name:/^Run /}).waitFor()
  await button('Run project').click()
  const otherStop = observer.getByRole('button', {name:'Stop sim_smoke', exact:true})
  await otherStop.waitFor()
  assert.match(await otherStop.getAttribute('title'), /across all projects/)
  const headers = { 'X-IA2-Project': 'other_project', 'X-IA2-Origin': 'gui', 'Content-Type': 'application/json' }
  for (const path of ['snapshot', 'history', 'forces', 'alarms', 'alarms-journal']) {
    const read = await fetch(origin + '/api/runtime/' + path, { headers })
    assert.equal(read.status, 409, path)
  }
  const write = await fetch(origin + '/api/runtime/variables/level', {
    method: 'POST', headers, body: JSON.stringify({ value: 0 }),
  })
  assert.equal(write.status, 409)
  await observer.getByRole('button', {name:/^Tasks\b/}).first().click()
  await otherStop.waitFor()
  assert.equal(await observer.getByRole('button', {name:'Run project'}).count(), 0)
  await button('Pause').click()
  await button('Resume').waitFor()
  await button('Focus monitor').click()
  await page.getByRole('rowheader', {name:'level', exact:true}).waitFor()
  await button('Return to editor').click()
  await button('Stop controller').click()
  await page.getByText('Controller stopped', {exact:true}).waitFor()
  await observer.getByText('Controller stopped', {exact:true}).waitFor()
  await button('Run project').click()
  await observer.getByRole('button', {name:'Stop sim_smoke controller', exact:true}).click()
  await page.getByText('Controller stopped', {exact:true}).waitFor()
  await page.getByText('Device outputs unverified', {exact:true}).waitFor()
  assert.deepEqual(errors, [])
  console.log('Editor draft, mobile navigation, saved task instance, local Run/Pause/Stop and cross-project Stop verified.')
} finally {
  try { await browser?.close() } finally {
    server?.kill()
    if (closed) await closed
    await rm(home, {recursive: true, force: true})
  }
}
