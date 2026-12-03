// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react"
import { afterEach, beforeEach, expect, it, vi } from "vitest"

import { OperationPanel } from "./OperationPanel"
import type { Command, OperationFetch, OperationReceipt, OperationStatus, OperationTarget, OperationView } from "./operation-client"

const target: OperationTarget = { project: "test", group: "cycle", instance: "first", rules_version: "rules" }
const controller = { owner: "Operator panel", origin: "hmi", remaining_ms: 29_000 }
const endpoint = "/api/runtime/operations/cycle"
const parameterSet = { values: { speed: "1" }, encoded: { speed: 1000 } }

function receipt(id: string, status: OperationStatus, kind: OperationReceipt["kind"], source = target): OperationReceipt {
  return {
    target: source, operation_id: id, status, kind, origin: "hmi", owner: null,
    parameter_version: kind === "stop" ? null : 1,
    stop_sequence: kind === "stop" ? 1 : null,
    parameters: kind === "stop" ? null : parameterSet,
    issued_scan: status === "queued" ? null : 10,
    observed_scan: status === "completed" || status === "stop_confirmed" ? 20 : null,
    plc_readback: null, detail: status,
  }
}

function deferred<T>() {
  let resolve!: (value: T) => void
  const promise = new Promise<T>((done) => { resolve = done })
  return { promise, resolve }
}

function harness() {
  let view: OperationView = {
    api_version: 1, target, label: "Cycle", members: [],
    fields: [{ id: "speed", label: "Speed", unit: "rpm", counts_per_unit: 1000, min_encoded: 0, max_encoded: 1000 }],
    lease_ms: 30_000, controller: null, fresh: true, check_epoch: 0,
    plc: { scan: 1, accepted_version: 1 },
    accepted: { version: 1, parameters: parameterSet, commit_id: "commit-1" },
    armed: true, commit_block: null, start_block: null, stop_required: false, pending_stop: null, recent: [],
  }
  let offline = false
  const commands: Command[] = []
  const replies = new Map<string, OperationReceipt>()
  const lookup = vi.fn<OperationFetch>(async (path) => {
    const result = replies.get(decodeURIComponent(path.slice(endpoint.length + "/receipts/".length)))
    return result ? Response.json(result) : Response.json({
      code: "receipt_unavailable", message: "Receipt is unavailable in this runtime instance.",
    }, { status: 404 })
  })
  const transport: OperationFetch = async (path, init) => {
    if (path !== endpoint) return lookup(path, init)
    if (init?.method !== "POST") {
      if (offline) throw new Error("Connection reset")
      return Response.json(view)
    }
    const { command } = JSON.parse(String(init.body)) as { command: Command }
    commands.push(command)
    if (command.action === "acquire" || command.action === "renew") {
      view = { ...view, controller }
    }
    if ("operation_id" in command) {
      return Response.json(receipt(command.operation_id, "queued", command.action))
    }
    return Response.json(view)
  }

  render(<OperationPanel group="cycle" transport={transport} />)
  const button = (name: string) => screen.getByRole<HTMLButtonElement>("button", { name })
  const click = (name: string) => act(async () => { fireEvent.click(button(name)) })
  const poll = () => act(async () => { await vi.advanceTimersByTimeAsync(300) })
  const find = async (id: string) => {
    await act(async () => { fireEvent.change(screen.getByLabelText("Operation ID"), { target: { value: id } }) })
    await click("Find receipt")
  }
  const queried = () => within(screen.getByLabelText("Queried receipt"))
  function issued(action: "stop" | "start") {
    const command = [...commands].reverse().find((entry) => entry.action === action)
    if (!command || !("operation_id" in command)) throw new Error("Operation was not issued")
    return command.operation_id
  }
  return {
    button, click, poll, find, queried, issued, lookup, replies,
    setView: (patch: Partial<OperationView>) => { view = { ...view, ...patch } },
    setOffline: (state: boolean) => { offline = state },
  }
}

beforeEach(() => { vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] }) })
afterEach(() => { cleanup(); vi.useRealTimers() })

it("keeps a verified local Stop when the twelfth later receipt displaces it", async () => {
  const panel = harness()
  await panel.poll()
  await panel.click("Take control")
  await panel.click("Stop")
  const id = panel.issued("stop")
  const confirmed = receipt(id, "stop_confirmed", "stop")
  const later = Array.from({ length: 12 }, (_, n) => receipt(`commit-${n}`, "accepted", "commit"))
  panel.setView({ check_epoch: 1, recent: [...later.slice(1), confirmed] })
  await panel.poll()
  expect(panel.button("Check parameters").disabled).toBe(false)

  panel.setView({ recent: later })
  await panel.poll()
  expect(panel.button("Check parameters").disabled).toBe(false)
  expect(screen.getByText("Stop confirmed", { exact: true })).toBeTruthy()
  expect(screen.queryByText(/^Stop requested ·/)).toBeNull()
})

it("refreshes the queried Start to completion without resubmitting the UUID", async () => {
  const panel = harness()
  await panel.poll()
  const id = "db57f856-3b80-4e09-8707-b99ef536803d"
  const running = receipt(id, "running", "start")
  panel.replies.set(id, running)
  panel.setView({ recent: [running] })
  await panel.poll()
  await panel.find(id)
  expect(panel.queried().getByText("Start · Running · v1")).toBeTruthy()

  panel.setView({ recent: [receipt(id, "completed", "start")] })
  await panel.poll()
  expect(panel.queried().getByText("Start · Completed · v1")).toBeTruthy()
})

