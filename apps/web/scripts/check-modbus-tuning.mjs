// Configure a private station in the IDE. acceptance_modbus.py runs the saved
// project on both hosts and checks what actually reached the software peer.
import assert from 'node:assert/strict'
import { mkdir } from 'node:fs/promises'
import { basename, join } from 'node:path'
import { launchBrowser } from './acceptance-browser.mjs'

const { SRV: origin, HOME: home, IA2_BROWSER_EVIDENCE_DIR: evidence } = process.env
assert.equal(process.env.IA2_ACCEPTANCE_WEB, '1')
assert.equal(home, process.env.IA2_ACCEPTANCE_HOME)
assert.match(basename(home), /^ia2-local-.+$/)
assert.match(origin, /^http:\/\/127\.0\.0\.1:\d+$/)
const unit = process.argv[2]
assert.ok(['0', '255'].includes(unit))
if (evidence) await mkdir(evidence, { recursive: true })

const browser = await launchBrowser()
try {
  const page = await browser.newPage({ viewport: { width: 1024, height: 640 } })
  const errors = []
  const saves = []
  page.setDefaultTimeout(10_000)
  page.on('pageerror', error => errors.push(error.message))
  page.on('request', request => {
    if (request.method() === 'PUT') saves.push(new URL(request.url()).pathname)
  })
  await page.route('**/*', route => new URL(route.request().url()).origin === origin
    ? route.continue() : route.abort())

  const field = name => page.getByLabel(name, { exact: true })
  const button = name => page.getByRole('button', { name, exact: true })
  const save = button('Save changes')
  const id = page.getByLabel(/^Unit ID/)
  const scale = page.getByRole('checkbox', { name: /Linear engineering scaling/ })
  const bit = page.getByRole('checkbox', { name: /Packed register bit/ })
  async function openDevice() {
    await button('Expand Monitor').waitFor()
    const device = page.getByText('loop', { exact: true }).first()
    if (!(await device.isVisible())) await page.getByText('Devices', { exact: true }).first().click()
    await device.click()
    await field('Filter channels').waitFor()
  }
  async function select(name, option) {
    await field(name).click()
    await page.getByRole('option', { name: option, exact: true }).click()
  }
  async function blocked(message) {
    await page.getByText(message).first().waitFor()
    assert(await save.isDisabled())
    await page.keyboard.press('Control+s')
    assert.deepEqual(saves, [])
  }

  await page.goto(origin + '/?project=observer')
  await openDevice()
  // The horizontal scrollbar may be far below the first visible channel.
  const columns = page.locator('.ia2-channel-scroll')
  const left = button('Scroll channel columns left')
  const right = button('Scroll channel columns right')
  await right.click()
  await page.waitForFunction(() => document.querySelector('.ia2-channel-scroll').scrollLeft > 0)
  assert(await columns.evaluate(box => {
    const row = box.querySelector('tbody tr')
    const name = row.cells[0].getBoundingClientRect()
    const tune = row.cells[6].querySelector('button').getBoundingClientRect()
    const area = box.getBoundingClientRect()
    return name.left >= area.left - 1 && name.right <= tune.left && tune.right <= area.right + 1
  }))
  await left.click()
  await page.waitForFunction(() => document.querySelector('.ia2-channel-scroll').scrollLeft < 1)
  await id.fill('254')
  await blocked(/Use ID 1–247/)
  await id.fill(unit)
  // Losing focus must not remove a row before Tab or a click is delivered.
  const filter = field('Filter channels')
  const first = field('Channel name 1')
  await filter.fill('flowIn')
  await first.fill('inlet')
  await page.keyboard.press('Tab')
  assert.match(await page.locator(':focus').getAttribute('aria-label'), /^(Area|Offset) for inlet$/)
  await first.fill('tempIn')
  await blocked(/Duplicate channel name/)
  await filter.fill('flowOut')
  await button('Show channel 1').click()
  await page.waitForFunction(() => document.activeElement?.getAttribute('aria-label') === 'Channel name 1')
  assert.equal(await first.inputValue(), 'tempIn')
  await first.fill('flowIn')
  await filter.fill('flowIn')
  await first.fill('inlet')
  await button('Tune inlet').click()
  await scale.check()
  await first.fill('flowIn')
  await filter.clear()
  assert(await bit.isDisabled())
  await field('Raw maximum').fill('0')
  await blocked(/Scaling needs a numeric register/)
  await field('Raw maximum').fill('20000')
  await field('Engineering minimum').fill('87.5')
  await field('Engineering maximum').fill('-12.5')
  await button('Tune flowOut').click()
  await scale.check()
  await field('Engineering minimum').fill('-12.5')
  await field('Engineering maximum').fill('87.5')
  await field('Write deadband').fill('-1')
  await blocked(/Enter a non-negative deadband/)
  await field('Write deadband').fill('0.125')
  await select('Stop / Trip failsafe', 'Custom safe value')
  await field('Custom safe value').fill('12.5')
  await select('Stop / Trip failsafe', 'Hold last output')
  await select('Stop / Trip failsafe', 'Custom safe value')
  assert.equal(await field('Custom safe value').inputValue(), '12.5')

  // Cancelling an unusable link and reversing the permission change
  // must leave the original write policy intact, including on the wire.
  await select('Access for flowOut', 'read-only')
  const dialog = page.waitForEvent('dialog')
  const attempt = save.click()
  const warning = await dialog
  await warning.dismiss()
  await attempt
  assert.match(warning.message(), /main\.flowOut.*flowOut/)
  assert.deepEqual(saves, [])
  await select('Access for flowOut', 'write')
  assert.equal(await field('Custom safe value').inputValue(), '12.5')
  assert.equal(await field('Write deadband').inputValue(), '0.125')
  await button('Tune flagIn').click()
  await bit.check()
  assert(await scale.isDisabled())
  await field('Packed register bit').fill('16')
  await blocked(/Choose bit 0/)
  await field('Packed register bit').fill('15')
  await button('Tune maskOut').click()
  await bit.check()
  await field('Packed register bit').fill('5')
  await select('Type for maskOut', 'u32 (2reg)')
  await select('Type for maskOut', 'u16')
  assert.equal(await field('Packed register bit').inputValue(), '5')
  await select('Type for tempIn', 'f32 (2reg)')
  await blocked(/whole-number offset from 0 to 65534/)
  await field('Offset for tempIn').fill('65534')
  await select('Word order for tempIn', 'DCBA')
  await select('Type for tempOut', 'f32 (2reg)')
  await select('Word order for tempOut', 'BADC')
  await field('Offset for tempOut').fill('1011')
  await blocked(/both write HR 1012/)
  // The pinned name must not obscure the register area beside the offset.
  assert(await field('Area for tempOut').evaluate(area => {
    const name = area.closest('tr').cells[0].getBoundingClientRect()
    return area.getBoundingClientRect().left >= name.right - 1
  }))
  if (evidence) await page.screenshot({ path: join(evidence, 'modbus-overlap.png') })
  await button('Show channel 5').click()
  await page.waitForFunction(() => document.activeElement?.getAttribute('aria-label') === 'Offset for tempOut')
  await field('Offset for tempOut').fill('1010')

  const reply = page.waitForResponse(r => r.request().method() === 'PUT' && r.url() === origin + '/api/devices/loop')
  // A saved device refreshes the project and its link targets. Don't
  // unload the document while WebKit is dispatching those requests.
  const refresh = ['hmi', 'project/variables', 'iomap', 'tasks'].map(async path => {
    const response = await page.waitForResponse(origin + '/api/' + path)
    assert.equal(response.status(), 200)
    await response.finished()
  })
  await page.keyboard.press('Control+s')
  assert.equal((await reply).status(), 200)
  await Promise.all(refresh)
  await page.getByText('Unsaved changes', { exact: true }).waitFor({ state: 'hidden' })
  await page.reload()
  await openDevice()
  assert.equal(await id.inputValue(), unit)
  assert.equal(await field('Offset for tempIn').inputValue(), '65534')
  await button('Tune flowOut').click()
  assert.equal(await field('Engineering minimum').inputValue(), '-12.5')
  assert.equal(await field('Custom safe value').inputValue(), '12.5')
  assert.equal(await field('Write deadband').inputValue(), '0.125')
  await button('Tune maskOut').click()
  assert.equal(await field('Packed register bit').inputValue(), '5')
  assert(await save.isDisabled())
  assert.deepEqual(saves, ['/api/devices/loop'])
  assert.deepEqual(errors, [])
} finally {
  await browser.close()
}
