/** @vitest-environment jsdom */
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react"
import { afterEach, beforeEach, expect, it, vi } from "vitest"
import { HmiPane } from "./HmiPane"
import { hmiLiveStore } from "@/state/hmi-live"
import type { HmiDoc } from "@/types/generated/HmiDoc"
import type { HmiNode } from "@/types/generated/HmiNode"
import type { HmiOp } from "@/types/generated/HmiOp"

const runtime = vi.hoisted(() => ({
  project: { name: "", path: "" },
  currentHmi: "overview",
  selectHmi: vi.fn(),
  attached: null,
}))
vi.mock("@/state/runtime", () => ({ useRuntime: () => runtime }))

type Disk = { doc: HmiDoc; seq: number }
type Write = { project: string; version: string | null; op: HmiOp }
let disks: Map<string, Disk>
let writes: Write[]
let holdResponse: Promise<void> | undefined

const version = (disk: Disk) => `"r${disk.seq}"`
function child(doc: HmiDoc): HmiNode {
  if (doc.root.type !== "group") throw new Error("fixture root")
  return doc.root.children[0]
}
function addProject(project: string, text: string) {
  const doc: HmiDoc = {
    title: project, version: 1, level: 2, grid: { w: 1000, h: 800, snap: 8 },
    root: {
      id: "root", type: "group", layout: "absolute", gap: 0, x: 0, y: 0, w: 0, h: 0, bind: {}, action: {},
      children: [
        { id: "label", type: "text", text, style: "section", props: {}, x: 10, y: 40, w: 140, h: 30, bind: {}, action: {} },
      ],
    },
  }
  disks.set(project, { doc, seq: 1 })
}
function openProject(name: string) { runtime.project = { name, path: `/fixtures/${name}` } }
function externalSet(project: string, patch: Record<string, unknown>) {
  const disk = disks.get(project)!
  Object.assign(child(disk.doc), patch)
  disk.seq++
  hmiLiveStore.upserted(project, "overview", ["label"])
}
function field(name: string) {
  const inspector = screen.getByRole("complementary", { name: "Element properties" })
  return within(inspector).getAllByRole<HTMLInputElement>("textbox", { name })[0]
}
function edit(name: string, value: string) {
  const input = field(name)
  fireEvent.change(input, { target: { value } })
  fireEvent.blur(input)
}
async function arrange(text: string) {
  fireEvent.click(screen.getByRole("button", { name: "Arrange" }))
  fireEvent.pointerDown((await screen.findByText(text)).closest("[data-hmi-id]")!)
}
function holdNextWrite() {
  let release!: () => void
  holdResponse = new Promise<void>(resolve => { release = resolve })
  return release
}

beforeEach(() => {
  disks = new Map()
  writes = []
  holdResponse = undefined
  vi.stubGlobal("ResizeObserver", class {
    constructor(private callback: () => void) {}
    observe() { this.callback() }
    disconnect() {}
  })
  vi.stubGlobal("fetch", vi.fn(async (path: string, init?: RequestInit) => {
    if (path === "/api/hmi-symbols") return Response.json([])
    if (path === "/api/project/variables") return Response.json({ variables: [] })
    if (path === "/api/runtime/status") return Response.json({ running: false, device_health: [] })
    if (path.endsWith("/check")) return Response.json([])
    const headers = new Headers(init?.headers)
    const project = decodeURIComponent(headers.get("X-IA2-Project") ?? "")
    const disk = disks.get(project)
    if (!disk) throw new Error(`Unexpected request ${path} for ${project}`)
    if (path === "/api/hmi/overview") return Response.json(disk.doc, { headers: { ETag: version(disk) } })
    const [op] = (JSON.parse(String(init?.body)) as { ops: HmiOp[] }).ops
    const match = headers.get("If-Match")
    writes.push({ project, version: match, op })
    if (match !== version(disk)) return new Response("document changed since it was read", { status: 412 })
    if (op.op !== "update_node") throw new Error("expected a property edit")
    Object.assign(child(disk.doc), op.patch)
    disk.seq++
    const response = Response.json({ touched: [op.id], issues: [] }, { headers: { "X-IA2-Version": version(disk) } })
    const held = holdResponse
    holdResponse = undefined
    await held
    return response
  }))
})
afterEach(() => {
  cleanup()
  vi.unstubAllGlobals()
})

it("keeps the typed draft and its original version through an SSE refresh and explicit recovery", async () => {
  addProject("conflict", "Original")
  openProject("conflict")
  render(<HmiPane />)
  await arrange("Original")
  fireEvent.change(field("text"), { target: { value: "B draft" } })
  act(() => externalSet("conflict", { text: "A saved" }))
  await screen.findByText("A saved")
  expect(field("text").value).toBe("B draft")
  fireEvent.blur(field("text"))
  await screen.findByText(/412: Changed on disk/)
  expect(writes.map((write) => write.version)).toEqual(['"r1"'])
  expect(child(disks.get("conflict")!.doc)).toMatchObject({ text: "A saved" })
  expect(field("text").value).toBe("B draft")
  expect(screen.queryByRole("button", { name: "Apply retained edits" })).toBeNull()
  fireEvent.click(screen.getByRole("button", { name: "Reload to review" }))
  const apply = await screen.findByRole("button", { name: "Apply retained edits" })
  expect(writes).toHaveLength(1)
  fireEvent.click(apply)
  await screen.findByText("B draft")
  expect(writes.map((write) => write.version)).toEqual(['"r1"', '"r2"'])
  expect(child(disks.get("conflict")!.doc)).toMatchObject({ text: "B draft" })
})

it("uses a write acknowledgement to serialize rapid edits from the same document", async () => {
  addProject("rapid", "Original")
  openProject("rapid")
  render(<HmiPane />)
  await arrange("Original")
  const release = holdNextWrite()
  edit("text", "first")
  edit("x", "80")
  expect(writes.map((write) => write.version)).toEqual(['"r1"'])
  await act(async () => release())
  await waitFor(() => expect(writes.map((write) => write.version)).toEqual(['"r1"', '"r2"']))
  await screen.findByText("first")
  expect(child(disks.get("rapid")!.doc)).toMatchObject({ x: 80, text: "first" })
  expect(screen.queryByText(/412: Changed on disk/)).toBeNull()
})

it("keeps a draft and a delayed save with their original project despite an identical screen slug", async () => {
  addProject("first", "First project")
  addProject("second", "Second project")
  openProject("first")
  const ui = render(<HmiPane />)
  await arrange("First project")
  // Commit the X edit, then leave a text field before blur commits it.
  const release = holdNextWrite()
  edit("x", "80")
  fireEvent.change(field("text"), { target: { value: "First draft" } })
  openProject("second")
  ui.rerender(<HmiPane />)
  await arrange("Second project")
  await act(async () => release())
  expect(field("text").value).toBe("Second project")
  edit("text", "Second committed")
  await waitFor(() => expect(writes).toHaveLength(2))
  expect(writes.map(({ project, version }) => [project, version])).toEqual([
    ["first", '"r1"'], ["second", '"r1"'],
  ])
  openProject("first")
  ui.rerender(<HmiPane />)
  await waitFor(() => expect(field("text").value).toBe("First draft"))
  fireEvent.blur(field("text"))
  await screen.findByText(/412: Changed on disk/)
  expect(writes.at(-1)).toMatchObject({ project: "first", version: '"r1"' })
  expect(child(disks.get("first")!.doc)).toMatchObject({ x: 80, text: "First project" })
  expect(child(disks.get("second")!.doc)).toMatchObject({ text: "Second committed" })
})