it("recovers missing local receipts by UUID and applies a Stop only to an earlier attempt", async () => {
  const panel = harness()
  await panel.poll()
  await panel.click("Take control")
  await panel.click("Stop")
  const stop = panel.issued("stop")
  panel.replies.set(stop, receipt(stop, "stop_confirmed", "stop"))
  await panel.poll()
  expect(panel.lookup).toHaveBeenCalledWith(`${endpoint}/receipts/${stop}`, expect.anything())
  expect(panel.button("Start").disabled).toBe(true)
  panel.setView({ check_epoch: 1 })
  await panel.poll()
  expect(panel.button("Check parameters").disabled).toBe(false)

  await panel.click("Start")
  const run = panel.issued("start")
  expect(panel.button("Check parameters").disabled).toBe(true)
  panel.replies.set(run, receipt(run, "completed", "start"))
  await panel.poll()
  expect(panel.lookup).toHaveBeenCalledWith(`${endpoint}/receipts/${run}`, expect.anything())
  expect(panel.button("Check parameters").disabled).toBe(false)
  expect(panel.button("Start").disabled).toBe(true)
  await panel.find(run.replaceAll("-", "").toUpperCase())
  expect(panel.queried().getByText("Start · Completed · v1")).toBeTruthy()
})

it("keeps a pending Stop blocked and retains the runtime latch after Stop unconfirmed", async () => {
  const panel = harness()
  await panel.poll()
  await panel.click("Take control")
  await panel.click("Stop")
  const id = panel.issued("stop")
  panel.setView({ check_epoch: 1, pending_stop: id, stop_required: true, recent: [receipt(id, "sent", "stop")] })
  await panel.poll()
  expect(panel.button("Check parameters").disabled).toBe(true)
  expect(panel.button("Start").disabled).toBe(true)
  expect(panel.button("Stop").disabled).toBe(false)
  panel.setView({ pending_stop: null, recent: [receipt(id, "stop_unconfirmed", "stop")] })
  await panel.poll()
  expect(screen.getByText("Stop unconfirmed", { exact: true })).toBeTruthy()
  expect(panel.button("Start").disabled).toBe(true)
  expect(screen.getByText("Stop confirmation required before another operation.")).toBeTruthy()
})

it("does not let an older lookup move a completed receipt back to running", async () => {
  const panel = harness()
  await panel.poll()
  const id = "db57f856-3b80-4e09-8707-b99ef536803d"
  const running = receipt(id, "running", "start")
  panel.setView({ recent: [running] })
  await panel.poll()
  const late = deferred<Response>()
  panel.lookup.mockReturnValueOnce(late.promise)
  await panel.find(id)
  expect(panel.queried().getByText("Start · Running · v1")).toBeTruthy()
  panel.setView({ recent: [receipt(id, "completed", "start")] })
  await panel.poll()
  await act(async () => { late.resolve(Response.json(running)) })
  expect(panel.queried().getByText("Start · Completed · v1")).toBeTruthy()
  expect(panel.queried().queryByText("Start · Running · v1")).toBeNull()
})

it("distinguishes connection loss, an unavailable ID, and a runtime result of unknown", async () => {
  const panel = harness()
  await panel.poll()
  const id = "db57f856-3b80-4e09-8707-b99ef536803d"
  const running = receipt(id, "running", "start")
  const late = deferred<Response>()
  panel.lookup.mockReturnValueOnce(late.promise)
  panel.setView({ recent: [running] })
  await panel.poll()
  await panel.find(id)
  panel.setOffline(true)
  await panel.poll()
  expect(panel.queried().getByText("Connection lost. Last verified receipt.")).toBeTruthy()
  expect(panel.queried().getByText("Start · Running · v1")).toBeTruthy()
  expect(panel.button("Start").disabled).toBe(true)
  expect(panel.button("Stop").disabled).toBe(false)

  panel.setOffline(false)
  panel.setView({ recent: [receipt(id, "unknown", "start")] })
  await panel.poll()
  await act(async () => { late.resolve(Response.json(running)) })
  expect(panel.queried().getByText("Start · Result unknown · v1")).toBeTruthy()
  expect(panel.queried().queryByText(/Connection lost/)).toBeNull()
  await panel.find("db57f856-3b80-4e09-8707-b99ef536803e")
  expect(panel.queried().getByText("Receipt is unavailable in this runtime instance.")).toBeTruthy()
  expect(panel.queried().queryByText(/Result unknown/)).toBeNull()
})

it.each(["project", "group", "instance", "rules_version"] as const)("isolates pending lookups when the target %s changes", async (key) => {
  const panel = harness()
  await panel.poll()
  const id = "db57f856-3b80-4e09-8707-b99ef536803d"
  const next = { ...target, [key]: "changed" }
  const oldResponse = deferred<Response>()
  panel.lookup.mockReturnValueOnce(oldResponse.promise)
  await panel.find(id)
  panel.setView({ target: next, recent: [receipt(id, "running", "start", next)] })
  await panel.poll()
  expect(screen.queryByLabelText("Queried receipt")).toBeNull()
  panel.replies.set(id, receipt(id, "running", "start", next))
  await panel.find(id)
  await act(async () => { oldResponse.resolve(Response.json(receipt(id, "completed", "start"))) })
  expect(panel.queried().getByText("Start · Running · v1")).toBeTruthy()
  expect(panel.queried().queryByText("Start · Completed · v1")).toBeNull()
})
