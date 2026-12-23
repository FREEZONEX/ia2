// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"
import { HmiCanvas, type CanvasMode } from "./HmiCanvas"
import { HmiHostProvider, type HmiHost } from "./host"
import { analogScale } from "./symbols"
import { liveFeedStore } from "@/state/live-feed"
import { fitCanvasScale } from "./canvas-viewport"
import type { HmiDoc } from "@/types/generated/HmiDoc"
import type { HmiNode } from "@/types/generated/HmiNode"

vi.mock("@/state/hmi-live", () => ({ useHmiMutation: () => null }))
const doc: HmiDoc = {
  title: "Tank", version: 1, level: 2, grid: { w: 1000, h: 800, snap: 8 },
  root: { id: "root", type: "group", layout: "absolute", x: 0, y: 0, w: 1000, h: 800, gap: 0, bind: {}, action: {}, children: [
    { id: "set", type: "button", label: "Set level", x: 20, y: 20, w: 100, h: 32, bind: {}, action: { tap: { kind: "write", variable: "level", value: 5, confirm: true } } },
  ] },
}
function rootChildren(screen: HmiDoc): HmiNode[] {
  if (screen.root.type !== "group") throw new Error("expected a group root in the test screen")
  return screen.root.children
}
let host: HmiHost
beforeEach(() => {
  // Pin the clock. The write-freshness budget is measured with
  // `performance.now()`, so on a loaded machine a real-clock gap between this
  // setup and the confirm click could age the snapshot out and fail a test
  // that is about typing, not timing.
  vi.spyOn(performance, "now").mockReturnValue(1_000)
  liveFeedStore.setSnapshot(null)
  liveFeedStore.setConnected(true)
  liveFeedStore.setSnapshot({ run_id: "original", timestamp_us: 1n, scan_count: 1n, vars: [{ name: "level", type_name: "REAL", value: "2.5", bits: 0 }] })
  vi.stubGlobal("ResizeObserver", class { constructor(private callback: () => void) {} observe() { this.callback() } disconnect() {} })
  vi.spyOn(HTMLElement.prototype, "clientWidth", "get").mockReturnValue(624)
  vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(324)
  host = { fetchDoc: vi.fn().mockResolvedValue(doc), write: vi.fn().mockResolvedValue(null), nav: vi.fn(),
    runtimeState: vi.fn().mockResolvedValue({ running: true, alarm: null }), history: vi.fn().mockResolvedValue({ series: [] }), alarms: vi.fn().mockResolvedValue([]), ackAlarm: vi.fn() }
})
afterEach(() => { cleanup(); vi.restoreAllMocks(); vi.unstubAllGlobals() })
const canvas = (mode: CanvasMode) => <HmiHostProvider value={host}><HmiCanvas path="overview" mode={mode} selected={null} onSelect={vi.fn()} /></HmiHostProvider>

it("marks only stale-bound nodes, blocks their interlock, and leaves explicit Stop available", async () => {
  const input = { name: "permit", type_name: "BOOL", value: "TRUE", bits: 1, input: { device: "remote_io", channel: "permit", stale: true } }
  const output = { name: "run", type_name: "BOOL", value: "TRUE", bits: 1 }
  liveFeedStore.setSnapshot({ run_id: "original", timestamp_us: 1n, scan_count: 1n, vars: [input, output] })
  const screenDoc = structuredClone(doc)
  const nodes = rootChildren(screenDoc)
  nodes.splice(0, nodes.length,
    { id: "start", type: "button", label: "Start", x: 20, y: 20, w: 100, h: 32, bind: { enable: "permit" }, action: { tap: { kind: "write", variable: "run", value: 1, confirm: false } } },
    { id: "stop", type: "button", label: "Stop", x: 20, y: 80, w: 100, h: 32, bind: {}, action: { tap: { kind: "write", variable: "run", value: 0, confirm: false } } },
  )
  host.fetchDoc = vi.fn().mockResolvedValue(screenDoc)
  render(canvas("operate"))
  const start = await screen.findByRole("button", { name: "Start" })
  expect((start as HTMLButtonElement).disabled).toBe(true)
  expect(screen.getByText("Stale · remote_io/permit")).toBeTruthy()
  expect(start.closest("[data-hmi-id]")?.getAttribute("data-stale-input")).toBe("true")
  const stop = screen.getByRole("button", { name: "Stop" })
  expect(stop.closest("[data-hmi-id]")?.getAttribute("data-stale-input")).toBeNull()
  fireEvent.click(start)
  expect(host.write).not.toHaveBeenCalled()
  fireEvent.click(stop)
  await waitFor(() => expect(host.write).toHaveBeenCalledWith("run", 0, "BOOL", undefined, "original"))
  act(() => liveFeedStore.setSnapshot({ run_id: "original", timestamp_us: 2n, scan_count: 2n, vars: [{ ...input, input: { ...input.input, stale: false } }, output] }))
  expect((start as HTMLButtonElement).disabled).toBe(false)
  expect(screen.queryByText("Stale · remote_io/permit")).toBeNull()
})

