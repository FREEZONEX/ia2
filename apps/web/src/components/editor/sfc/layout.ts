/**
 * True directed-graph flowchart layout engine for IEC 61131-3 SFC.
 *
 * Replaces the legacy linear HTML stack with a topological Sugiyama-style
 * layered layout rooted at `initial_step`:
 *   - Forward edges flow top-to-bottom along exact step centers.
 *   - Selection divergences (1 step -> N transitions) draw a horizontal
 *     IEC branch rail with priority badges (#1, #2, ...) matching IA2's
 *     first-match-wins evaluation order.
 *   - Selection convergences (N transitions -> 1 step) join cleanly on a
 *     convergence rail above the target step.
 *   - Cycles / back-edges (e.g. `DRAIN -> IDLE` or self-loops) route out
 *     the bottom through their transition bar and climb dedicated staggered
 *     left-margin return channels with rounded 90-degree bends and arrowheads.
 *   - Unreachable steps sit cleanly below without misleading fall-through wires.
 */
import type { SfcAction } from "@/types/generated/SfcAction"
import type { SfcProgram } from "@/types/generated/SfcProgram"
import type { SfcTransition } from "@/types/generated/SfcTransition"

export const STEP_MIN_W = 166
export const STEP_H = 44
export const ACTION_STEM_W = 20
export const ACTION_ROW_H = 26
export const ACTION_ROW_GAP = 5
export const ACTION_QUAL_W = 24
export const ACTION_MAX_W = 300
export const TRANS_BAR_W = 36
export const TRANS_BAR_H = 5
export const LAYER_GAP_BASE = 74
export const COL_GAP = 44
export const RETURN_LANE_PITCH = 28
export const CANVAS_PAD_X = 36
export const CANVAS_PAD_Y = 36

export interface ActionBoxLayout {
  index: number
  action: SfcAction
  x: number
  y: number
  w: number
  h: number
}

export interface StepNodeLayout {
  name: string
  isInitial: boolean
  reachable: boolean
  layer: number
  col: number
  /** Top-left of the step box itself (not including right-side actions). */
  x: number
  y: number
  w: number
  h: number
  /** Horizontal center of the step box (spine X). */
  cx: number
  /** Bottom of the combined step + action block (for layer height). */
  blockBottom: number
  actions: ActionBoxLayout[]
  /** Position of the optional inline `+ action` pill (when not readOnly). */
  addActionPos: { x: number; y: number }
}

export interface TransitionEdgeLayout {
  /** Global index in `prog.transitions`. */
  index: number
  /** 1-based evaluation priority among transitions leaving `from` (only shown when siblingCount > 1). */
  priority: number
  siblingCount: number
  transition: SfcTransition
  kind: "forward" | "back" | "self"
  /** Center of the IEC horizontal transition bar. */
  barX: number
  barY: number
  /** Label anchor to the right of the transition bar. */
  labelX: number
  labelY: number
  labelW: number
  label: string
  /** Pre-bar path (source step bottom -> top of transition bar). */
  prePath: string
  /** Post-bar path (bottom of transition bar -> target step top). */
  postPath: string
  /** Arrowhead tip at target step entry (pointing downward into target top). */
  arrowTip: { x: number; y: number }
}

export interface DivergenceRail {
  stepName: string
  y: number
  x1: number
  x2: number
  stemX: number
  stemY1: number
}

export interface ConvergenceRail {
  stepName: string
  y: number
  x1: number
  x2: number
  stemX: number
  stemY2: number
}

export interface SfcLayout {
  width: number
  height: number
  steps: StepNodeLayout[]
  stepByName: Map<string, StepNodeLayout>
  edges: TransitionEdgeLayout[]
  divergenceRails: DivergenceRail[]
  convergenceRails: ConvergenceRail[]
}

