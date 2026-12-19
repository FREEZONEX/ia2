// Only the private native_faults copy launched by scripts/ia2_local.py is edited.
import assert from 'node:assert/strict'
import { execFile } from 'node:child_process'
import { mkdir } from 'node:fs/promises'
import { basename, join } from 'node:path'
import { promisify } from 'node:util'
import { launchBrowser } from './acceptance-browser.mjs'

const { SRV: origin, HOME: home, IA2_BROWSER_EVIDENCE_DIR: evidence } = process.env
assert.equal(process.env.IA2_ACCEPTANCE_WEB, '1')
assert.equal(home, process.env.IA2_ACCEPTANCE_HOME)
assert.match(basename(home), /^ia2-local-.+$/)
assert.match(origin, /^http:\/\/127\.0\.0\.1:\d+$/)
const project = 'native_faults'
const headers = { 'X-IA2-Project': project, 'X-IA2-Origin': 'gui' }
const errors = []
const browser = await launchBrowser()
const page = await browser.newPage({ viewport: { width: 1460, height: 980 } })
page.setDefaultTimeout(10_000)
if (evidence) await mkdir(evidence, { recursive: true })
const button = name => page.getByRole('button', { name, exact: true })
const stack = page.getByRole('list', { name: 'Call stack' })
const frame = name => stack.getByRole('button', { name })
const inspectFault = async () => {
  await stack.or(button('Show call stack')).first().waitFor()
  if (await button('Show call stack').isVisible()) await button('Show call stack').click()
  await stack.waitFor()
}
const edit = async (path, change) => {
  const url = origin + '/api/pous/' + path
  const before = await page.request.get(url, { headers })
  assert.equal(before.status(), 200)
  const { source } = await before.json()
  const data = change(source)
  assert.notEqual(data, source)
  const saved = await page.request.put(url, {
    headers: { ...headers, 'Content-Type': 'text/plain', 'If-Match': before.headers().etag }, data,
  })
  assert.equal(saved.status(), 200, await saved.text())
}
const simulate = name => promisify(execFile)('cs', [
  '--server', origin, '--project', project, 'sim', 'run', join(home, project, 'scenarios', name + '.toml'),
], { timeout: 12_000 })
const cursor = text => page.waitForFunction(text => {
  const editor = document.querySelector('.monaco-editor')
  const current = editor?.querySelector('.current-line-exact')?.parentElement
  const row = Array.from(editor?.querySelectorAll('.view-line') ?? [])
    .find(line => line.textContent.replace(/\s/g, '').includes(text))
  return row && current && row.style.top === current.style.top &&
    editor.querySelector('.inputarea:focus, .native-edit-context:focus')
}, text)
try {
  page.on('pageerror', error => errors.push(error.message))
  await page.route('**/*', route => {
    if (new URL(route.request().url()).origin === origin) return route.continue()
    errors.push('external request ' + route.request().url())
    return route.abort()
  })
  await page.goto(origin + '/?project=' + project, { waitUntil: 'domcontentloaded' })
  await page.locator('.monaco-editor .view-line').first().waitFor()
  await simulate('bounds')
  await inspectFault()
  await page.getByText('4 outside 1..3', { exact: true }).waitFor()
  await frame(/SampleChannel/).click()
  await cursor('scaled:=10+Ratio(')
  if (evidence) await page.screenshot({ path: join(evidence, 'fault-bounds.png') })
  await simulate('action')
  await frame(/Summary.*Publish/).click()
  assert.equal(await page.getByText('4 outside 1..3', { exact: true }).count(), 0)
  await page.getByText('Publish · #0', { exact: true }).waitFor()
  if (evidence) await page.screenshot({ path: join(evidence, 'fault-action.png') })
  await simulate('diagrams')
  await page.getByText('DINT#120 / DINT#0', { exact: true }).waitFor()
  // A new document has neither the original SSE event nor a held frame.
  const report = await (await page.request.get(origin + '/api/runtime/status', { headers })).json()
  assert.ok(!report.running && report.scan_count > 0 && report.teardown.project === project)
  await page.reload({ waitUntil: 'domcontentloaded' })
  await inspectFault()
  await page.getByText('DINT#120 / DINT#0', { exact: true }).waitFor()
  await page.getByText('Last published scan #' + report.scan_count, { exact: true }).waitFor()
  const row = page.getByRole('region', { name: 'Monitor' }).getByRole('row').filter({ hasText: 'windowCount' })
  await row.waitFor()
  assert.equal(await row.locator('input').count(), 0)
  await frame(/Inspection.*evaluate.*checkWindow/).click()
  const instance = page.getByTitle('FB instance name', { exact: true })
  await instance.waitFor()
  assert.equal(await instance.inputValue(), 'checkWindow')
  if (evidence) await page.screenshot({ path: join(evidence, 'fault-ld.png') })
  await frame(/QualityCheck.*threshold/).click()
  await page.waitForFunction(() => document.querySelector('input[title="FB instance name"]')?.value === 'sampleGate')
  assert.equal(await instance.inputValue(), 'sampleGate')
  if (evidence) await page.screenshot({ path: join(evidence, 'fault-fbd.png') })
  await frame(/MetricGate.*Calculate/).click()
  await page.getByText('Calculate · #0', { exact: true }).waitFor()
  await simulate('ratio')
  await page.getByText('DINT#18 / DINT#0', { exact: true }).waitFor()
  assert.equal(await page.getByText('DINT#120 / DINT#0', { exact: true }).count(), 0)
  await frame(/SampleChannel/).click()
  await cursor('scaled:=10+Ratio(')
  await page.getByRole('tab', { name: 'Variables', exact: true }).click()
  await frame(/Ratio.*ratio:3:26/).click()
  await cursor('raw/width')
  if (evidence) await page.screenshot({ path: join(evidence, 'fault-stack.png') })
  // An emoji precedes the operator. Inserting at the selected UTF-16
  // column distinguishes the exact slash from a neighbouring character.
  await page.keyboard.insertText('HERE')
  await page.locator('.monaco-editor .view-line').filter({ hasText: /HERE\// }).waitFor()
  await frame(/Ratio.*ratio:3:26/).click()
  await page.getByText(/Save or revert your edits/).first().waitFor()
  await button('Unsaved changes').waitFor()
  await frame(/Acquisition/).click()
  await button('Keep editing').click()
  await button('Unsaved changes').waitFor()
  await frame(/Acquisition/).click()
  await button('Discard changes').click()
  await cursor('channels[active](position')
  await edit('ratio', s => '(* New source revision *)\n' + s)
  await frame(/Ratio.*ratio:3:26/).click()
  await page.getByText(/source changed since this run/).first().waitFor()
  await page.locator('.monaco-editor .view-line').filter({ hasText: /channels\[active\]\(/ }).waitFor()
  // No successful snapshot or intermediate running render is required.
  await edit('main', s => s.replace('divisor : DINT := 3', 'divisor : DINT := 0'))
  const start = await page.request.post(origin + '/api/run', { headers, data: {} })
  assert.equal(start.status(), 200, await start.text())
  await frame(/Ratio.*ratio:4:26/).click()
  await cursor('raw/width')
  await page.getByText('No scan was published', { exact: true }).waitFor()
  assert.equal(await page.getByText(/Last (published )?scan #/).count(), 0)
  await page.getByText('DINT#18 / DINT#0', { exact: true }).waitFor()
  await button('Focus monitor').click()
  await stack.getByRole('button').first().click()
  await cursor('raw/width')
  assert.deepEqual(errors, [])
  console.log('Followed LD, FBD, SFC and ST callers, protected drafts and rejected a stale source.')
} catch (error) {
  console.error(errors, (await page.locator('body').innerText()).slice(-1700))
  if (evidence) await page.screenshot({ path: join(evidence, 'fault-failure.png') })
  throw error
} finally {
  await browser.close()
}
