// Exercise composition in installed Chromium channels against a private ST copy.
import assert from 'node:assert/strict'
import { mkdir, readFile } from 'node:fs/promises'
import { basename, join } from 'node:path'
import { launchBrowser } from './acceptance-browser.mjs'

const { SRV: origin, HOME: home, IA2_BROWSER_EVIDENCE_DIR: evidence } = process.env
assert.equal(process.env.IA2_ACCEPTANCE_WEB, '1')
assert.equal(home, process.env.IA2_ACCEPTANCE_HOME)
assert.match(basename(home), /^ia2-local-.+$/)
assert.match(origin, /^http:\/\/127\.0\.0\.1:\d+$/)
const file = join(home, 'native_writes', 'pous', 'station.st')
const before = await readFile(file, 'utf8')
assert.ok(before.startsWith('\uFEFF(* 液位 🧪 *)\r\n'))
if (evidence) await mkdir(evidence, { recursive: true })

const browser = await launchBrowser()
const page = await browser.newPage({ viewport: { width: 1366, height: 768 } })
const errors = []
const writes = []
page.setDefaultTimeout(10_000)
page.on('pageerror', e => errors.push(e.message))
page.on('request', req => {
  if (req.method() === 'PUT') writes.push(new URL(req.url()).pathname)
})
const press = key => page.keyboard.press(key)
const line = page.locator('.monaco-editor .view-line').first()
const visible = text => page.waitForFunction(text =>
  document.querySelector('.monaco-editor .view-line')?.textContent.replace(/\s/g, '') === text, text)
try {
  const input = await page.context().newCDPSession(page)
  const compose = text => input.send('Input.imeSetComposition', {
    text, selectionStart: text.length, selectionEnd: text.length,
  })
  await page.goto(origin + '/?project=native_writes')
  await line.click()
  await press(process.platform === 'darwin' ? 'Meta+ArrowRight' : 'End')

  // The compiler counts the BOM in the first line. Monaco hides it.
  // Delete at the diagnostic to check the exact column, including the emoji.
  await page.keyboard.insertText('?')
  const issues = page.getByTitle('Toggle ST compiler problems drawer')
  await issues.click()
  const issue = page.getByRole('button', { name: /P0001.*Unexpected character/ })
  await issue.getByText('line 1:' + before.indexOf('\r'), { exact: true }).waitFor()
  await issue.click()
  await page.locator('.monaco-editor .inputarea:focus, .monaco-editor .native-edit-context:focus').waitFor()
  await press('Delete')
  await issues.waitFor({ state: 'hidden' })
  await visible('(*液位🧪*)')

  // Rapid replacement and cancellation used to leave part of the input
  // after END_PROGRAM. Verify the entire file after the real save.
  await compose('quxiao')
  await compose('取消')
  await compose('')
  await page.keyboard.type('(* ')
  await compose('liu')
  await compose('liuliang')
  await compose('流量')
  await page.keyboard.insertText('流量控制器')
  await page.keyboard.insertText('・')
  await compose('りゅうりょう')
  await compose('流量調整')
  await page.keyboard.insertText('流量調整弁')
  await page.keyboard.insertText(' ')
  const added = '(* 流量控制器・流量調整弁 *)'
  const display = '(*液位🧪*)(*流量控制器・流量調整弁*)'
  await visible(display)
  assert.equal(await readFile(file, 'utf8'), before)
  const saved = page.waitForResponse(r => r.request().method() === 'PUT' && r.url().endsWith('/api/pous/station'))
  await press('Control+s')
  const response = await saved
  assert.equal(response.status(), 200, await response.text())
  const expected = before.replace('\r\n', added + '\r\n')
  assert.deepEqual(await readFile(file), Buffer.from(expected))
  await page.reload()
  await visible(display)
  if (evidence) await page.screenshot({ path: join(evidence, 'st-composition.png') })
  assert.deepEqual(writes, ['/api/pous/station'])
  assert.deepEqual(errors, [])
  console.log('Verified ST composition, first-line diagnostics, UTF-8 BOM and CRLF on disk.')
} catch (error) {
  if (evidence) await page.screenshot({ path: join(evidence, 'st-composition-failure.png') })
  throw error
} finally {
  await browser.close()
}
