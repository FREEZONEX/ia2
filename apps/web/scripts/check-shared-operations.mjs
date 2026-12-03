// CLI and native panel share the device-free runtime and each other's receipts.
import assert from "node:assert/strict"
import { spawn, spawnSync } from "node:child_process"
import { randomUUID } from "node:crypto"
import { once } from "node:events"
import { appendFileSync, createWriteStream } from "node:fs"
import { access, cp, mkdir, mkdtemp, rm, writeFile } from "node:fs/promises"
import { join, resolve } from "node:path"
import { createInterface } from "node:readline"
import { setTimeout as sleep } from "node:timers/promises"
import { fileURLToPath } from "node:url"
import { webkit } from "playwright-core"

const web = fileURLToPath(new URL("..", import.meta.url))
const root = resolve(web, "../..")
const dist = resolve(process.argv[2] ?? join(web, "dist"))
const evidence = process.argv[3] ? resolve(process.argv[3]) : null
const target = resolve(process.env.IA2_OPERATION_BIN_DIR ?? join(process.env.CARGO_TARGET_DIR ?? join(root, "target"), "debug"))
const bin = (name) => join(target, process.platform === "win32" ? `${name}.exe` : name)
const runtime = bin("ia2-runtime")
const csBin = bin("cs")
const group = "/api/runtime/operations/cycle"
const resource = "runtime/operations/cycle"
await Promise.all([access(runtime), access(csBin), access(join(dist, "hmi.html"))])
const scratch = resolve(process.env.IA2_OPERATION_TMP ?? join(root, "target/operation-panel-tmp"))
await mkdir(scratch, { recursive: true })
if (evidence) await mkdir(evidence, { recursive: true })
const dir = await mkdtemp(join(scratch, "ia2-shared-ops-"))
const observed = []
const stamp = () => new Date(Date.now() + 8 * 3600_000).toISOString().replace("Z", "+08:00")
const note = (name, data) => {
  if (evidence) appendFileSync(join(evidence, "observations.jsonl"), JSON.stringify({ time: stamp(), name, data }) + "\n")
}
const wait = async (predicate, message) => {
  const end = Date.now() + 8000
  do {
    const result = await predicate()
    if (result) return result
    await sleep(25)
  } while (Date.now() < end)
  throw new Error(message)
}

