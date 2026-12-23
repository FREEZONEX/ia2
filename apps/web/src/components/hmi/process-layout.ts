import { bindingVariable } from "@/lib/hmi-binding"
import { variableKey } from "@/lib/snapshot-variable"
import type { HmiBinding } from "@/types/generated/HmiBinding"
import type { HmiNode } from "@/types/generated/HmiNode"
import { panelDecoration, type OperatorSection } from "./operator-layout"

type SymbolNode = Extract<HmiNode, { type: "symbol" }>
type Line = Extract<HmiNode, { type: "shape" }>
export type ProcessItem = {
  device: SymbolNode
  meter?: SymbolNode
  command?: HmiBinding
  feedback?: HmiBinding
  controls: HmiNode[]
  outgoing?: HmiBinding
}
export type ProcessPlan = { items: ProcessItem[]; notes: HmiNode[] }

const supported = new Set(["pump", "motor", "valve", "fan", "conveyor", "tank", "analog"])
const tag = (b?: HmiBinding) => b === undefined ? undefined : bindingVariable(b)
const direct = (b: HmiBinding) => typeof b === "string" || (!b.expr && !b.map)
const name = (n: SymbolNode) => tag(n.bind.value)
const byPosition = (a: HmiNode, b: HmiNode) => a.y - b.y || a.x - b.x

// A bare name can resolve to a qualified reading. Use aliases only to
// rule out ambiguous pairs, never to grant access to a control.
function mayShareReading(n: SymbolNode, reading: string) {
  if (!n.bind.value || !direct(n.bind.value)) return false
  const a = variableKey(bindingVariable(n.bind.value))
  const b = variableKey(reading)
  if (a.includes(".") && b.includes(".")) return a === b
  return a.slice(a.indexOf(".") + 1) === b.slice(b.indexOf(".") + 1)
}

// A generated signal arrow ends at the edge of exactly one equipment glyph.
// Match both ends, including the indicator's actual binding. Never derive a
// write target from the equipment name, a feedback suffix, or a nearby form.
function endsAt(line: Line, nodes: SymbolNode[], first: boolean) {
  const [dx, dy] = line.points[first ? 0 : line.points.length - 1]
  const x = line.x + dx, y = line.y + dy
  const hits = nodes.filter(n => Math.abs(x - n.x - (first ? n.w : 0)) <= 12 &&
    y >= n.y && y <= n.y + n.h)
  return hits.length === 1 ? hits[0] : undefined
}

// A single authored pipe can be flattened if it crosses all equipment
// in one unambiguous direction. Leave branched or backtracking drawings intact.
function pipeOrder(pipe: Line, devices: SymbolNode[]) {
  const pts = pipe.points.map(([x, y]) => [pipe.x + x, pipe.y + y])
  const axis = pts[0][0] === pts.at(-1)![0] ? 1 : 0
  const sign = Math.sign(pts.at(-1)![axis] - pts[0][axis])
  if (!sign || devices.length < 2) return
  const order = new Set<SymbolNode>()
  for (let i = 1; i < pts.length; i++) {
    const [x, y] = pts[i - 1], [u, v] = pts[i]
    if ((u !== x && v !== y) || (pts[i][axis] - pts[i - 1][axis]) * sign < 0) return
    const hits = devices.filter(d => d.x <= Math.max(x, u) && d.x + d.w >= Math.min(x, u) &&
      d.y <= Math.max(y, v) && d.y + d.h >= Math.min(y, v))
    // Travel along this leg, including vertical bends in a horizontal run.
    // If two footprints overlap here, the line cannot establish their order.
    const vertical = x === u
    const start = (d: SymbolNode) => vertical ? d.y : d.x
    hits.sort((a, b) => start(a) - start(b))
    for (let j = 1; j < hits.length; j++) {
      const prev = hits[j - 1]
      if (start(prev) + (vertical ? prev.h : prev.w) > start(hits[j])) return
    }
    if (vertical ? v < y : u < x) hits.reverse()
    for (const d of hits) {
      if (order.has(d) && [...order].at(-1) !== d) return
      order.add(d)
    }
  }
  if (order.size >= 2) return [...order]
}