it("rechecks a WORD interlock against live feedback before dispatch", async () => {
  const screenDoc = structuredClone(doc)
  const button = rootChildren(screenDoc)[0]
  button.bind = { enable: { variable: "status", expr: "x % 8 >= 4", format: null, map: null } }
  vi.mocked(host.fetchDoc).mockResolvedValue(screenDoc)
  const snapshot = (tick: bigint, value: string) => liveFeedStore.setSnapshot({
    run_id: "original", timestamp_us: tick, scan_count: tick,
    vars: [{ name: "level", type_name: "REAL", value: "2.5", bits: 0 },
      { name: "status", type_name: "WORD", value, bits: 0 }],
  })
  snapshot(2n, "16#0027")
  render(canvas("operate"))
  const set = await screen.findByRole("button", { name: "Set level" }) as HTMLButtonElement
  expect(set.disabled).toBe(false)
  fireEvent.click(set)
  expect(await screen.findByRole("dialog")).toBeTruthy()

  act(() => snapshot(3n, "16#0021"))
  fireEvent.click(screen.getByRole("button", { name: "Confirm" }))
  expect(await screen.findByRole("alert")).toHaveProperty("textContent", expect.stringMatching(/control is no longer enabled/i))
  expect(host.write).not.toHaveBeenCalled()
})

describe("Arrange-mode drag", () => {
  it("carries the document and coordinates from pointerdown across a reload", async () => {
    const loaded = structuredClone(doc)
    const newDoc = structuredClone(doc)
    rootChildren(newDoc)[0].x = 200
    vi.mocked(host.fetchDoc).mockResolvedValue(loaded)
    const commit = vi.fn()
    const beginMove = vi.fn(() => commit)
    const renderCanvas = (refreshToken: number) => (
      <HmiHostProvider value={host}><HmiCanvas path="overview" mode="arrange" selected={null}
        onSelect={vi.fn()} refreshToken={refreshToken} beginMove={beginMove} /></HmiHostProvider>
    )
    const view = render(renderCanvas(0))
    const node = await screen.findByRole("button", { name: "Set level" })
    await waitFor(() => expect(screen.getByTestId("hmi-screen").style.transform).toBe("scale(0.375)"))
    const viewport = screen.getByTestId("hmi-viewport")
    fireEvent.pointerDown(node.closest("[data-hmi-id]")!, { clientX: 100, clientY: 100, pointerId: 1 })
    vi.mocked(host.fetchDoc).mockResolvedValue(newDoc)
    view.rerender(renderCanvas(1))
    await waitFor(() => expect(node.closest<HTMLElement>("[data-hmi-id]")!.style.left).toBe("200px"))
    fireEvent.pointerMove(viewport, { clientX: 130, clientY: 100, pointerId: 1 })
    fireEvent.pointerUp(viewport, { clientX: 130, clientY: 100, pointerId: 1 })

    expect(beginMove).toHaveBeenCalledExactlyOnceWith(loaded, rootChildren(loaded)[0])
    expect(commit).toHaveBeenCalledExactlyOnceWith(104, 24)
    expect(rootChildren(loaded)[0].x).toBe(20)
  })
})

