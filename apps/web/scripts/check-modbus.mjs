// Drive an actual IDE served by acceptance_modbus.py. Delay real responses to
// check which edit owns the result when the user keeps typing.
import assert from 'node:assert/strict'
import { webkit } from 'playwright-core'

const origin = process.env.SRV
assert.equal(process.env.IA2_ACCEPTANCE_WEB, '1')
assert.equal(process.env.HOME, process.env.IA2_ACCEPTANCE_HOME)
assert.match(origin, /^http:\/\/127\.0\.0\.1:\d+$/)
const errors = []
const browser = await webkit.launch()

try {
  const page = await browser.newPage({ viewport: { width: 1280, height: 800 } })
  page.setDefaultTimeout(10_000)
  page.on('pageerror', error => errors.push(error.message))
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
  async function commit() {
    const reply = page.waitForResponse(r => r.url().endsWith('/api/devices/loop') && r.request().method() === 'PUT')
    await save.click()
    assert.equal((await reply).status(), 200)
    await page.waitForFunction(() => [...document.querySelectorAll('button')].some(
      b => b.textContent.trim() === 'Test & Probe' && !b.disabled))
    assert(await save.isDisabled())
  }
  async function delay(path, method, action, edit) {
    const fetched = Promise.withResolvers()
    const resume = Promise.withResolvers()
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
  await button('TCP').click()
  assert.equal(await port.inputValue(), original)
  await id.fill('255')
  await commit()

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
  await offset.fill('26')
  await delay('/api/devices/loop', 'PUT', () => save.click(), () => offset.fill('27'))
  await commit()
  assert.equal(await offset.inputValue(), '27')
  assert.deepEqual(errors, [])
  console.log('Modbus WebKit passed (range, late replies, draft navigation, edits during save)')
} finally {
  await browser.close()
}
