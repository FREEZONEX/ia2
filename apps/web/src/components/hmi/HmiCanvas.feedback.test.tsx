// @vitest-environment jsdom
import { act, cleanup, render, screen } from "@testing-library/react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import { HmiCanvas } from "./HmiCanvas"
import { HmiHostProvider, type HmiHost } from "./host"
import { ACTION_SNAPSHOT_BASE_BUDGET_MS, liveFeedStore } from "@/state/live-feed"
import type { HmiDoc } from "@/types/generated/HmiDoc"
import type { HmiNode } from "@/types/generated/HmiNode"
import type { VarValue } from "@/types/generated/VarValue"

vi.mock("@/state/hmi-live", () => ({ useHmiMutation: () => null }))

const symbols = [
  ["switch", "on"], ["valve", "open"], ["indicator", "on"],
  ["pump", "running"], ["motor", "running"], ["fan", "running"], ["conveyor", "running"],
] as const
const stateNodes: HmiNode[] = symbols.map(([symbol, key], index) => ({
  id: symbol, type: "symbol", symbol, props: { label: symbol },
  x: index * 120, y: 24, w: 112, h: 76, bind: { [key]: "feedback", fault: "fault" }, action: {},
}))
stateNodes.push(
  { id: "unbound", type: "symbol", symbol: "switch", props: { label: "Unbound" },
    x: 24, y: 120, w: 180, h: 36, bind: {}, action: {} },
  { id: "alarm-indicator", type: "symbol", symbol: "indicator", props: { label: "Pump trip" },
    x: 24, y: 180, w: 140, h: 24, bind: { alarm: "alarm_only" }, action: {} },
  { id: "combined-indicator", type: "symbol", symbol: "indicator", props: { label: "Combined" },
    x: 200, y: 180, w: 140, h: 24, bind: { on: "feedback", alarm: "fault" }, action: {} },
  { id: "toggle", type: "button", label: "Start request", x: 230, y: 120, w: 150, h: 44,
    bind: { on: "feedback" }, action: {} },
  { id: "momentary", type: "button", label: "Momentary", x: 410, y: 120, w: 150, h: 44,
    bind: {}, action: {} },
)
const doc: HmiDoc = {
  title: "Feedback", version: 1, level: 2, grid: { w: 920, h: 360, snap: 8 },
  root: { id: "root", type: "group", layout: "absolute", x: 0, y: 0, w: 920, h: 360, gap: 0,
    bind: {}, action: {}, children: stateNodes },
}
const host: HmiHost = {
  fetchDoc: async () => doc,
  write: vi.fn(),
  nav: vi.fn(),
  runtimeState: async () => ({ running: true, alarm: null }),
  history: async () => ({ series: [], oldest_us: 0n, sample_interval_us: 1_000_000n }),
  alarms: async () => [],
  ackAlarm: vi.fn(),
}

function value(name: string, raw: string, input?: VarValue["input"]): VarValue {
  return { name, value: raw, type_name: "BOOL", bits: 0, input }
}

function publish(scan: bigint, ...vars: VarValue[]) {
  act(() => liveFeedStore.setSnapshot({ scan_count: scan, timestamp_us: scan, vars }))
}

function node(id: string) {
  return screen.getByTestId("hmi-screen").querySelector(`[data-hmi-id="${id}"]`)!
}

function expectFeedback(state: string) {
  for (const id of [...symbols.map(([symbol]) => symbol), "toggle"]) {
    expect(node(id).getAttribute("data-hmi-feedback"), id).toBe(state)
  }
}

async function openCanvas() {
  // The document resolves asynchronously even when the fixture host is local.
  await act(async () => {
    render(<HmiHostProvider value={host}>
      <HmiCanvas path="feedback" mode="operate" selected={null} onSelect={() => {}} />
    </HmiHostProvider>)
  })
}

beforeEach(() => {
  vi.useFakeTimers({ toFake: ["performance", "setTimeout", "clearTimeout"] })
  vi.stubGlobal("ResizeObserver", class {
    observe() {}
    disconnect() {}
  })
  liveFeedStore.setSnapshot(null)
  liveFeedStore.setConnected(true)
})
afterEach(() => {
  cleanup()
  liveFeedStore.setConnected(false)
  liveFeedStore.setSnapshot(null)
  vi.useRealTimers()
  vi.unstubAllGlobals()
})