describe("HMI viewport and action modes", () => {
  it("opens forms at touch size and keeps explicit fit and actual-size controls", async () => {
    render(canvas("operate"))
    await screen.findByRole("button", { name: "Controls", pressed: true })
    expect(screen.getByTestId("hmi-screen").style.transform).toBe("")
    expect(screen.queryByLabelText("Canvas zoom")).toBeNull()
    fireEvent.click(screen.getByRole("button", { name: "Fit" }))
    await waitFor(() => expect(screen.getByTestId("hmi-screen").style.transform).toBe("scale(0.375)"))
    expect(screen.getByTestId("hmi-footprint").style.height).toBe("300px")
    fireEvent.click(screen.getByRole("button", { name: "100%" }))
    expect(screen.getByTestId("hmi-screen").style.transform).toBe("scale(1)")
    expect(screen.getByTestId("hmi-footprint").style.width).toBe("1000px")
    fireEvent.click(screen.getByRole("button", { name: "Fit" }))
    expect(screen.getByTestId("hmi-screen").style.transform).toBe("scale(0.375)")
  })

  it("cancels an outstanding write confirmation when switching to Arrange", async () => {
    const view = render(canvas("operate"))
    fireEvent.click(await screen.findByRole("button", { name: "Set level" }))
    expect(await screen.findByRole("dialog")).toBeTruthy()
    view.rerender(canvas("arrange"))
    expect(screen.queryByRole("dialog")).toBeNull()
    fireEvent.click(screen.getByRole("button", { name: "Set level" }))
    expect(host.write).not.toHaveBeenCalled()
    view.rerender(canvas("operate"))
    expect(screen.queryByRole("dialog")).toBeNull()
  })

  it("keeps a confirmed REAL write typed and displays a transport failure", async () => {
    vi.mocked(host.write).mockRejectedValue(new Error("write unavailable"))
    render(canvas("operate"))
    fireEvent.click(await screen.findByRole("button", { name: "Set level" }))
    fireEvent.click(await screen.findByRole("button", { name: "Confirm" }))
    await waitFor(() => expect(host.write).toHaveBeenCalledWith("level", 5, "REAL", undefined, "original"))
    expect(await screen.findByRole("alert")).toHaveProperty("textContent", expect.stringContaining("write unavailable"))
  })

  it("keeps the HMI alarm pending and visible when acknowledgment fails", async () => {
    const alarmDoc = structuredClone(doc)
    if (alarmDoc.root.type !== "group") throw new Error("Expected group fixture")
    alarmDoc.root.children.push({ id: "alarms", type: "alarmlist", x: 20, y: 80, w: 600, h: 200, max_rows: 0, bind: {}, action: {} })
    vi.mocked(host.fetchDoc).mockResolvedValue(alarmDoc)
    vi.mocked(host.alarms).mockResolvedValue([{ id: "high_level", variable: "level", severity: "warn", message: "High level", active: true, acked: false, raised_at_us: 0n, value_at_raise: 95, count: 1 }])
    vi.mocked(host.ackAlarm).mockRejectedValue(new Error("acknowledgment denied"))
    render(canvas("operate"))
    fireEvent.click(await screen.findByRole("button", { name: "ack" }))
    expect(await screen.findByRole("alert")).toHaveProperty("textContent", expect.stringContaining("acknowledgment denied"))
    expect(screen.getByRole("button", { name: "ack" })).toBeTruthy()
  })

  it("shows standing alarms first and labels a never-raised JSON timestamp honestly", async () => {
    const alarmDoc = structuredClone(doc)
    if (alarmDoc.root.type !== "group") throw new Error("Expected group fixture")
    alarmDoc.root.children.push({ id: "alarms", type: "alarmlist", x: 20, y: 80, w: 600, h: 200, max_rows: 0, bind: {}, action: {} })
    vi.mocked(host.fetchDoc).mockResolvedValue(alarmDoc)
    // Use the actual JSON representation: the network does not return bigint.
    vi.mocked(host.alarms).mockResolvedValue(JSON.parse(JSON.stringify([
      { id: "active", variable: "level", severity: "warn", message: "Still active", active: true, acked: true, raised_at_us: 1_700_000_000_000_000, value_at_raise: 95, count: 1 },
      { id: "returned", variable: "level", severity: "warn", message: "Returned, needs acknowledgment", active: false, acked: false, raised_at_us: 1_700_000_000_000_000, value_at_raise: 95, count: 1 },
      { id: "never", variable: "level", severity: "critical", message: "High-high level", active: false, acked: true, raised_at_us: 0, value_at_raise: 0, count: 0 },
    ])))
    render(canvas("operate"))
    const all = await screen.findByRole("button", { name: "Show all 3" })
    expect(screen.getByText("Still active")).toBeTruthy()
    expect(screen.getByText("Returned, needs acknowledgment")).toBeTruthy()
    expect(screen.queryByText("High-high level")).toBeNull()
    expect(screen.getAllByRole("button", { name: "ack" })).toHaveLength(1)
    fireEvent.click(all)
    expect(screen.getByText("High-high level")).toBeTruthy()
    expect(screen.getByText("Never raised")).toBeTruthy()
    fireEvent.click(screen.getByRole("button", { name: "Standing only" }))
    expect(screen.queryByText("High-high level")).toBeNull()
    expect(screen.getByText("Returned, needs acknowledgment")).toBeTruthy()
  })

  it("fits a short pane without a readability floor that hides controls", () => {
    expect(fitCanvasScale(600, 160, 1000, 800)).toBe(0.2)
    expect(fitCanvasScale(2000, 1600, 1000, 800)).toBe(1)
    expect(fitCanvasScale(0, 0, 1000, 800)).toBe(1)
  })
})

