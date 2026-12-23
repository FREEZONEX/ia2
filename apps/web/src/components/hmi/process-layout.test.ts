import { expect, it } from "vitest"
import type { HmiNode } from "@/types/generated/HmiNode"
import flow from "../../../../../examples/modbus_loopback/hmi/flow.hmi.json"
import { operatorLayout, type OperatorSection } from "./operator-layout"
import { processPlan } from "./process-layout"

it("follows an authored pipe, keeps readings and associates only exact setpoint actions", () => {
  const nodes = flow.root.children.map(n => ({ bind: {}, props: {}, action: {}, ...n }) as HmiNode)
  const { blocks } = operatorLayout(nodes)
  const diagram = blocks.find(b => b.kind === "diagram")!
  const original = structuredClone(nodes)
  const plan = processPlan(diagram, blocks)!
  expect(plan.items.map(i => i.device.id)).toEqual(["pump", "valve", "measured"])
  expect(plan.items[0].outgoing).toBe("flow_fb")
  expect(plan.items[0].controls).toHaveLength(0)
  expect(plan.items[2].controls.map(n => n.id)).toEqual(["setpoint", "low", "high"])
  expect(plan.notes.map(n => n.id)).toEqual(["process", "command", "echo"])
  expect(nodes).toEqual(original)
  const pipe = diagram.nodes[2]
  if (pipe.type !== "shape") throw new Error()
  pipe.points.reverse()
  expect(processPlan(diagram, blocks)?.items[0].device.id).toBe("valve")
  diagram.nodes.push({ ...pipe, id: "branch" })
  expect(processPlan(diagram, blocks)).toBeNull()
})

const box = { x: 0, y: 0, w: 500, h: 100, action: {}, bind: {}, props: {} }
function signal(tag: string): OperatorSection {
  return { kind: "diagram", nodes: [
    { ...box, id: "frame", type: "shape", shape: "rect", points: [] },
    { ...box, id: "light", type: "symbol", symbol: "indicator", props: { geometry: true }, bind: { on: tag }, w: 100 },
    { ...box, id: "edge", type: "shape", shape: "line", x: 110, w: 80, points: [[0,50],[80,50]],
      props: { arrow: true }, bind: { flow: tag } },
    { ...box, id: "unit", x: 200, w: 60, type: "symbol", symbol: "fan", bind: { running: "A.speed_ok" } },
    { ...box, id: "other", x: 320, w: 60, type: "symbol", symbol: "conveyor", bind: { running: "B.feedback" } },
  ] }
}
const controls: OperatorSection = { kind: "panel", nodes: ["A", "B"].map(id => ({
  ...box, id, type: "symbol", symbol: "switch", bind: { on: id + ".run" },
  action: { tap: { kind: "toggle", variable: id + ".run", confirm: true } },
})) }

it("keeps command and feedback distinct, never invents a pipe or matches another instance", () => {
  const block = signal("B.run")
  const plan = processPlan(block, [block, controls])!
  expect(plan.items[0].feedback).toBe("A.speed_ok")
  expect(plan.items[0].controls.map(n => n.id)).toEqual(["B"])
  expect(plan.items[0].outgoing).toBeUndefined()
  expect(plan.items[1].controls).toEqual([])
  expect(processPlan(signal("run"), [controls])!.items[0].controls).toEqual([])
  block.nodes[4].x = 201
  expect(processPlan(block, [controls])).toBeNull()
})

it("uses only a declared device sequence and rejects invalid references or hidden devices", () => {
  const block = signal("B.run")
  const frame = block.nodes[0]
  if (frame.type !== "shape") throw new Error()
  frame.props = { processPath: ["other", "unit"], processFlows: ["edge"] }
  const plan = processPlan(block, [controls])!
  expect(plan.items[0].device.id).toBe("other")
  expect(plan.items[0].outgoing).toBe("B.run")
  frame.props.processFlows = ["absent"]
  expect(processPlan(block, [controls])).toBeNull()
  frame.props = {}
  block.nodes[3].bind.visible = "hide"
  expect(processPlan(block, [controls])).toBeNull()
})

it("does not expose an input's unrelated tap action or discard bound annotations", () => {
  const block = signal("B.run")
  const input: HmiNode = { ...box, id: "draft", type: "input", label: "Speed", unit: "",
    action: { commit: { kind: "set_value", variable: "B.run", min: null, max: null, confirm: true },
      tap: { kind: "toggle", variable: "A.run", confirm: false } } }
  expect(processPlan(block, [{ kind: "rows", nodes: [input] }])?.items[0].controls).toEqual([])
  block.nodes.push({ ...box, id: "warning", type: "text", text: "Hot", style: "section",
    props: { geometry: true }, bind: { visible: "overheat" } })
  expect(processPlan(block, [])).toBeNull()
})