/** Build an SVG path string with smooth quadratic 90-degree corners. */
export function roundedOrthoPath(
  rawPoints: Array<{ x: number; y: number }>,
  radius = 8,
): string {
  // Collapse consecutive duplicate points and collinear middle points.
  const pts: Array<{ x: number; y: number }> = []
  for (const p of rawPoints) {
    const last = pts[pts.length - 1]
    if (!last || Math.hypot(p.x - last.x, p.y - last.y) > 0.5) {
      pts.push(p)
    }
  }
  const clean: Array<{ x: number; y: number }> = []
  for (let i = 0; i < pts.length; i++) {
    if (i > 0 && i < pts.length - 1) {
      const a = clean[clean.length - 1]
      const b = pts[i]
      const c = pts[i + 1]
      const sameX = Math.abs(a.x - b.x) < 0.5 && Math.abs(b.x - c.x) < 0.5
      const sameY = Math.abs(a.y - b.y) < 0.5 && Math.abs(b.y - c.y) < 0.5
      if (sameX || sameY) continue
    }
    clean.push(pts[i])
  }
  if (clean.length === 0) return ""
  if (clean.length === 1) return `M ${clean[0].x} ${clean[0].y}`

  let d = `M ${clean[0].x} ${clean[0].y}`
  for (let i = 1; i < clean.length - 1; i++) {
    const prev = clean[i - 1]
    const cur = clean[i]
    const next = clean[i + 1]
    const dx1 = cur.x - prev.x
    const dy1 = cur.y - prev.y
    const len1 = Math.hypot(dx1, dy1)
    const dx2 = next.x - cur.x
    const dy2 = next.y - cur.y
    const len2 = Math.hypot(dx2, dy2)
    const r = Math.min(radius, len1 / 2, len2 / 2)
    if (r < 1) {
      d += ` L ${cur.x} ${cur.y}`
      continue
    }
    const sx = cur.x - (dx1 / len1) * r
    const sy = cur.y - (dy1 / len1) * r
    const ex = cur.x + (dx2 / len2) * r
    const ey = cur.y + (dy2 / len2) * r
    d += ` L ${sx} ${sy} Q ${cur.x} ${cur.y} ${ex} ${ey}`
  }
  const last = clean[clean.length - 1]
  d += ` L ${last.x} ${last.y}`
  return d
}

function measureTextWidth(text: string, charPx = 7.4): number {
  let w = 0
  for (const ch of text) {
    // Wide CJK / fullwidth glyphs take ~1.7x Latin monospace width.
    w += ch.charCodeAt(0) > 0x2e7f ? charPx * 1.7 : charPx
  }
  return Math.ceil(w)
}

function measureStepWidth(name: string): number {
  return Math.max(STEP_MIN_W, measureTextWidth(name, 8.4) + 70)
}

function measureActionWidth(action: SfcAction): number {
  const firstLine = (action.body || "empty — add ST").split("\n")[0] ?? ""
  return Math.min(
    ACTION_MAX_W,
    Math.max(116, ACTION_QUAL_W + measureTextWidth(firstLine, 7.2) + 22),
  )
}

/** Clip to a measured width, including wide glyphs. Keep original text
 * in the editor and the accessible title, even on a crowded fork. */
export function fitLabel(text: string, width: number, charPx: number) {
  const clean = text.replace(/\s+/g, " ").trim()
  if (measureTextWidth(clean, charPx) <= width) return clean
  let result = ""
  let remaining = width - charPx * 2
  for (const ch of clean) {
    remaining -= measureTextWidth(ch, charPx)
    if (remaining < 0) break
    result += ch
  }
  return result + "…"
}

function labelFor(t: SfcTransition, multi: boolean) {
  const text = fitLabel(t.condition || "TRUE", 238, 7.4)
  // Reserve the status dot even offline, so going online never moves a fork.
  const width = Math.max(68, measureTextWidth(text, 7.4) + (multi ? 56 : 30))
  return { text, width }
}