it("opens equipment details without writing, keeps confirmation and checks live interlocks", async () => {
  const model = structuredClone(doc)
  const nodes = rootChildren(model)
  const box = { bind: {}, action: {}, props: {}, x: 10, y: 100, w: 850, h: 240 }
  nodes.push(
    { ...box, id: "panel", type: "shape", shape: "rect", points: [] },
    { ...box, id: "vessel", type: "symbol", symbol: "tank", props: { label: "Reservoir" },
      x: 120, w: 100, bind: { value: "level" } },
    { ...box, id: "pv", type: "symbol", symbol: "analog", x: 250, w: 100, bind: { value: "level", sp: "level" } },
    { ...box, id: "gate", type: "symbol", symbol: "valve", x: 410, w: 60, bind: { open: "gate_state" } },
  )
  nodes[0].bind.enable = "level"
  vi.mocked(host.fetchDoc).mockResolvedValue(model)
  render(canvas("operate"))
  fireEvent.click(await screen.findByRole("button", { name: /gate_state/ }))
  expect(await screen.findByText(/Read only/)).toBeTruthy()
  fireEvent.click(screen.getByRole("button", { name: "Close" }))
  fireEvent.click(screen.getByRole("button", { name: /Reservoir/ }))
  const dialog = await screen.findByRole("dialog")
  expect(host.write).not.toHaveBeenCalled()
  fireEvent.click(dialog.querySelector('[data-hmi-id="set"] button')!)
  expect(await screen.findByText("Confirm action")).toBeTruthy()
  act(() => liveFeedStore.setSnapshot({ run_id: "original", timestamp_us: 2n, scan_count: 2n,
    vars: [{ name: "level", type_name: "REAL", value: "0", bits: 0 }] }))
  fireEvent.click(screen.getByRole("button", { name: "Confirm" }))
  await waitFor(() => expect(dialog.textContent).toContain("no longer enabled"))
  expect(host.write).not.toHaveBeenCalled()
})