let child, closed, browser, origin
const diagnostics = []
const pages = []
try {
  const project = join(dir, "project")
  await cp(join(root, "examples/operation_smoke"), project, { recursive: true })
  const runtimeEvents = evidence ? createWriteStream(join(evidence, "runtime.log")) : process.stderr
  child = spawn(runtime, [
    "--project-dir", project,
    "--state-dir", join(dir, "state"),
    "--static-dir", dist,
    "--bind", "127.0.0.1:0",
  ], { env: { ...process.env, IA2_PRINT_LISTEN_ADDR: "1" }, stdio: ["ignore", "pipe", "pipe"] })
  closed = once(child, "close")
  child.stderr.pipe(runtimeEvents, { end: evidence !== null })
  const lines = createInterface({ input: child.stdout, signal: AbortSignal.timeout(15_000) })
  for await (const line of lines) {
    note("runtime_stdout", line)
    const match = /^IA2_LISTEN_ADDR=(127\.0\.0\.1:\d+)$/.exec(line)
    if (match) { origin = `http://${match[1]}`; break }
  }
  assert.ok(origin, "runtime must publish its loopback address")
  note("build", { origin, runtime, cs: csBin, project, dist })
  const cli = (args, body, exit = 0) => {
    const full = ["--server", origin, "--project", "operation_smoke", "--json", ...args]
    const result = spawnSync(csBin, full, { input: body && JSON.stringify(body), encoding: "utf-8", timeout: 3000 })
    note("cli", { argv: [csBin, ...full], body, code: result.status, stdout: result.stdout, stderr: result.stderr })
    assert.equal(result.status, exit, result.error?.message ?? result.stderr)
    return JSON.parse(exit === 0 ? result.stdout : result.stderr.trim().split("\n").at(-1))
  }
  const view = () => cli(["get", resource])
  const plc = (minScan = 0) => {
    const snapshot = cli(["api", "GET", "/status"]).last_snapshot
    if (!snapshot || snapshot.scan_count < minScan) return null
    return Object.fromEntries(snapshot.vars.map(({ name, value }) => [name, value]))
  }
  // Operation receipts update each scan; /status publishes snapshots every 100 ms.
  const plcFor = ({ observed_scan }) => {
    assert.ok(Number.isSafeInteger(observed_scan))
    return wait(() => plc(observed_scan), `no PLC snapshot at or after scan ${observed_scan}`)
  }
  const wire = (runtimeTarget, command, exit = 0) => cli(["api", "POST", group, "--from", "-"], { target: runtimeTarget, command }, exit)
  const receipt = (id) => cli(["get", `${resource}/receipts/${id}`])
  const readUntil = (id, status) => wait(() => {
    const result = receipt(id)
    return result.status === status && result
  }, `receipt ${id} did not reach ${status}`)
  const write = (name, value) => cli(["api", "POST", "/write", "--from", "-"], { name, value })
  const initial = await wait(() => {
    const value = view()
    return value.fresh && value
  }, "no qualified scan")
  assert.equal(initial.api_version, 1)
  assert.deepEqual(cli(["ls", "runtime/operations"]).target, initial.target)
  const runtimeTarget = initial.target
  const health = cli(["api", "GET", "/status"])
  assert.deepEqual(health.devices, [])
  assert.deepEqual(health.forces, [])
  browser = await webkit.launch()
  const page = await browser.newPage({ viewport: { width: 1260, height: 1040 }, colorScheme: "dark" })
  pages.push(page)
  page.on("pageerror", (error) => diagnostics.push(String(error)))
  page.on("response", async (res) => {
    if (res.request().method() !== "POST" || res.url() !== origin + group) return
    const request = res.request().postDataJSON()
    const entry = { ...request, status: res.status(), reply: await res.json().catch(() => null) }
    observed.push(entry)
    note("hmi_response", entry)
  })
  const capture = async (name) => {
    note("visible", { name, text: await page.getByRole("region", { name: "Coordinated cycle" }).innerText() })
    if (evidence) await page.screenshot({ path: join(evidence, name + ".png") })
  }
  const click = (name) => page.getByRole("button", { name, exact: true }).click({ timeout: 5000 })
  const entered = page.getByLabel(/^Speed/)
  const fill = async (speed, ramp, hold) => {
    await entered.fill(speed)
    await page.getByLabel(/^Ramp/).fill(ramp)
    await page.getByLabel(/^Hold/).fill(hold)
  }
  const verifyUiReceipt = async (id, status) => {
    await page.locator(`[data-operation-id="${id}"][data-operation-status="${status}"]`).first().waitFor({ timeout: 6000 })
  }
  const nextHmi = async (action, previousCount) => wait(
    () => observed.filter((entry) => entry.command.action === action)[previousCount],
    `HMI did not send ${action}`,
  )
  const actionCount = (action) => observed.filter((entry) => entry.command.action === action).length
  const submit = async () => {
    const count = actionCount("commit")
    await click("Check parameters")
    await click("Submit parameters")
    const commit = await nextHmi("commit", count)
    assert.equal(commit.status, 200)
    const accepted = await readUntil(commit.command.operation_id, "accepted")
    await verifyUiReceipt(commit.command.operation_id, "accepted")
    return accepted
  }

  await page.goto(origin + "/hmi/cycle")
  await page.getByTitle("Toggle theme").click()
  await click("Take control")
  await page.getByText(/Control: Operator panel.*this panel/).waitFor()
  const contender = randomUUID()
  assert.equal(wire(runtimeTarget, { action: "acquire", lease: contender, owner: "CLI contender" }, 2).code, "controller_busy")
  await fill("45", "0.10", "0.50")
  const beforeEnter = actionCount("check")
  await entered.press("Enter")
  assert.equal(actionCount("check"), beforeEnter)
  assert.equal(view().plc.accepted_version, 0)
  await click("Check parameters")
  await page.getByText("Increase ramp time for this speed.").waitFor()
  assert.equal(view().plc.commit_seen, 0)

  await fill("12.5", "0.20", "1.50")
  await click("Check parameters")
  await page.getByText(/^Check passed/).waitFor()
  await entered.fill("13")
  assert.equal(await page.getByRole("button", { name: "Submit parameters" }).isDisabled(), true)
  await entered.fill("12.5")
  const accepted = await submit()
  assert.deepEqual(accepted.target, runtimeTarget)
  assert.deepEqual(accepted.plc_readback.encoded, { speed: 12500, ramp: 20, hold: 150 })
  assert.equal(view().plc.run_version, 0)
  await capture("01-accepted")
  const hadStart = actionCount("start")
  const startButton = page.getByRole("button", { name: "Start", exact: true })
  await wait(async () => !(await startButton.isDisabled()), "Start is unavailable after Commit")
  await startButton.evaluate((button) => { button.click(); button.click() })
  const start = await nextHmi("start", hadStart)
  const done = await readUntil(start.command.operation_id, "completed")
  await verifyUiReceipt(done.operation_id, "completed")
  assert.equal(actionCount("start"), hadStart + 1)
  assert.equal(done.origin, "hmi")
  assert.equal(done.plc_readback.run_version, accepted.parameter_version)
  assert.deepEqual(done.plc_readback.encoded, accepted.plc_readback.encoded)
  const completedPlc = await plcFor(done)
  assert.equal(completedPlc.issued_start_count, "1")
  assert.equal(completedPlc.running_speed, "12500")
  await capture("02-completed")

  await page.getByText("Control handoff", { exact: true }).click()
  await page.getByLabel("Handoff UUID").fill(contender)
  await page.getByLabel("Recipient label").fill("CLI operator")
  await click("Transfer control")
  await wait(() => view().controller?.owner === "CLI operator", "panel did not transfer control")
  wire(runtimeTarget, { action: "renew", lease: contender })
  const checked = wire(runtimeTarget, {
    action: "check", lease: contender, values: { speed: "22", ramp: "0.35", hold: "1.90" },
  })
  const committed = wire(runtimeTarget, {
    action: "commit", lease: contender, check_id: checked.check_id, operation_id: randomUUID(),
  })
  await readUntil(committed.operation_id, "accepted")
  const cliStart = wire(runtimeTarget, {
    action: "start", lease: contender, accepted_version: committed.parameter_version, operation_id: randomUUID(),
  })
  await readUntil(cliStart.operation_id, "running")
  write("test_permission", 0)
  const tripped = await readUntil(cliStart.operation_id, "protection_stopped")
  assert.equal(tripped.origin, "cs")
  await page.getByLabel("Operation ID").fill(cliStart.operation_id)
  await click("Find receipt")
  await page.locator(`[aria-label="Queried receipt"] [data-operation-id="${cliStart.operation_id}"][data-operation-status="protection_stopped"]`).waitFor()
  assert.equal((await plcFor(tripped)).issued_start_count, "2")
  await capture("03-cli-protection")
  wire(runtimeTarget, { action: "release", lease: contender })
  write("test_permission", 1)

  write("test_feedback_online", 0)
  const stopCount = actionCount("stop")
  await click("Stop")
  const uncertain = await nextHmi("stop", stopCount)
  const missing = await readUntil(uncertain.command.operation_id, "stop_unconfirmed")
  await verifyUiReceipt(missing.operation_id, "stop_unconfirmed")
  assert.equal(view().plc.stop_seen, missing.stop_sequence)
  assert.equal(view().plc.stop_feedback, false)
  await capture("04-stop-unconfirmed")
  write("test_feedback_online", 1)
  await click("Stop")
  const stopped = await nextHmi("stop", stopCount + 1)
  const stopReceipt = await readUntil(stopped.command.operation_id, "stop_confirmed")
  await verifyUiReceipt(stopReceipt.operation_id, "stop_confirmed")
  assert.equal(stopReceipt.plc_readback.stop_feedback, true)

  await click("Take control")
  await fill("14", "0.25", "0.65")
  let releaseCheck
  let gotCheck
  const checkSeen = new Promise((resolve) => { gotCheck = resolve })
  const checkGate = new Promise((resolve) => { releaseCheck = resolve })
  const barrier = async (route) => {
    if (route.request().method() !== "POST" || route.request().postDataJSON().command.action !== "check") return route.continue()
    const response = await route.fetch()
    gotCheck(await response.json())
    await checkGate
    await route.fulfill({ response })
  }
  await page.route(origin + group, barrier)
  await click("Check parameters")
  const delayed = await Promise.race([checkSeen, sleep(3500).then(() => null)])
  assert.ok(delayed?.check_id)
  const beforeStop = actionCount("stop")
  await click("Stop")
  const afterStop = await nextHmi("stop", beforeStop)
  await readUntil(afterStop.command.operation_id, "stop_confirmed")
  const afterCheck = actionCount("check")
  releaseCheck()
  await nextHmi("check", afterCheck)
  await page.unroute(origin + group, barrier)
  assert.equal(await page.getByRole("button", { name: "Submit parameters" }).isDisabled(), true)
  note("late_check_ignored", { check_id: delayed.check_id, stop_id: afterStop.command.operation_id })
  await capture("05-stop-during-check")

  await fill("11", "0.20", "0.55")
  await submit()
  let acceptedStart
  const lostStart = new Promise((resolve) => { acceptedStart = resolve })
  const drop = async (route) => {
    if (route.request().method() !== "POST" || route.request().postDataJSON().command.action !== "start") return route.continue()
    const response = await route.fetch()
    const result = await response.json()
    note("hmi_start_response_dropped", { status: response.status(), result })
    acceptedStart(result)
    await route.abort("failed")
  }
  await page.route(origin + group, drop)
  await click("Start")
  const inFlight = await Promise.race([lostStart, sleep(3500).then(() => null)])
  assert.ok(inFlight?.operation_id)
  const recovered = await readUntil(inFlight.operation_id, "completed")
  await verifyUiReceipt(recovered.operation_id, "completed")
  assert.equal((await plcFor(recovered)).issued_start_count, "3")
  assert.equal(await page.getByText(/^Result unknown for start/).count(), 0)
  await page.unroute(origin + group, drop)
  await capture("06-recovered-start-receipt")

  await click("Take control")
  await fill("20", "0.40", "1.90")
  await submit()
  const runCount = actionCount("start")
  await click("Start")
  const toStop = await nextHmi("start", runCount)
  await readUntil(toStop.command.operation_id, "running")
  const requestedStop = wire(runtimeTarget, { action: "stop", operation_id: randomUUID() })
  const explicitStop = await readUntil(requestedStop.operation_id, "stop_confirmed")
  const interrupted = await readUntil(toStop.command.operation_id, "operator_stopped")
  await verifyUiReceipt(interrupted.operation_id, "operator_stopped")
  await verifyUiReceipt(explicitStop.operation_id, "stop_confirmed")
  assert.equal((await plcFor(interrupted)).issued_start_count, "4")
  await capture("07-explicit-stop-during-run")

  await page.reload()
  await entered.waitFor()
  assert.equal(await entered.inputValue(), "")
  assert.equal(await page.getByRole("button", { name: "Submit parameters" }).isDisabled(), true)
  await page.locator('[data-hmi-id="pilot"][data-hmi-feedback="off"]').waitFor()
  const pilotResponse = page.waitForResponse((res) => res.url() === origin + "/write" && res.request().method() === "POST")
  await click("Toggle pilot light")
  const pilot = await pilotResponse
  note("legacy_pilot_response", { status: pilot.status(), body: await pilot.json() })
  assert.ok(pilot.ok())
  await wait(() => plc()?.pilot === "TRUE", "legacy pilot write not read back")
  await page.getByRole("button", { name: "Controls", exact: true }).click()
  await page.setViewportSize({ width: 480, height: 700 })
  await page.getByRole("button", { name: "Stop", exact: true }).waitFor()
  assert.equal(await page.getByRole("button", { name: "Stop", exact: true }).isVisible(), true)
  await capture("08-narrow-and-fresh-draft")
  const stopButton = page.getByRole("button", { name: "Stop", exact: true })
  const beforeScroll = await stopButton.boundingBox()
  const panel = page.getByRole("region", { name: "Coordinated cycle" })
  const scrolledBy = await panel.evaluate((el) => {
    el.scrollTop = el.scrollHeight
    return el.scrollTop
  })
  const afterScroll = await stopButton.boundingBox()
  assert.ok(scrolledBy > 100, "the narrow panel must scroll internally")
  assert.ok(afterScroll.y >= beforeScroll.y - 20 && afterScroll.y <= beforeScroll.y + 20,
    "Stop must stay at the top while scrolling through receipts")
  note("narrow_stop_visibility", { beforeScroll, afterScroll, scrolledBy })
  await capture("09-narrow-stop-while-scrolling")

  assert.deepEqual(diagnostics, [])
  if (evidence) await writeFile(join(evidence, "result.json"), JSON.stringify({
    time: stamp(), target: runtimeTarget, accepted, completed: done, protected: tripped,
    stop_unconfirmed: missing, stop_confirmed: stopReceipt, recovered, interrupted, explicit_stop: explicitStop, start_count: 4, diagnostics,
  }, null, 2) + "\n")
  console.log("Shared HMI and CLI verified check, submit, Start, protection, Stop, handoff, lost responses and a simple write.")
} catch (error) {
  note("failure", { message: String(error), diagnostics })
  if (evidence && pages[0]) await pages[0].screenshot({ path: join(evidence, "failed.png") }).catch(() => {})
  throw error
} finally {
  try { await browser?.close() } finally {
    child?.kill()
    if (closed) note("runtime_exit", await closed)
    await rm(dir, { recursive: true, force: true })
  }
}
