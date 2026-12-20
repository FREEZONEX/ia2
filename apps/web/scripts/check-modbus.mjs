// Drive an actual IDE served by acceptance_modbus.py. Delay real responses to
// check which edit owns the result when the user keeps typing.
import assert from 'node:assert/strict'
import { chmod, open, readFile, readdir, stat } from 'node:fs/promises'
import { join } from 'node:path'
import { deferred, launchBrowser } from './acceptance-browser.mjs'

const origin = process.env.SRV
assert.equal(process.env.IA2_ACCEPTANCE_WEB, '1')
assert.equal(process.env.HOME, process.env.IA2_ACCEPTANCE_HOME)
assert.match(origin, /^http:\/\/127\.0\.0\.1:\d+$/)
const errors = []
const browser = await launchBrowser()

try {
  const page = await browser.newPage({ viewport: { width: 1280, height: 800 } })
  page.setDefaultTimeout(10_000)
  page.on('pageerror', error => errors.push(error.message))
  page.on('response', response => {
    if (response.status() >= 500) errors.push(`${response.status()} ${new URL(response.url()).pathname}`)
  })
  await page.route('**/*', route => {
    const url = new URL(route.request().url())
    if (url.origin === origin) return route.continue()
    errors.push('external request ' + url.origin)
    return route.abort()
  })
  const button = name => page.getByRole('button', { name, exact: true })
  const field = name => page.getByLabel(name, { exact: true })
  const device = page.getByText('loop', { exact: true }).first()
  const save = button('Save changes')
  const probe = page.locator('[aria-label="Modbus probe"]')
  const add = probe.getByRole('button', { name: /Add [0-9]/ })
  const port = field('Port')
  const offset = field('Offset for feed')
  const channels = () => page.locator('[data-channel-index]').evaluateAll(inputs => inputs.map(x => x.value))
  // Force a real editor render after the native edit but before React
  // handles its input event, the same ordering as a background refresh.
  async function editAcrossRender(input, edit, expected) {
    const advanced = button('Closed-loop timing & resilience')
    const backoff = field('Reconnect backoff (ms)')
    const expanded = await backoff.isVisible()
    await advanced.evaluate(control => {
      document.addEventListener('input', () => control.click(), { capture: true, once: true })
    })
    await edit()
    assert.equal(await backoff.isVisible(), !expanded)
    assert.equal(await input.inputValue(), expected)
  }
  async function commit(shortcut = false) {
    const reply = page.waitForResponse(r => r.url().endsWith('/api/devices/loop') && r.request().method() === 'PUT')
    if (shortcut) await page.keyboard.press('Control+s')
    else await save.click()
    assert.equal((await reply).status(), 200)
    await page.waitForFunction(() => [...document.querySelectorAll('button')].some(
      b => b.textContent.trim() === 'Test & Probe' && !b.disabled))
    assert(await save.isDisabled())
  }
  async function delay(path, method, action, edit) {
    const fetched = deferred()
    const resume = deferred()
    const pattern = origin + path
    const handler = async route => {
      if (route.request().method() !== method) return route.fallback()
      const response = await route.fetch()
      fetched.resolve(response.status())
      await resume.promise
      await route.fulfill({ response })
    }
    await page.route(pattern, handler)
    try {
      await action()
      assert.equal(await fetched.promise, 200)
      await edit()
    } finally {
      resume.resolve()
      await page.unroute(pattern, handler)
    }
  }
  await page.goto(origin + '/?project=observer')
  await button('Expand Monitor').waitFor()
  if (!(await device.isVisible())) await page.getByText('Devices', { exact: true }).first().click()
  await device.click()
  const original = await port.inputValue()
  for (const value of ['65536', '1.75', '0', '']) {
    await port.fill(value)
    await port.blur()
    assert.equal(await port.inputValue(), value)
    assert(await save.isDisabled() && await button('Test & Probe').isDisabled())
  }
  await port.fill(original)
  const id = page.getByLabel(/^Unit ID/)
  await id.fill('250')
  assert(await save.isDisabled())
  await id.fill('255')
  await button('RTU (serial)').click()
  assert(await save.isDisabled())
  await page.getByLabel(/^Slave ID/).fill('17')
  await field('Serial device').fill('COM21')
  await button('TCP').click()
  await button('RTU (serial)').click()
  const serial = field('Serial device')
  assert.equal(await serial.inputValue(), 'COM21')
  await button('TCP').click()
  assert.equal(await port.inputValue(), original)
  await button('RTU (serial)').click()
  await commit(true)
  // The read-back can omit rs485: null. Switch back to the original
  // value while a real PUT is in flight and keep the cursor in the field.
  await serial.fill('COM22')
  await delay('/api/devices/loop', 'PUT', () => page.keyboard.press('Control+s'), async () => {
    await serial.press('End')
    await serial.press('Backspace')
    assert.equal(await serial.inputValue(), 'COM2')
    await editAcrossRender(serial, () => serial.press('1'), 'COM21')
    assert(await button('Test & Probe').isDisabled())
  })
  await page.getByText('Saving…', { exact: true }).waitFor({ state: 'hidden' })
  assert.equal(await serial.inputValue(), 'COM21')
  assert(await serial.evaluate(el => document.activeElement === el && el.selectionStart === el.value.length))
  assert(await save.isEnabled())
  await commit(true)
  const rtu = await (await page.request.get(origin + '/api/devices/loop')).json()
  assert.equal(rtu.transport.serial_device, 'COM21')
  assert.equal(rtu.slave_id, 17)
  assert.equal(await button('Test & Probe').count(), 1)
  await button('TCP').click()
  await port.fill(original)
  await id.fill('255')
  await commit(true)

  await button('Test & Probe').click()
  await probe.getByText('1/1 read').waitFor()
  assert.equal(await field('Probe address').count(), 0)
  await button('Read range').click()
  assert.equal(await probe.locator('tbody tr').count(), 0)
  const addr = field('Probe address')
  const count = field('Probe count')
  await addr.fill('65535')
  assert(await button('Read').isDisabled())
  await addr.fill('10')
  await count.fill('126')
  assert(await button('Read').isDisabled())
  await count.fill('125')
  await button('Read').click()
  await page.getByText('125/125 read').waitFor()
  assert.equal(await probe.locator('tbody tr').count(), 32)
  await button('Next results').click()
  await probe.getByText('reg@42', { exact: true }).waitFor()
  await field('Jump to offsets').click()
  await page.getByRole('option', { name: 'HR 106–134', exact: true }).click()
  await probe.getByText('reg@134', { exact: true }).waitFor()
  await addr.fill('22')
  assert(!(await add.isVisible()))
  await count.fill('2')
  await delay('/api/devices/loop/modbus-probe', 'POST', () => button('Read').click(), () => addr.fill('30'))
  await button('Read').click()
  await probe.getByText('reg@30', { exact: true }).waitFor()
  assert(!(await probe.getByText('reg@22', { exact: true }).isVisible()))
  await add.click()
  assert.deepEqual(await channels(), ['feed', 'hr_30', 'hr_31'])
  await page.getByText('main', { exact: true }).first().click()
  await button('Keep editing').click()
  assert.deepEqual(await channels(), ['feed', 'hr_30', 'hr_31'])
  await page.getByRole('button', { name: /^Tasks/ }).first().click()
  await button('Discard changes').click()
  await button('Read range').waitFor({ state: 'hidden' })
  await device.click()
  await offset.waitFor()
  assert.deepEqual(await channels(), ['feed'])

  await delay('/api/devices/loop', 'GET', () => button('Reload from disk').click(), () => offset.fill('25'))
  await page.getByText(/form changed while loading/).waitFor()
  assert.equal(await offset.inputValue(), '25')
  await commit()
  const filter = field('Filter channels')
  await filter.fill('25')
  await offset.fill('26')
  await delay('/api/devices/loop', 'PUT', () => save.click(),
    () => editAcrossRender(offset, () => offset.fill('27'), '27'))
  // The acknowledgement for 26 must leave the later edit visible.
  await page.getByText('Saving…', { exact: true }).waitFor({ state: 'hidden' })
  assert.equal(await offset.inputValue(), '27')
  await commit()
  await page.getByText('No matching channels.', { exact: true }).waitFor()
  await filter.clear()
  assert.equal(await offset.inputValue(), '27')
  const saved = await page.request.get(origin + '/api/devices/loop')
  assert.equal(saved.status(), 200)
  assert.equal((await saved.json()).channels[0].address, 27)

  console.log('Modbus kept serial and offset edits across concurrent renders and save replies.')

  // A second client saves after our write, before the first reply reaches
  // the editor. The older reply must not undo the newer notification.
  const endpoint = origin + '/api/devices/loop'
  const otherPort = original === '5502' ? 5503 : 5502
  await offset.fill('29')
  await delay('/api/devices/loop', 'PUT', () => save.click(), async () => {
    await port.focus()
    const current = await page.request.get(endpoint)
    const other = await current.json()
    assert.equal(other.channels[0].address, 29)
    other.channels[0].address = 30
    other.transport.port = otherPort
    const refresh = page.waitForResponse(async r => r.url() === endpoint && r.request().method() === 'GET' &&
      r.ok() && (await r.json()).channels[0].address === 30)
    const response = await page.request.put(endpoint, {
      headers: { 'X-IA2-Origin': 'cs', 'If-Match': current.headers().etag }, data: other,
    })
    assert.equal(response.status(), 200)
    assert.equal((await refresh).headers().etag, response.headers()['x-ia2-version'])
  })
  await page.getByText('Saving…', { exact: true }).waitFor({ state: 'hidden' })
  await page.waitForFunction(() => document.querySelector('[aria-label="Offset for feed"]').value === '30')
  assert(await save.isDisabled())
  assert.equal(await port.inputValue(), String(otherPort))
  assert(await port.evaluate(el => document.activeElement === el))
  await port.fill(original)
  await offset.fill('27')
  await commit()
  console.log('Modbus saved RTU edits, kept focus and retained a newer client update.')
  if (process.platform === 'win32') {
    // Only the fresh project just created by acceptance_modbus.py.
    const dir = join(process.env.IA2_ACCEPTANCE_HOME, 'Documents/IA2/observer/devices')
    const config = join(dir, 'loop.toml')
    const before = await readFile(config)
    const { mode } = await stat(config)
    await offset.fill('28')
    try {
      await chmod(config, 0o444)
      const reply = page.waitForResponse(r => r.url().endsWith('/api/devices/loop') && r.request().method() === 'PUT')
      await page.keyboard.press('Control+s')
      assert.equal((await reply).status(), 409)
      await page.getByText(/Could not save/).first().waitFor()
      assert.equal(await offset.inputValue(), '28')
      assert(await save.isEnabled())
      assert.deepEqual(await readFile(config), before)
      assert.deepEqual(await readdir(dir), ['loop.toml'])
    } finally {
      await chmod(config, mode)
    }
    // Reproduce a reader that opens the device during a save. Its handle
    // must still see the old bytes while the path names the new version.
    const reader = await open(config, 'r')
    try {
      await commit(true)
      assert.deepEqual(await reader.readFile(), before)
      assert.notDeepEqual(await readFile(config), before)
    } finally {
      await reader.close()
    }
    console.log('Modbus kept the draft and retried the save with an active reader.')
  }
  assert.deepEqual(errors, [])
  console.log('Modbus passed (range, late replies, draft navigation, edits during save)')
} finally {
  await browser.close()
}