it("reflows a framed standalone drawing and freezes movement after feedback goes stale", async () => {
  const model = structuredClone(doc)
  const box = { bind: {}, action: {}, props: {}, x: 0, y: 0, w: 840, h: 240 }
  rootChildren(model).splice(0, 1,
    { ...box, id: "diagram", type: "shape", shape: "rect", points: [] },
    { ...box, id: "source", type: "symbol", symbol: "pump", w: 80, bind: { running: "level" } },
    { ...box, id: "out", type: "symbol", symbol: "valve", x: 400, w: 80, bind: { open: "level" } },
    { ...box, id: "pipe", type: "shape", shape: "line", points: [[0, 30], [320, 30]], x: 80, w: 320,
      props: { arrow: true }, bind: { flow: "level" } },
  )
  vi.mocked(host.fetchDoc).mockResolvedValue(model)
  render(canvas("operate"))
  const region = await screen.findByRole("region", { name: "Vertical process diagram" })
  expect(region.querySelector(".hmi-flow-v")).toBeTruthy()
  act(() => liveFeedStore.setSnapshot({ run_id: "original", timestamp_us: 2n, scan_count: 2n,
    vars: [{ name: "level", type_name: "REAL", value: "-2", bits: 0 }] }))
  await waitFor(() => expect(region.querySelector(".hmi-flow-v-rev")).toBeTruthy())
  act(() => liveFeedStore.setConnected(false))
  await waitFor(() => expect(region.querySelector(".hmi-flow-v, .hmi-flow-v-rev")).toBeNull())
  expect(region.querySelector('[data-flow="stale"]')).toBeTruthy()
  fireEvent.click(screen.getByRole("button", { name: "Fit" }))
  expect(screen.queryByRole("region", { name: "Vertical process diagram" })).toBeNull()
})

it("discards a sheet and old drafts when a drawing reload reuses IDs for a different variable", async () => {
  const version = (variable: string) => {
    const model = structuredClone(doc)
    const box = { x: 0, y: 100, w: 300, h: 180, props: {}, action: {}, bind: {} }
    rootChildren(model).splice(0, 1,
      { id: "input", type: "input", label: "Target", unit: null, x: 0, y: 0, w: 152, h: 40,
        bind: { value: variable }, action: { commit: { kind: "set_value", variable, min: null, max: null, confirm: true } } },
      { ...box, id: "frame", type: "shape", shape: "rect", points: [] },
      { ...box, id: "vessel", type: "symbol", symbol: "analog", bind: { value: "level", sp: variable } },
    )
    return model
  }
  const view = (refreshToken: number) => <HmiHostProvider value={host}>
    <HmiCanvas path="overview" mode="operate" selected={null} onSelect={vi.fn()} refreshToken={refreshToken} />
  </HmiHostProvider>
  vi.mocked(host.fetchDoc).mockResolvedValueOnce(version("level")).mockResolvedValueOnce(version("other"))
  const mounted = render(view(0))
  fireEvent.change(await screen.findByRole("textbox"), { target: { value: "20" } })
  fireEvent.click(await screen.findByRole("button", { name: /level/ }))
  fireEvent.change((await screen.findByRole("dialog")).querySelector("input")!, { target: { value: "40" } })
  mounted.rerender(view(1))
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull())
  expect((screen.getByRole("textbox") as HTMLInputElement).value).toBe("")
  expect(host.write).not.toHaveBeenCalled()
})

it("uses the authored gauge defaults without inventing a range for unscaled horizontal meters", () => {
  const band = { lo: 20, hi: 80 }
  expect(analogScale(band, 2.5)).toMatchObject({ min: 0, max: 100, scaled: true, alarm: true })
  expect(analogScale({ ...band, orientation: "h" }, 2.5)).toMatchObject({ scaled: false, alarm: false })
  expect(analogScale({ ...band, orientation: "h", min: 0, max: 120 }, 2.5)).toMatchObject({ scaled: true, alarm: true })
})