it("orders shuffled devices on a multi-segment path and declines cycles, forks and disconnected equipment", () => {
  const device = (id: string, x: number): HmiNode => ({ ...box, id, x, w: 60, type: "symbol", symbol: "valve", bind: { open: id } })
  const edge = (x: number, dx: number, flow: string): HmiNode => ({
    ...box, id: flow, type: "shape", shape: "line", x, w: Math.abs(dx), props: { arrow: true },
    points: [[0, 50], [dx, 50]], bind: { flow },
  })
  const block = signal("B.run")
  block.nodes.splice(1, 4, device("out", 400), device("in", 0), device("mid", 200),
    edge(260, 140, "second"), edge(60, 140, "first"))
  expect(processPlan(block, [])?.items.map(i => [i.device.id, i.outgoing])).toEqual([
    ["in", "first"], ["mid", "second"], ["out", undefined],
  ])
  block.nodes.push(edge(400, -340, "loop"))
  expect(processPlan(block, [])).toBeNull()
  block.nodes.pop()
  block.nodes.push(edge(260, 140, "fork"))
  expect(processPlan(block, [])).toBeNull()
  block.nodes.splice(4, 1)
  block.nodes.pop()
  expect(processPlan(block, [])).toBeNull()
})

it("orders equipment along each bend and declines overlapping hits", () => {
  const valve = (id: string, y: number): HmiNode => ({
    ...box, id, x: 90, y, w: 20, h: 20, type: "symbol", symbol: "valve", bind: { open: id },
  })
  const pipe: HmiNode = { ...box, id: "pipe", type: "shape", shape: "polyline", h: 180,
    points: [[0, 180], [100, 180], [100, 20], [220, 20]], props: { arrow: true }, bind: { flow: "rate" } }
  const block = signal("B.run")
  block.nodes[0].h = 200
  block.nodes.splice(1, 4, valve("upper", 50), valve("lower", 120), pipe)
  expect(processPlan(block, [])?.items.map(i => i.device.id)).toEqual(["lower", "upper"])
  block.nodes[1].y = 115
  expect(processPlan(block, [])).toBeNull()
})

const setpointForm: OperatorSection = { kind: "rows", nodes: [
  { ...box, id: "setB", type: "input", label: "B target", unit: "%", y: 120, bind: { value: "B.target" },
    action: { commit: { kind: "set_value", variable: "B.target", min: 0, max: 100, confirm: true } } },
] }

it("keeps the meter's setpoint independent when two tanks share one reading in either order", () => {
  const tank = (id: string, x: number): HmiNode => ({
    ...box, id, x, w: 60, type: "symbol", symbol: "tank", bind: { value: "level" },
  })
  const meter: HmiNode = { ...box, id: "meter", x: 320, w: 60, type: "symbol", symbol: "analog",
    bind: { value: "level", sp: "B.target" } }
  const frame: HmiNode = { ...box, id: "frame", type: "shape", shape: "rect", points: [] }
  const items = (...tanks: HmiNode[]) => {
    const { blocks } = operatorLayout([frame, ...tanks, meter, ...setpointForm.nodes])
    return processPlan(blocks[0], blocks)!.items.map(i => [i.device.id, i.controls.map(n => n.id)])
  }
  expect(items(tank("A", 10), tank("B", 170))).toEqual([["A", []], ["B", []], ["meter", ["setB"]]])
  expect(items(tank("A", 170), tank("B", 10))).toEqual([["B", []], ["A", []], ["meter", ["setB"]]])
  expect(items(tank("B", 170))).toEqual([["B", ["setB"]]])
})

it.each([
  ["level", "LEVEL", "tank", false],
  ["level", "B.level", "tank", false],
  ["B.level", "LEVEL", "tank", false],
  ["B.level", "b.LEVEL", "analog", false],
  ["B.level", "A.level", "tank", true],
  ["B.level", "B.level_2", "analog", true],
] as const)("checks %s against %s on a second %s before pairing a setpoint", (value, other, symbol, unique) => {
  const block: OperatorSection = { kind: "diagram", nodes: [
    { ...box, id: "frame", type: "shape", shape: "rect", points: [] },
    { ...box, id: "tank", type: "symbol", symbol: "tank", w: 60, bind: { value } },
    { ...box, id: "second", type: "symbol", symbol, x: 120, w: 60, bind: { value: other } },
    { ...box, id: "meter", type: "symbol", symbol: "analog", x: 240, w: 60, bind: { value, sp: "B.target" } },
  ] }
  const items = processPlan(block, [block, setpointForm])!.items
  expect(items.filter(i => i.controls.length).map(i => i.device.id)).toEqual([unique ? "tank" : "meter"])
  expect(items[0].meter?.id).toBe(unique ? "meter" : undefined)
})

it("never grants a setpoint control on a case-insensitive match alone", () => {
  const block: OperatorSection = { kind: "diagram", nodes: [
    { ...box, id: "frame", type: "shape", shape: "rect", points: [] },
    { ...box, id: "tank", type: "symbol", symbol: "tank", w: 60, bind: { value: "level" } },
    { ...box, id: "meter", type: "symbol", symbol: "analog", x: 120, w: 60, bind: { value: "LEVEL", sp: "B.target" } },
  ] }
  const plan = () => processPlan(block, [block, setpointForm])!.items
  expect(plan().map(i => i.controls.map(n => n.id))).toEqual([[], ["setB"]])
  block.nodes[2].bind = { value: "level", sp: "B.TARGET" }
  expect(plan().map(i => i.controls)).toEqual([[]])
})