export function processPlan(block: OperatorSection, blocks: OperatorSection[]): ProcessPlan | null {
  const [frame, ...nodes] = block.nodes
  if (block.kind !== "diagram" || frame.type !== "shape") return null
  const devices: SymbolNode[] = [], indicators: SymbolNode[] = [], lines: Line[] = []
  const notes: HmiNode[] = []
  for (const n of nodes) {
    if (panelDecoration(n)) continue
    if (n.type === "value" || n.type === "text") {
      if (n.type === "text" && n.props.geometry === true) {
        // A dynamic annotation may depend on its position in the drawing.
        if (Object.keys(n.bind).length) return null
      } else notes.push(n)
    } else if (n.type === "symbol" && !n.bind.visible) {
      if (supported.has(n.symbol)) devices.push(n)
      else if (n.symbol === "indicator" && n.props.geometry && !n.action.tap && n.bind.on &&
        Object.keys(n.bind).length === 1) indicators.push(n)
      else return null
    } else if (n.type === "shape" && ["line", "polyline"].includes(n.shape) && n.props.arrow === true &&
      n.points.length >= 2 && n.bind.flow && Object.keys(n.bind).length === 1) lines.push(n)
    else return null
  }
  if (!devices.length || devices.length > 128 || lines.length > 256) return null
  const items = devices.sort(byPosition).map((device): ProcessItem => ({
    device, controls: [], feedback: device.symbol === "valve" ? device.bind.open : device.bind.running,
  }))
  const consumed = new Set<SymbolNode>()
  const pipes: Line[] = []
  for (const line of lines) {
    const binding = line.bind.flow!
    const matching = indicators.filter(i => tag(i.bind.on) === tag(binding) && direct(i.bind.on!) && direct(binding))
    const input = endsAt(line, matching, true), output = endsAt(line, matching, false)
    if (!input && !output) { pipes.push(line); continue }
    const endpoint = endsAt(line, devices, !!output)
    const item = items.find(i => i.device === endpoint)
    if (!item || (input && output) || consumed.has((input ?? output)!)) return null
    if (input) {
      if (item.command) return null
      item.command = binding
      consumed.add(input)
    } else {
      if (!item.feedback || !direct(item.feedback) || tag(item.feedback) !== tag(binding)) return null
      consumed.add(output!)
    }
  }
  if (consumed.size !== indicators.length) return null

  // An explicit material path is optional. Signal arrows alone never define one.
  const path = frame.props.processPath
  const flows = frame.props.processFlows
  const chain: SymbolNode[] = []
  const signals: HmiBinding[] = []
  if (path !== undefined || flows !== undefined) {
    if (pipes.length || !Array.isArray(path) || !Array.isArray(flows) ||
      path.length < 2 || new Set(path).size !== path.length || flows.length !== path.length - 1) return null
    for (const id of path) {
      const device = devices.find(n => n.id === id)
      if (!device) return null
      chain.push(device)
    }
    for (const id of flows) {
      const flow = lines.find(n => n.id === id)?.bind.flow
      if (!flow) return null
      signals.push(flow)
    }
  } else if (pipes.length) {
    const equipment = devices.filter(n => n.symbol !== "analog")
    const edges = new Map<SymbolNode, { next: SymbolNode; flow: HmiBinding }>()
    const incoming = new Set<SymbolNode>()
    for (const pipe of pipes) {
      const order = pipeOrder(pipe, equipment)
      if (!order) return null
      for (let i = 1; i < order.length; i++) {
        const prev = order[i - 1], next = order[i]
        if (edges.has(prev) || incoming.has(next)) return null
        edges.set(prev, { next, flow: pipe.bind.flow! })
        incoming.add(next)
      }
    }
    const starts = equipment.filter(d => !incoming.has(d))
    if (starts.length !== 1) return null
    chain.push(starts[0])
    for (let edge = edges.get(starts[0]); edge; edge = edges.get(edge.next)) {
      chain.push(edge.next)
      signals.push(edge.flow)
    }
    if (chain.length !== equipment.length) return null
  }

  // Pair only one-to-one readings. Drawing order cannot decide which
  // vessel inherits a meter's setpoint when several share the same value.
  const paired = new Set<SymbolNode>()
  const controls = blocks.filter(b => b.kind === "panel" || b.kind === "rows").flatMap(b => b.nodes)
  for (const item of items) {
    const d = item.device
    const reading = name(d)
    if (d.symbol === "tank" && !d.bind.sp && reading && direct(d.bind.value!) &&
        !devices.some(n => n !== d && n.symbol === "tank" && mayShareReading(n, reading))) {
      const meters = devices.filter(n => n.symbol === "analog" && mayShareReading(n, reading) &&
        !n.action.tap && !chain.includes(n) &&
        Object.keys(n.bind).every(k => k === "value" || k === "sp"))
      if (meters.length === 1 && name(meters[0]) === reading) {
        item.meter = meters[0]
        paired.add(meters[0])
      }
    }
    const sp = item.meter?.bind.sp ?? d.bind.sp
    const target = item.command ?? (sp && direct(sp) ? sp : undefined)
    if (d.action.tap) item.controls.push(d)
    if (target) {
      for (const n of controls) {
        // An input may also carry a tap action on its wrapper. Do not bring
        // that second gesture into another device's sheet.
        const a = n.type === "input" && !n.action.tap ? n.action.commit :
          n.type === "button" || (n.type === "symbol" && n.symbol === "switch") ? n.action.tap : undefined
        if (a && a.kind !== "nav" && a.variable === tag(target)) item.controls.push(n)
      }
    }
  }
  const ordered = chain.map((d, index) => {
    const item = items.find(i => i.device === d)!
    item.outgoing = signals[index]
    return item
  })
  return { items: [...ordered, ...items.filter(i => !paired.has(i.device) && !chain.includes(i.device))], notes }
}