it("preserves an input draft across cancel and refusal, clears on Escape or dispatch, and keeps 800x480 landscape horizontal", async () => {
  const model = structuredClone(doc)
  const box = { bind: {}, action: {}, props: {}, x: 10, y: 100, w: 850, h: 240 }
  rootChildren(model).splice(0, 1,
    { id: "sp", type: "input", label: "Target level", unit: "%", x: 20, y: 20, w: 200, h: 36,
      bind: { value: "level" }, action: { commit: { kind: "set_value", variable: "level", min: null, max: null, confirm: true } } },
    { ...box, id: "panel", type: "shape", shape: "rect", points: [] },
    { ...box, id: "vessel", type: "symbol", symbol: "tank", props: { label: "Reservoir", unit: "%" },
      x: 120, w: 100, bind: { value: "level" } },
    { ...box, id: "pv", type: "symbol", symbol: "analog", props: { min: 0, max: 100, lo: 20, hi: 80, unit: "%" },
      x: 250, w: 100, bind: { value: "level", sp: "level" } },
  )
  vi.mocked(host.fetchDoc).mockResolvedValue(model)
  render(canvas("operate"))
  const region = await screen.findByRole("region", { name: "Vertical process diagram" })
  // Out-of-band live value (2.5 < lo 20) renders ISA-101 alarm badge and scale rail.
  expect(region.querySelector(".pd-scale")).toBeTruthy()
  expect(region.querySelector("[data-hmi-alarm]")).toBeTruthy()

  fireEvent.click(screen.getByRole("button", { name: /Reservoir/ }))
  const sheet = await screen.findByRole("dialog")
  const sheetInput = sheet.querySelector("input") as HTMLInputElement
  const apply = sheet.querySelector(".hmi-review") as HTMLButtonElement
  expect(apply.disabled).toBe(true)
  fireEvent.change(sheetInput, { target: { value: "55.5" } })
  expect(apply.disabled).toBe(false)
  fireEvent.click(apply)
  expect(await screen.findByText("Confirm action")).toBeTruthy()
  fireEvent.click(screen.getByRole("button", { name: "Cancel" }))
  expect(sheetInput.value).toBe("55.5")
  expect(host.write).not.toHaveBeenCalled()

  // Failed write keeps the draft so the operator does not have to retype.
  vi.mocked(host.write).mockRejectedValueOnce(new Error("busy"))
  fireEvent.click(apply)
  fireEvent.click(await screen.findByRole("button", { name: "Confirm" }))
  await waitFor(() => expect(sheet.textContent).toContain("busy"))
  expect(sheetInput.value).toBe("55.5")

  // A slow response may complete while the operator is editing the next draft.
  let complete!: () => void
  const pending = new Promise<null>(resolve => { complete = () => resolve(null) })
  vi.mocked(host.write).mockReturnValueOnce(pending)
  fireEvent.click(apply)
  fireEvent.click(await screen.findByRole("button", { name: "Confirm" }))
  await waitFor(() => expect(host.write).toHaveBeenCalledTimes(2))
  fireEvent.change(sheetInput, { target: { value: "65" } })
  await act(async () => { complete(); await pending })
  expect(sheetInput.value).toBe("65")

  // Escape clears the local draft without closing the sheet.
  fireEvent.keyDown(sheetInput, { key: "Escape" })
  expect(sheetInput.value).toBe("")
  expect(screen.getByRole("dialog")).toBe(sheet)

  // Confirmed successful write clears the draft.
  fireEvent.change(sheetInput, { target: { value: "60" } })
  fireEvent.click(apply)
  fireEvent.click(await screen.findByRole("button", { name: "Confirm" }))
  await waitFor(() => expect(host.write).toHaveBeenCalledWith("level", 60, "REAL", undefined, "original"))
  expect(sheetInput.value).toBe("")
  fireEvent.click(screen.getByRole("button", { name: "Close" }))

  // Landscape 800x480 industrial panel (776x363 usable) stays horizontal instead of vertical.
  cleanup()
  vi.spyOn(HTMLElement.prototype, "clientWidth", "get").mockReturnValue(800)
  vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(387)
  render(canvas("operate"))
  await screen.findByRole("button", { name: "Overview", pressed: true })
  expect(screen.queryByRole("region", { name: "Vertical process diagram" })).toBeNull()
})

