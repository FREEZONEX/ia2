import { blockOutputs } from "@/lib/fbd-edit"
import type { FbdBlock } from "@/types/generated/FbdBlock"
import type { FbdProgram } from "@/types/generated/FbdProgram"

export const BLOCK_W = 160
export const PIN_ROW_H = 18
export const HEADER_H = 26
const LAYER_GAP = 140
const ROW_GAP = 36
const CANVAS_PAD = 32
const CANVAS_PAD_LEFT = 76

/** Length of the connector stub that pokes out from the block edge,
 *  in SVG units. Wires terminate at the outer end of the stub (the
 *  dot), not at the block edge — same as Codesys / TIA. */
export const STUB_LEN = 8

export interface BlockLayout {
  x: number
  y: number
  w: number
  h: number
}

export interface FbdLayout {
  blockById: Map<string, BlockLayout>
  minX: number
  width: number
  height: number
}

/** Dynamic width: preserves `BLOCK_W` (160) for standard blocks like TON/CTU,
 *  and gently widens only when long pin/variable labels or FB names would
 *  otherwise overlap output pin names inside the box. */
function measureBlockWidth(block: FbdBlock): number {
  const outputs = blockOutputs(block)
  const maxOutChars = Math.max(1, ...outputs.map((p) => p.length))
  const rightColW = 12 + maxOutChars * 6.5
  let maxLeftW = 0
  for (const inp of block.inputs) {
    let operandLen = 0
    if (inp.value.kind === "var") operandLen = inp.value.name.length
    else if (inp.value.kind === "literal") operandLen = inp.value.value.length
    const leftW = 8 + inp.pin.length * 6.5 + (operandLen > 0 ? 8 + operandLen * 5.8 : 0)
    maxLeftW = Math.max(maxLeftW, leftW)
  }
  const titleW = block.fb_type.length * 8.4 + 28
  const needed = Math.ceil(Math.max(titleW, maxLeftW + rightColW + 14))
  // Standard blocks (e.g. TON with IN: start, PT: T#1s, Q/ET) need ~105px -> stay at 160.
  return Math.max(BLOCK_W, Math.min(260, needed))
}

export function layoutBlocks(prog: FbdProgram): FbdLayout {
  // A manual drag of an already positioned program needs no layering.
  const fallback = prog.blocks.some((b) => !b.position) ? layeredDefaults(prog) : null
  const blockById = new Map<string, BlockLayout>()
  // Reserve live input space independently of the leftmost block. A moving
  // origin would cancel its drag and slide every other block instead.
  const minX = -68
  let maxX = 0
  let maxY = 0
  for (const block of prog.blocks) {
    const layout = block.position
      ? { ...block.position, w: measureBlockWidth(block), h: blockHeight(block) }
      : fallback!.get(block.id)!
    blockById.set(block.id, layout)
    maxX = Math.max(maxX, layout.x + layout.w)
    maxY = Math.max(maxY, layout.y + layout.h)
  }

  // Leave generous margin for output-binding badges on the right and tapped
  // intermediate output badges below blocks.
  const width = Math.max(maxX + CANVAS_PAD + 190, 620)
  const height = Math.max(maxY + CANVAS_PAD + 56, 260)

  return { blockById, minX, width: width - minX, height }
}

/** Recompute fresh Sugiyama-layered positions for all blocks and persist them
 *  back into the program (used by the toolbar "Auto-layout" button). */
export function autoLayoutProgram(prog: FbdProgram): FbdProgram {
  const fresh = layeredDefaults(prog)
  return {
    ...prog,
    blocks: prog.blocks.map((b) => {
      const l = fresh.get(b.id)
      return l ? { ...b, position: { x: Math.round(l.x), y: Math.round(l.y) } } : b
    }),
  }
}

/** Pick an unoccupied canvas coordinate for a newly inserted block instead of
 *  piling new blocks directly on top of existing ones. */
export function suggestNewBlockPosition(
  prog: FbdProgram,
  layout: FbdLayout,
): { x: number; y: number } {
  if (prog.blocks.length === 0) {
    return { x: CANVAS_PAD_LEFT, y: CANVAS_PAD + 16 }
  }
  const boxes = Array.from(layout.blockById.values())
  const overlaps = (x: number, y: number) =>
    boxes.some(
      (b) =>
        x < b.x + b.w + 24 &&
        x + BLOCK_W + 24 > b.x &&
        y < b.y + b.h + 24 &&
        y + 84 > b.y,
    )
  // Try placing cleanly to the right of the rightmost column or below the first column.
  let maxY = CANVAS_PAD
  for (const b of boxes) maxY = Math.max(maxY, b.y + b.h)
  const candidates = [
    { x: CANVAS_PAD_LEFT, y: maxY + ROW_GAP },
    { x: CANVAS_PAD_LEFT + BLOCK_W + LAYER_GAP, y: CANVAS_PAD + 16 },
  ]
  for (const c of candidates) {
    if (!overlaps(c.x, c.y)) return { x: Math.round(c.x), y: Math.round(c.y) }
  }
  return { x: CANVAS_PAD_LEFT, y: Math.round(maxY + ROW_GAP) }
}