export function layoutSfc(prog: SfcProgram, readOnly = false): SfcLayout {
  if (prog.steps.length === 0) {
    return {
      width: 480,
      height: 200,
      steps: [],
      stepByName: new Map(),
      edges: [],
      divergenceRails: [],
      convergenceRails: [],
    }
  }

  const stepMap = new Map(prog.steps.map((s) => [s.name, s]))
  const stepOrder = new Map(prog.steps.map((s, idx) => [s.name, idx]))
  const initialName = stepMap.has(prog.initial_step)
    ? prog.initial_step
    : prog.steps[0].name

  // Indexed outbound/inbound transitions (ignoring dangling targets safely).
  const outbound = new Map<string, Array<{ t: SfcTransition; index: number }>>()
  const inbound = new Map<string, Array<{ t: SfcTransition; index: number }>>()
  for (const s of prog.steps) {
    outbound.set(s.name, [])
    inbound.set(s.name, [])
  }
  prog.transitions.forEach((t, index) => {
    if (stepMap.has(t.from)) {
      outbound.get(t.from)!.push({ t, index })
    }
    if (stepMap.has(t.to)) {
      inbound.get(t.to)!.push({ t, index })
    }
  })

  // 1. Classify back-edges via DFS from initial step (then remaining components)
  //    so cycle returns (e.g. DRAIN -> IDLE) don't break topological ranking.
  const backEdgeIndices = new Set<number>()
  const visited = new Set<string>()
  const onStack = new Set<string>()
  const reachable = new Set<string>()

  // Iterative DFS also produces a topological order once return edges
  // have been set aside. A long chain must not consume the JS call stack.
  const finished: string[] = []
  for (const root of [initialName, ...stepMap.keys()]) {
    if (visited.has(root)) continue
    const stack = [{ name: root, next: 0 }]
    while (stack.length) {
      const frame = stack[stack.length - 1]
      const name = frame.name
      if (frame.next === 0) {
        visited.add(name)
        onStack.add(name)
        if (root === initialName) reachable.add(name)
      }
      const edge = outbound.get(name)?.[frame.next++]
      if (!edge) {
        finished.push(name)
        onStack.delete(name)
        stack.pop()
      } else if (onStack.has(edge.t.to)) {
        backEdgeIndices.add(edge.index)
      } else if (stepMap.has(edge.t.to) && !visited.has(edge.t.to)) {
        stack.push({ name: edge.t.to, next: 0 })
      }
    }
  }

  // 2. Longest path in one pass per component. Orphans stay below the
  // reachable graph and cannot move its initial step.
  finished.reverse()
  const layerOf = new Map<string, number>()
  let base = 0
  for (const connected of [true, false]) {
    let bottom = base
    for (const name of finished) {
      if (reachable.has(name) !== connected) continue
      const level = layerOf.get(name) ?? base
      layerOf.set(name, level)
      bottom = Math.max(level, bottom)
      for (const { t, index } of outbound.get(name) ?? []) {
        if (!stepMap.has(t.to) || backEdgeIndices.has(index) || reachable.has(t.to) !== connected) continue
        layerOf.set(t.to, Math.max(layerOf.get(t.to) ?? base, level + 1))
      }
    }
    base = bottom + 1
  }

  // 3. Group steps by layer and apply barycenter ordering to minimize edge crossings.
  const byLayer = new Map<number, string[]>()
  let maxLayer = 0
  for (const s of prog.steps) {
    const l = layerOf.get(s.name) ?? 0
    maxLayer = Math.max(maxLayer, l)
    if (!byLayer.has(l)) byLayer.set(l, [])
    byLayer.get(l)!.push(s.name)
  }

  const colOf = new Map<string, number>()
  for (let l = 0; l <= maxLayer; l++) {
    const names = byLayer.get(l) ?? []
    if (l > 0 && names.length > 1) {
      names.sort((a, b) => {
        const score = (name: string) => {
          const parents = (inbound.get(name) ?? []).filter(
            ({ t, index }) => !backEdgeIndices.has(index) && (layerOf.get(t.from) ?? -1) < l,
          )
          if (parents.length === 0) return stepOrder.get(name) ?? 0
          return (
            parents.reduce((sum, { t }) => sum + (colOf.get(t.from) ?? 0), 0) / parents.length
          )
        }
        return score(a) - score(b) || (stepOrder.get(a) ?? 0) - (stepOrder.get(b) ?? 0)
      })
    }
    names.forEach((name, idx) => colOf.set(name, idx))
  }

  // 4. Measure each step's footprint: step width + right-side action block width
  //    + longest outbound transition condition pill width so nothing collides.
  const stepWidth = new Map<string, number>()
  const actionExtent = new Map<string, number>()
  const condExtent = new Map<string, number>()
  for (const s of prog.steps) {
    stepWidth.set(s.name, measureStepWidth(s.name))
    const maxActW =
      s.actions.length > 0
        ? Math.max(...s.actions.map(measureActionWidth))
        : readOnly
          ? 0
          : 78
    actionExtent.set(s.name, maxActW > 0 ? ACTION_STEM_W + maxActW + (readOnly ? 0 : 32) : 0)

    const outs = outbound.get(s.name) ?? []
    const maxCondW =
      outs.length > 0
        ? Math.max(
            ...outs.map(({ t }) =>
              labelFor(t, outs.length > 1).width,
            ),
          )
        : 0
    condExtent.set(s.name, maxCondW)
  }

  // Reserve left margin for staggered return channels (back-edges + self-loops).
  const backEdges = prog.transitions
    .map((t, index) => ({ t, index }))
    .filter(
      ({ t, index }) =>
        stepMap.has(t.from) &&
        stepMap.has(t.to) &&
        (backEdgeIndices.has(index) ||
          t.from === t.to ||
          (layerOf.get(t.to) ?? 0) <= (layerOf.get(t.from) ?? 0)),
    )
  const returnMargin =
    backEdges.length > 0 ? backEdges.length * RETURN_LANE_PITCH + 28 : 0

  // Compute per-column footprint widths across layers, then center layers with
  // fewer nodes over their children / canvas spine.
  const maxCols = Math.max(1, ...Array.from(byLayer.values(), (arr) => arr.length))
  const colHalfLeft = new Array<number>(maxCols).fill(STEP_MIN_W / 2)
  const colRightExt = new Array<number>(maxCols).fill(STEP_MIN_W / 2 + 120)

  for (let l = 0; l <= maxLayer; l++) {
    const names = byLayer.get(l) ?? []
    names.forEach((name, col) => {
      const w = stepWidth.get(name)!
      const rightSide = Math.max(
        w / 2 + actionExtent.get(name)!,
        TRANS_BAR_W / 2 + 12 + condExtent.get(name)!,
      )
      colHalfLeft[col] = Math.max(colHalfLeft[col], w / 2)
      colRightExt[col] = Math.max(colRightExt[col], rightSide)
    })
  }

  // Column spine X positions.
  const colCx = new Array<number>(maxCols).fill(0)
  let xCursor = CANVAS_PAD_X + returnMargin
  for (let c = 0; c < maxCols; c++) {
    colCx[c] = xCursor + colHalfLeft[c]
    xCursor = colCx[c] + colRightExt[c] + COL_GAP
  }
  const graphCenterX =
    maxCols === 1 ? colCx[0] : (colCx[0] + colCx[maxCols - 1]) / 2

  // Compute each step's exact (cx, x, w) — single-column layers align on the
  // average of their children (or graphCenterX) for a crisp symmetric tree!
  const stepCx = new Map<string, number>()
  for (let l = maxLayer; l >= 0; l--) {
    const names = byLayer.get(l) ?? []
    if (names.length === 1) {
      const name = names[0]
      const fwdChildren = (outbound.get(name) ?? [])
        .filter(({ t, index }) => !backEdgeIndices.has(index) && (layerOf.get(t.to) ?? -1) > l)
        .map(({ t }) => stepCx.get(t.to))
        .filter((v): v is number => v !== undefined)
      if (fwdChildren.length > 0) {
        const avg = fwdChildren.reduce((a, b) => a + b, 0) / fwdChildren.length
        stepCx.set(name, Math.max(colCx[0], Math.round(avg)))
      } else {
        stepCx.set(name, Math.round(graphCenterX))
      }
    } else {
      names.forEach((name, col) => stepCx.set(name, Math.round(colCx[col])))
    }
  }

  // Forward pass: if a single-child layer sits directly below a single parent,
  // lock them onto the exact same X spine.
  for (let l = 1; l <= maxLayer; l++) {
    const names = byLayer.get(l) ?? []
    if (names.length === 1) {
      const name = names[0]
      const fwdParents = (inbound.get(name) ?? [])
        .filter(({ t, index }) => !backEdgeIndices.has(index) && (layerOf.get(t.from) ?? 999) < l)
        .map(({ t }) => stepCx.get(t.from))
        .filter((v): v is number => v !== undefined)
      if (fwdParents.length > 0) {
        const avg = fwdParents.reduce((a, b) => a + b, 0) / fwdParents.length
        stepCx.set(name, Math.max(colCx[0], Math.round(avg)))
      }
    }
  }

  // 5. Assign Y coordinates per layer, factoring in action stack height + whether
  //    this layer has divergence/convergence rails below it.
  const layerY = new Map<number, number>()
  const layerBottom = new Map<number, number>()
  let yCursor = CANVAS_PAD_Y

  for (let l = 0; l <= maxLayer; l++) {
    const names = byLayer.get(l) ?? []
    layerY.set(l, yCursor)
    let maxBlockH = STEP_H
    let hasMultiOut = false
    let returns = 0
    for (const name of names) {
      const s = stepMap.get(name)!
      const actH = s.actions.length * (ACTION_ROW_H + ACTION_ROW_GAP) - ACTION_ROW_GAP
      maxBlockH = Math.max(maxBlockH, STEP_H, actH)
      const outs = outbound.get(name) ?? []
      if (outs.length > 1) hasMultiOut = true
      returns += outs.filter(({ t, index }) => backEdgeIndices.has(index) || t.to === name ||
        (layerOf.get(t.to) ?? l + 1) <= l).length
    }
    const bottom = yCursor + maxBlockH
    layerBottom.set(l, bottom)
    const gap = LAYER_GAP_BASE + (hasMultiOut ? 15 : 0) + returns * 10
    yCursor = bottom + gap
  }

  // 6. Build StepNodeLayout records.
  const steps: StepNodeLayout[] = []
  const stepByName = new Map<string, StepNodeLayout>()

  for (const s of prog.steps) {
    const l = layerOf.get(s.name) ?? 0
    const col = colOf.get(s.name) ?? 0
    const cx = stepCx.get(s.name) ?? colCx[0]
    const w = stepWidth.get(s.name)!
    const x = Math.round(cx - w / 2)
    const y = layerY.get(l) ?? CANVAS_PAD_Y

    const actions: ActionBoxLayout[] = []
    let ay = y + Math.max(0, Math.round((STEP_H - ACTION_ROW_H) / 2))
    if (s.actions.length > 1) {
      ay = y
    }
    s.actions.forEach((action, index) => {
      const aw = measureActionWidth(action)
      actions.push({
        index,
        action,
        x: x + w + ACTION_STEM_W,
        y: ay,
        w: aw,
        h: ACTION_ROW_H,
      })
      ay += ACTION_ROW_H + ACTION_ROW_GAP
    })

    const addActionPos = {
      x: x + w + ACTION_STEM_W + (actions.length ? Math.max(...actions.map(a => a.w)) + 6 : 0),
      y: y + Math.round((STEP_H - 22) / 2),
    }
    const blockBottom = Math.max(y + STEP_H, ay - ACTION_ROW_GAP)

    const node: StepNodeLayout = {
      name: s.name,
      isInitial: s.name === initialName,
      reachable: reachable.has(s.name),
      layer: l,
      col,
      x,
      y,
      w,
      h: STEP_H,
      cx,
      blockBottom,
      actions,
      addActionPos,
    }
    steps.push(node)
    stepByName.set(s.name, node)
  }

  // 7. Route transitions (forward, selection divergence/convergence, skip-layer, back-edges).
  const edges: TransitionEdgeLayout[] = []
  const divergenceRails: DivergenceRail[] = []
  const convergenceRails: ConvergenceRail[] = []

  // Pre-compute incoming convergence rails for steps with >1 incoming forward edges.
  const incomingFwdByTarget = new Map<string, Array<{ t: SfcTransition; index: number }>>()
  prog.transitions.forEach((t, index) => {
    const src = stepByName.get(t.from)
    const dst = stepByName.get(t.to)
    if (!src || !dst) return
    const isBack = backEdgeIndices.has(index) || t.from === t.to || dst.layer <= src.layer
    if (!isBack) {
      if (!incomingFwdByTarget.has(t.to)) incomingFwdByTarget.set(t.to, [])
      incomingFwdByTarget.get(t.to)!.push({ t, index })
    }
  })

  // Track back-edge lane allocation (innermost lane for shortest loop, outermost for longest).
  const backSorted = [...backEdges].sort((a, b) => {
    const spanA = Math.abs((stepByName.get(a.t.from)?.y ?? 0) - (stepByName.get(a.t.to)?.y ?? 0))
    const spanB = Math.abs((stepByName.get(b.t.from)?.y ?? 0) - (stepByName.get(b.t.to)?.y ?? 0))
    return spanA - spanB || a.index - b.index
  })
  const backLaneByIndex = new Map<number, number>()
  backSorted.forEach((b, idx) => backLaneByIndex.set(b.index, idx))

  const minStepX = Math.min(...steps.map((s) => s.x))
  let maxRight = Math.max(
    ...steps.map((s) => {
      const actRight =
        s.actions.length > 0
          ? Math.max(...s.actions.map((a) => a.x + a.w)) + (readOnly ? 0 : 32)
          : !readOnly
            ? s.addActionPos.x + 24
            : s.x + s.w
      return Math.max(s.x + s.w, actRight)
    }),
  )
  let maxBottom = Math.max(...steps.map((s) => s.blockBottom))

  // Pack the actual label widths on each rail in spatial order. Transition
  // priority stays in declaration order, even if a return is on the left.
  const branch = new Map<number, number>()
  const firstBar = CANVAS_PAD_X + returnMargin + TRANS_BAR_W / 2 + 6
  const labelOffset = TRANS_BAR_W / 2 + 10
  const separation = labelOffset + TRANS_BAR_W / 2 + 20
  for (const names of byLayer.values()) {
    let cursor = firstBar
    for (const name of names) {
      const src = stepByName.get(name)!
      const outs = (outbound.get(name) ?? []).filter(({ t }) => stepByName.has(t.to))
      const bars = outs.map(({ t, index }) => {
        const dst = stepByName.get(t.to)!
        const back = backLaneByIndex.has(index)
        const desired = outs.length === 1 ? src.cx : back ? -1 : dst.cx
        return { index, desired, width: labelFor(t, outs.length > 1).width }
      }).sort((a, b) => a.desired - b.desired || a.index - b.index)
      // Work back from the rightmost forward branch to fit return labels
      // before it. Clamp the group together against the left margin.
      let limit = Infinity
      for (let i = bars.length - 1; i >= 0; i--) {
        const bar = bars[i]
        const desired = bar.desired < 0 ? src.cx : bar.desired
        bar.desired = Math.min(desired, limit - bar.width - separation)
        limit = bar.desired
      }
      for (const bar of bars) {
        const x = Math.max(cursor, bar.desired)
        branch.set(bar.index, x)
        cursor = x + bar.width + separation
        maxRight = Math.max(maxRight, x + labelOffset + bar.width)
      }
    }
  }
  const bypassStart = maxRight + 32
  let bypassLane = 0
  const returnCount = new Map<number, number>()
  const convXsByTarget = new Map<string, number[]>()

  for (const src of steps) {
    const outs = (outbound.get(src.name) ?? []).filter(({ t }) => stepByName.has(t.to))
    if (outs.length === 0) continue
    const srcBottomY = src.y + src.h
    const divRailY = layerBottom.get(src.layer)! + 14
    const multi = outs.length > 1
    const branchXs = outs.map(({ index }) => branch.get(index)!)
    if (multi) {
      const x1 = Math.min(src.cx, ...branchXs)
      const x2 = Math.max(src.cx, ...branchXs)
      divergenceRails.push({
        stepName: src.name,
        y: divRailY,
        x1,
        x2,
        stemX: src.cx,
        stemY1: srcBottomY,
      })
    }

    outs.forEach(({ t, index }, localIdx) => {
      const dst = stepByName.get(t.to)!
      const isSelf = t.from === t.to
      const isBack = backEdgeIndices.has(index) || isSelf || dst.layer <= src.layer
      const barX = branchXs[localIdx]
      const barY = divRailY + (multi ? 24 : 14)

      const prePts = multi
        ? [
            { x: barX, y: divRailY },
            { x: barX, y: barY },
          ]
        : [
            { x: src.cx, y: srcBottomY },
            { x: src.cx, y: divRailY - 3 },
            { x: barX, y: divRailY - 3 },
            { x: barX, y: barY },
          ]

      let postPts: Array<{ x: number; y: number }>
      let arrowTip = { x: dst.cx, y: dst.y }

      if (isBack) {
        const laneIdx = backLaneByIndex.get(index) ?? 0
        const laneX = Math.max(20, minStepX - 32 - laneIdx * RETURN_LANE_PITCH)
        const exits = returnCount.get(src.layer) ?? 0
        returnCount.set(src.layer, exits + 1)
        const dropY = barY + 22 + exits * 10
        const entryY = Math.max(12, dst.y - 20 - Math.min(laneIdx, 2) * 6)
        // If multiple back-edges return to the same target (e.g. IDLE), stagger
        // their entry X slightly around dst.cx so arrowheads stay crisp.
        const entryOffset = (laneIdx % 3 === 0 ? 0 : laneIdx % 2 === 1 ? -14 : 14)
        const entryX = dst.cx + entryOffset
        arrowTip = { x: entryX, y: dst.y }
        postPts = [
          { x: barX, y: barY },
          { x: barX, y: dropY },
          { x: laneX, y: dropY },
          { x: laneX, y: entryY },
          { x: entryX, y: entryY },
          { x: entryX, y: dst.y },
        ]
        maxBottom = Math.max(maxBottom, dropY + 18)
      } else {
        const dstInCount = incomingFwdByTarget.get(dst.name)?.length ?? 1
        const convY = dst.y - 22
        const skipsLayers = dst.layer > src.layer + 1

        const bypassX = skipsLayers ? bypassStart + bypassLane++ * 20 : barX
        if (dstInCount > 1) {
          if (!convXsByTarget.has(dst.name)) convXsByTarget.set(dst.name, [])
          convXsByTarget.get(dst.name)!.push(bypassX)
        }
        if (skipsLayers) {
          postPts = [
            { x: barX, y: barY },
            { x: barX, y: barY + 20 },
            { x: bypassX, y: barY + 20 },
            { x: bypassX, y: convY },
            ...(dstInCount > 1 ? [] : [{ x: dst.cx, y: convY }, { x: dst.cx, y: dst.y }]),
          ]
          maxRight = Math.max(maxRight, bypassX + 24)
        } else if (dstInCount > 1) {
          postPts = [
            { x: barX, y: barY },
            { x: barX, y: convY },
          ]
        } else if (Math.abs(barX - dst.cx) < 1) {
          postPts = [
            { x: barX, y: barY },
            { x: dst.cx, y: dst.y },
          ]
        } else {
          postPts = [
            { x: barX, y: barY },
            { x: barX, y: convY },
            { x: dst.cx, y: convY },
            { x: dst.cx, y: dst.y },
          ]
        }
      }

      const labelX = barX + TRANS_BAR_W / 2 + 10
      const { width: labelW, text: label } = labelFor(t, multi)
      maxRight = Math.max(maxRight, labelX + labelW)
      maxBottom = Math.max(maxBottom, barY + 34)

      edges.push({
        index,
        priority: localIdx + 1,
        siblingCount: outs.length,
        transition: t,
        kind: isSelf ? "self" : isBack ? "back" : "forward",
        barX,
        barY,
        labelX,
        labelY: barY,
        labelW,
        label,
        prePath: roundedOrthoPath(prePts, 8),
        postPath: roundedOrthoPath(postPts, 8),
        arrowTip,
      })
    })
  }

  // Emit convergence rails for targets with >1 incoming forward edges.
  for (const [targetName, xs] of convXsByTarget.entries()) {
    const dst = stepByName.get(targetName)
    if (!dst || xs.length < 2) continue
    convergenceRails.push({
      stepName: targetName,
      y: dst.y - 22,
      x1: Math.min(dst.cx, ...xs),
      x2: Math.max(dst.cx, ...xs),
      stemX: dst.cx,
      stemY2: dst.y,
    })
  }

  return {
    width: Math.max(520, Math.ceil(maxRight + CANVAS_PAD_X)),
    height: Math.max(260, Math.ceil(maxBottom + CANVAS_PAD_Y)),
    steps,
    stepByName,
    edges,
    divergenceRails,
    convergenceRails,
  }
}