it("keeps late errors on the canvas when the same device sheet is reopened", async () => {
  const model = structuredClone(doc)
  rootChildren(model).splice(0, 1,
    { id: "frame", type: "shape", shape: "rect", points: [], x: 0, y: 0, w: 300, h: 200, props: {}, bind: {}, action: {} },
    { id: "tank", type: "symbol", symbol: "tank", props: { label: "Tank A" }, x: 20, y: 20, w: 80, h: 120,
      bind: { value: "level" }, action: { tap: { kind: "write", variable: "level", value: 10, confirm: true } } },
  )
  vi.mocked(host.fetchDoc).mockResolvedValue(model)
  let failWrite!: (e: Error) => void
  vi.mocked(host.write).mockReturnValueOnce(new Promise<null>((_, reject) => { failWrite = reject }))
  render(canvas("operate"))
  await screen.findByRole("region", { name: "Vertical process diagram" })
  const open = async () => {
    fireEvent.click(await screen.findByRole("button", { name: /Tank A/ }))
    return screen.findByRole("dialog")
  }
  const first = await open()
  fireEvent.click(first.querySelector('[data-hmi-id="tank"][role="button"]')!)
  fireEvent.click(await screen.findByRole("button", { name: "Confirm" }))
  await waitFor(() => expect(host.write).toHaveBeenCalledTimes(1))
  fireEvent.click(screen.getByRole("button", { name: "Close" }))
  const second = await open()
  await act(async () => { failWrite(new Error("earlier write refused")) })
  expect(second.textContent).not.toContain("earlier write refused")
  fireEvent.click(screen.getByRole("button", { name: "Close" }))
  expect(screen.getByRole("alert").textContent).toContain("earlier write refused")
  expect(host.write).toHaveBeenCalledTimes(1)
})