function blockHeight(block: FbdBlock): number {
  return HEADER_H + Math.max(block.inputs.length, 1) * PIN_ROW_H + 8
}

function layeredDefaults(prog: FbdProgram): Map<string, BlockLayout> {
  const n = prog.blocks.length
  const layer = new Array<number>(n).fill(0)
  const idToIdx = new Map<string, number>()
  prog.blocks.forEach((b, i) => idToIdx.set(b.id, i))

  // Build adjacency lists for crossing minimization.
  const parents: number[][] = Array.from({ length: n }, () => [])
  const children: number[][] = Array.from({ length: n }, () => [])
  for (let i = 0; i < n; i++) {
    for (const input of prog.blocks[i].inputs) {
      if (input.value.kind === "block") {
        const src = idToIdx.get(input.value.block_id)
        if (src !== undefined && src !== i) {
          parents[i].push(src)
          children[src].push(i)
        }
      }
    }
  }

  // Longest path in topological order. A cyclic program is invalid but
  // still editable. Keep unresolved blocks together after the acyclic ones.
  const remaining = parents.map((ps) => ps.length)
  const ready: number[] = []
  remaining.forEach((count, i) => { if (!count) ready.push(i) })
  let last = -1
  for (let i = 0; i < ready.length; i++) {
    const src = ready[i]
    last = Math.max(last, layer[src])
    for (const child of children[src]) {
      layer[child] = Math.max(layer[child], layer[src] + 1)
      if (--remaining[child] === 0) ready.push(child)
    }
  }
  remaining.forEach((count, i) => { if (count) layer[i] = last + 1 })

  // Group by layer.
  const byLayer = new Map<number, number[]>()
  let maxLayer = 0
  for (let i = 0; i < n; i++) {
    const l = layer[i]
    maxLayer = Math.max(maxLayer, l)
    if (!byLayer.has(l)) byLayer.set(l, [])
    byLayer.get(l)!.push(i)
  }

  // 2-pass barycenter sweep (forward then backward) to untangle wire crossings.
  const rowPos = new Array<number>(n).fill(0)
  const syncRowPos = (members: number[]) => {
    members.forEach((idx, pos) => { rowPos[idx] = pos })
  }
  for (const members of byLayer.values()) syncRowPos(members)
  const scores = new Array<number>(n)
  const sweep = (l: number, neighbors: number[][]) => {
    const members = byLayer.get(l)
    if (!members || members.length <= 1) return
    for (const idx of members) {
      const ns = neighbors[idx].filter((i) => layer[i] !== l)
      scores[idx] = ns.length ? ns.reduce((s, i) => s + rowPos[i], 0) / ns.length : rowPos[idx]
    }
    members.sort((a, b) => scores[a] - scores[b] || a - b)
    syncRowPos(members)
  }
  for (let l = 1; l <= maxLayer; l++) sweep(l, parents)
  for (let l = maxLayer - 1; l >= 0; l--) sweep(l, children)

  const widths = prog.blocks.map(measureBlockWidth)
  const heights = prog.blocks.map(blockHeight)

  // Compute cumulative X per layer using actual max block width in each column.
  const layerX = new Map<number, number>()
  let xCursor = CANVAS_PAD_LEFT
  for (let l = 0; l <= maxLayer; l++) {
    const members = byLayer.get(l)
    if (!members || members.length === 0) continue
    layerX.set(l, xCursor)
    const maxW = Math.max(...members.map((i) => widths[i]))
    xCursor += maxW + LAYER_GAP
  }

  // Place each layer vertically; align downstream blocks gently toward the
  // vertical midpoint of their parents so single-chain pipelines stay flat!
  const result = new Map<string, BlockLayout>()
  for (let l = 0; l <= maxLayer; l++) {
    const members = byLayer.get(l)
    if (!members || members.length === 0) continue
    let cursorY = CANVAS_PAD
    const x = layerX.get(l) ?? CANVAS_PAD
    members.forEach((i) => {
      const h = heights[i]
      let desiredY = cursorY
      const placedParents = parents[i]
        .filter((p) => layer[p] < l)
        .map((p) => result.get(prog.blocks[p].id))
        .filter((v): v is BlockLayout => Boolean(v))
      if (placedParents.length > 0) {
        const avgMid =
          placedParents.reduce((s, p) => s + p.y + p.h / 2, 0) / placedParents.length
        const aligned = Math.round(avgMid - h / 2)
        if (aligned > cursorY) desiredY = aligned
      }
      result.set(prog.blocks[i].id, {
        x,
        y: desiredY,
        w: widths[i],
        h,
      })
      cursorY = desiredY + h + ROW_GAP
    })
  }
  return result
}

/** Vertical centre of a block's output dot, matching EXACTLY how
 *  BlockGlyph lays the dots out. */
export function outputPinCy(
  b: FbdBlock | undefined,
  layout: BlockLayout,
  pin: string,
): number {
  const outs = b ? blockOutputs(b) : []
  const arr = outs.length > 0 ? outs : ["Q"]
  const idx = Math.max(0, arr.indexOf(pin))
  return layout.y + HEADER_H + ((idx + 0.5) * (layout.h - HEADER_H)) / arr.length
}