describe("binary feedback on the shared canvas", () => {
  it("shows unknown before the first frame, with missing or invalid data, and alongside a fault", async () => {
    await openCanvas()
    expectFeedback("unknown")
    expect(node("switch").textContent).toContain("Unknown")
    expect(node("switch").textContent).not.toContain("OFF")
    expect(node("unbound").getAttribute("data-hmi-feedback")).toBe("unknown")
    expect(node("momentary").hasAttribute("data-hmi-feedback")).toBe(false)

    publish(1n, value("fault", "TRUE"))
    expectFeedback("unknown")
    expect(node("valve").querySelector("[data-hmi-alarm]")).not.toBeNull()
    expect(node("valve").textContent).toContain("Unknown")

    publish(2n, value("feedback", "unavailable"))
    expectFeedback("unknown")
    publish(3n, value("feedback", " "))
    expectFeedback("unknown")
    publish(4n, value("program1.feedback", "0"), value("program2.feedback", "1"))
    expectFeedback("unknown")

    publish(5n, value("feedback", "0"))
    expectFeedback("off")
    expect(node("switch").textContent).toContain("OFF")
    expect(node("valve").querySelector(".fill-hmi-ink")).toBeNull()
    expect(node("unbound").getAttribute("data-hmi-feedback")).toBe("unknown")
    publish(6n, value("feedback", "1"))
    expectFeedback("on")
    expect(node("switch").textContent).toContain("ON")
    expect(node("valve").querySelector(".fill-hmi-ink")).not.toBeNull()
  })

  it("expires without frames, stays stale across reconnect, and recovers from the next advancing scan", async () => {
    await openCanvas()
    publish(1n, value("feedback", "TRUE"))
    expectFeedback("on")
    act(() => vi.advanceTimersByTime(ACTION_SNAPSHOT_BASE_BUDGET_MS - 1))
    publish(1n, value("feedback", "TRUE"))
    expectFeedback("on")
    act(() => vi.advanceTimersByTime(1))
    expectFeedback("stale")
    expect(node("switch").textContent).toContain("Stale")
    expect(node("switch").textContent).not.toContain("ON")
    expect(node("valve").querySelector(".fill-hmi-ink")).toBeNull()

    publish(2n, value("feedback", "FALSE"))
    expectFeedback("off")
    act(() => liveFeedStore.setConnected(false))
    expectFeedback("stale")
    act(() => liveFeedStore.setConnected(true))
    publish(2n, value("feedback", "FALSE"))
    expectFeedback("stale")
    publish(3n, value("feedback", "TRUE"))
    expectFeedback("on")

    act(() => liveFeedStore.setSnapshot(null))
    expectFeedback("unknown")
  })

  it("uses the configured slow cadence and marks a stale mapped input on an advancing feed", async () => {
    await openCanvas()
    publish(1n, value("feedback", "TRUE"))
    act(() => liveFeedStore.setScanPeriodMs(5000))
    act(() => vi.advanceTimersByTime(4000))
    expectFeedback("on")
    act(() => vi.advanceTimersByTime(6000))
    expectFeedback("stale")

    publish(2n, value("feedback", "TRUE", { device: "io", channel: "open", stale: true }),
      value("fault", "TRUE"))
    expectFeedback("stale")
    expect(node("valve").querySelector("[data-hmi-alarm]")).not.toBeNull()
    expect(node("valve").textContent).toContain("Stale · io/open")
    publish(3n, value("feedback", "FALSE", { device: "io", channel: "open", stale: false }))
    expectFeedback("off")
  })

  it("tracks alarm-only indicators via bind.alarm and places indicator/switch quality chips inline", async () => {
    await openCanvas()
    expect(node("alarm-indicator").getAttribute("data-hmi-feedback")).toBe("unknown")
    expect(node("alarm-indicator").querySelector("[data-hmi-feedback-notice]")?.className).not.toContain("absolute")
    expect(node("switch").querySelector("[data-hmi-feedback-notice]")?.className).not.toContain("absolute")

    // Fresh FALSE/TRUE on an alarm-only overview indicator must never show Unknown.
    publish(1n, value("alarm_only", "FALSE"), value("fault", "TRUE"))
    expect(node("alarm-indicator").getAttribute("data-hmi-feedback")).toBe("off")
    expect(node("alarm-indicator").querySelector("[data-hmi-feedback-notice]")).toBeNull()
    expect(node("alarm-indicator").querySelector("[data-hmi-alarm]")).toBeNull()
    // Combined indicator keeps both alarm badge and inline Unknown notice in the same flex row.
    expect(node("combined-indicator").getAttribute("data-hmi-feedback")).toBe("unknown")
    expect(node("combined-indicator").querySelector("[data-hmi-alarm]")).not.toBeNull()
    const combinedNotice = node("combined-indicator").querySelector("[data-hmi-feedback-notice]")
    expect(combinedNotice?.textContent).toBe("Unknown")
    expect(combinedNotice?.className).not.toContain("absolute")

    publish(2n, value("alarm_only", "TRUE"))
    expect(node("alarm-indicator").getAttribute("data-hmi-feedback")).toBe("on")
    expect(node("alarm-indicator").querySelector("[data-hmi-alarm]")).not.toBeNull()
    expect(node("alarm-indicator").querySelector("[data-hmi-feedback-notice]")).toBeNull()

    // Silent expiry keeps the last active alarm visible alongside an inline Stale chip.
    act(() => vi.advanceTimersByTime(ACTION_SNAPSHOT_BASE_BUDGET_MS))
    expect(node("alarm-indicator").getAttribute("data-hmi-feedback")).toBe("stale")
    expect(node("alarm-indicator").querySelector("[data-hmi-alarm]")).not.toBeNull()
    expect(node("alarm-indicator").querySelector("[data-hmi-feedback-notice]")?.textContent).toBe("Stale")

    // Mapped stale input on an advancing feed marks the alarm-only indicator stale.
    publish(3n, value("alarm_only", "TRUE", { device: "io", channel: "trip", stale: true }))
    expect(node("alarm-indicator").getAttribute("data-hmi-feedback")).toBe("stale")
    expect(node("alarm-indicator").textContent).toContain("Stale · io/trip")

    publish(4n, value("alarm_only", "FALSE", { device: "io", channel: "trip", stale: false }))
    expect(node("alarm-indicator").getAttribute("data-hmi-feedback")).toBe("off")
    expect(node("alarm-indicator").querySelector("[data-hmi-feedback-notice]")).toBeNull()
  })
})