it("scopes sheet errors to the active device, constrains actionable symbols, and sets inputMode safely", async () => {
  const model = structuredClone(doc)
  const box = { bind: {}, action: {}, props: {}, x: 10, y: 120, w: 850, h: 240 }
  rootChildren(model).splice(0, 1,
    { id: "card", type: "shape", shape: "rect", points: [], x: 10, y: 10, w: 300, h: 96, props: {}, bind: {}, action: {} },
    { id: "signed_sp", type: "input", label: "Offset", unit: "bar", x: 20, y: 20, w: 120, h: 36,
      bind: { value: "level" }, action: { commit: { kind: "set_value", variable: "level", min: -20, max: 100, confirm: true } } },
    { id: "pos_sp", type: "input", label: "Limit", unit: "%", x: 150, y: 20, w: 120, h: 36,
      bind: { value: "level" }, action: { commit: { kind: "set_value", variable: "level", min: 0, max: 100, confirm: true } } },
    { ...box, id: "panel", type: "shape", shape: "rect", points: [] },
    { ...box, id: "vessel", type: "symbol", symbol: "tank", props: { label: "Feed Tank", unit: "" },
      x: 120, y: 130, w: 112, h: 196, bind: { value: "level" },
      action: { tap: { kind: "write", variable: "level", value: 10, confirm: true } } },
    { ...box, id: "pv", type: "symbol", symbol: "analog", props: { min: 0, max: 100, unit: "bar" },
      x: 250, y: 130, w: 100, h: 72, bind: { value: "level", sp: "level" } },
    { ...box, id: "gate", type: "symbol", symbol: "valve", x: 410, y: 130, w: 60, h: 60, bind: { open: "gate_state" } },
  )
  vi.mocked(host.fetchDoc).mockResolvedValue(model)
  render(canvas("operate"))
  const region = await screen.findByRole("region", { name: "Vertical process diagram" })

  // Empty tank unit falls back to paired meter's unit; no CJK full-width space in metadata.
  expect(region.textContent).toContain("bar")
  expect(region.textContent).not.toContain("\u3000")

  // Non-negative min gets decimal keypad; signed min keeps full keyboard for minus sign.
  expect(screen.getByRole("textbox", { name: "Offset" }).getAttribute("inputmode")).toBeNull()
  expect(screen.getByRole("textbox", { name: "Limit" }).getAttribute("inputmode")).toBe("decimal")

  // Actionable large tank symbol inside the sheet fits the 52x52 icon slot without duplicating its tag.
  fireEvent.click(screen.getByRole("button", { name: /Feed Tank/ }))
  const tankSheet = await screen.findByRole("dialog")
  const tankAction = tankSheet.querySelector('[data-hmi-id="vessel"][role="button"]')!
  const tankSvg = tankAction.querySelector("svg")!
  expect(tankSvg.getAttribute("width")).toBe("52")
  expect(tankSvg.getAttribute("height")).toBe("52")
  expect(tankAction.querySelectorAll("div[title='Feed Tank']")).toHaveLength(0)

  // A failure from Feed Tank appears in its sheet, not in Read-only Valve or a newly reopened sheet.
  vi.mocked(host.write).mockRejectedValueOnce(new Error("tank busy"))
  fireEvent.click(tankAction)
  fireEvent.click(await screen.findByRole("button", { name: "Confirm" }))
  await waitFor(() => expect(tankSheet.textContent).toContain("tank busy"))
  fireEvent.click(screen.getByRole("button", { name: "Close" }))

  fireEvent.click(screen.getByRole("button", { name: /gate_state/ }))
  const valveSheet = await screen.findByRole("dialog")
  expect(valveSheet.textContent).toContain("Read only")
  expect(valveSheet.textContent).not.toContain("tank busy")
  fireEvent.click(screen.getByRole("button", { name: "Close" }))

  fireEvent.click(screen.getByRole("button", { name: /Feed Tank/ }))
  const reopened = await screen.findByRole("dialog")
  expect(reopened.textContent).not.toContain("tank busy")

  // A delayed failure from Feed Tank after switching to Valve must not appear in Valve's sheet.
  let failWrite!: (e: Error) => void
  vi.mocked(host.write).mockReturnValueOnce(new Promise<null>((_, reject) => { failWrite = reject }))
  fireEvent.click(reopened.querySelector('[data-hmi-id="vessel"][role="button"]')!)
  fireEvent.click(await screen.findByRole("button", { name: "Confirm" }))
  await waitFor(() => expect(host.write).toHaveBeenCalledTimes(2))
  fireEvent.click(screen.getByRole("button", { name: "Close" }))
  fireEvent.click(screen.getByRole("button", { name: /gate_state/ }))
  const valveWhileFailing = await screen.findByRole("dialog")
  await act(async () => { failWrite(new Error("late tank fault")) })
  expect(valveWhileFailing.textContent).not.toContain("late tank fault")
  fireEvent.click(screen.getByRole("button", { name: "Close" }))
  expect(screen.getByRole("alert").textContent).toContain("late tank fault")

  // In Controls view, a geometry-only diagram becomes data-block="empty" so a lone panel can expand.
  const noTapModel = structuredClone(model)
  const vesselNode = rootChildren(noTapModel).find(n => n.id === "vessel")!
  vesselNode.action = {}
  vi.mocked(host.fetchDoc).mockResolvedValue(noTapModel)
  cleanup()
  render(canvas("operate"))
  await screen.findByRole("button", { name: "Overview", pressed: true })
  fireEvent.click(screen.getByRole("button", { name: "Controls" }))
  const blocks = Array.from(screen.getByTestId("hmi-screen").querySelectorAll(".hmi-block"))
  expect(blocks.map(el => el.getAttribute("data-block"))).toEqual(["panel", "empty"])
})
