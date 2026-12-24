import { expect, it } from "vitest"
import type { HmiNode } from "@/types/generated/HmiNode"
import cycle from "../../../../../examples/operation_smoke/hmi/cycle.hmi.json"
import flow from "../../../../../examples/modbus_loopback/hmi/flow.hmi.json"
import { diagramOnly, hasControls, operatorLayout } from "./operator-layout"

// Disk JSON omits defaults supplied by the typed project reader.
function readNodes(screen: { root: { children: object[] } }): HmiNode[] {
  return screen.root.children.map(n => ({ action: {}, bind: {}, props: {}, ...n }) as HmiNode)
}

it("reflows an operation form in source order without changing the file model", () => {
  const nodes = readNodes(cycle)
  const original = structuredClone(nodes)
  const { blocks, initial } = operatorLayout(nodes)
  expect(initial).toBe("controls")
  expect(blocks.flatMap(b => b.nodes)).toEqual(original)
  expect(blocks.find(b => b.nodes[0].type === "operation")?.kind).toBe("wide")
})

it("keeps pump, pipe, valve, readings and labels together and reflows the neighboring form", () => {
  const nodes = readNodes(flow)
  const { blocks, initial } = operatorLayout(nodes)
  expect(initial).toBe("overview")
  expect(blocks.map(b => b.kind)).toEqual(["heading", "wide", "panel", "diagram", "wide"])
  expect(blocks[3].nodes.map(n => n.id)).toEqual(["plant_frame", "process", "pipe", "pump", "valve", "command", "echo", "measured"])
  expect(blocks.flatMap(b => b.nodes)).toEqual(nodes)
})

it("distinguishes generated separators from bound lines and preserves diagram-only and unframed drawings", () => {
  const [bar, frame, field] = readNodes(flow).slice(2, 5)
  const rule: HmiNode = { id: "separator", type: "shape", shape: "line", points: [[0, 0], [192, 0]],
    props: { stroke: "var(--hmi-faint)", stroke_width: 1 }, x: 32, y: 88, w: 192, h: 1, action: {}, bind: {} }
  expect(operatorLayout([bar, frame, rule, field]).initial).toBe("controls")
  const arrow = { ...rule, props: { ...rule.props, arrow: true } }
  expect(operatorLayout([bar, frame, arrow, field]).initial).toBe("overview")
  const line = { ...rule, bind: { flow: "feedback" } }
  expect(operatorLayout([bar, frame, line, field]).initial).toBe("overview")
  expect(operatorLayout([frame, line]).initial).toBe("fit")
  expect(operatorLayout([bar, line, field]).initial).toBe("fit")
  expect(operatorLayout([bar, frame, { ...line, w: frame.w + 1 }]).initial).toBe("fit")
  expect(operatorLayout([{ ...frame, bind: { fill: "feedback" } }, field]).initial).toBe("fit")
})

it("preserves a nested drawing and keeps actionable equipment reachable in Controls", () => {
  const pump = readNodes(flow).find(n => n.id === "pump")!
  expect(diagramOnly(pump)).toBe(true)
  expect(hasControls([pump])).toBe(false)
  const tap: HmiNode = { ...pump, action: { tap: { kind: "nav", target: "details" } } }
  expect(diagramOnly(tap)).toBe(false)
  const group: HmiNode = { id: "g", type: "group", layout: "absolute", gap: 0,
    x: 0, y: 0, w: 600, h: 300, bind: {}, action: {}, children: [tap] }
  expect(hasControls([group])).toBe(true)
  expect(operatorLayout([group]).initial).toBe("fit")
})

it("does not clip an overflowing child or a pipe whose points extend beyond the panel", () => {
  const [bar, frame, field] = readNodes(flow).slice(2, 5)
  const group: HmiNode = {
    id: "group", type: "group", layout: "absolute", gap: 0, bind: {}, action: {},
    x: frame.x + 4, y: frame.y + 4, w: 80, h: 64,
    children: [{ ...field, x: frame.w - 32, y: 0 }],
  }
  const pipe: HmiNode = {
    id: "pipe", type: "shape", shape: "polyline", points: [[0, 0], [frame.w, 0]],
    props: {}, bind: {}, action: {}, x: frame.x + 4, y: frame.y + 4, w: 80, h: 16,
  }
  expect(operatorLayout([bar, frame, field, group]).initial).toBe("fit")
  expect(operatorLayout([bar, frame, field, pipe]).initial).toBe("fit")
})
