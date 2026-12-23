import type { HmiNode } from "@/types/generated/HmiNode"

export type OperatorView = "overview" | "controls" | "fit"
export type OperatorSection = {
  kind: "panel" | "rows" | "heading" | "wide" | "diagram"
  nodes: HmiNode[]
}

// This is the existing Controls filter. A symbol with a tap action must
// always remain reachable, even when its passive counterpart is diagram-only.
export function diagramOnly(node: HmiNode): boolean {
  switch (node.type) {
    case "shape": return true
    case "text": return node.props.geometry === true
    case "symbol": return !node.action.tap &&
      (node.props.geometry === true || (node.symbol !== "indicator" && node.symbol !== "switch"))
    default: return false
  }
}

export function hasControls(nodes: HmiNode[]): boolean {
  return nodes.some(n => n.type === "group" ? hasControls(n.children) : !diagramOnly(n))
}

function needsCoordinates(node: HmiNode): boolean {
  if (node.type === "group") return node.children.some(needsCoordinates)
  return diagramOnly(node) || (node.type === "symbol" && node.symbol !== "indicator" && node.symbol !== "switch")
}

// Groups do not clip their children. Paths can also extend past their own
// nominal dimensions. Check both before moving them into a clipped viewport.
function inside(frame: HmiNode, n: HmiNode, parentX = 0, parentY = 0): boolean {
  const x = parentX + n.x
  const y = parentY + n.y
  const contains = (dx: number, dy: number) => x + dx >= frame.x && y + dy >= frame.y &&
    x + dx <= frame.x + frame.w && y + dy <= frame.y + frame.h
  if (n.w <= 0 || n.h <= 0 || !contains(0, 0) || !contains(n.w, n.h)) return false
  if (n.type === "group") return n.children.every(c => inside(frame, c, x, y))
  return n.type !== "shape" || n.points.every(([dx, dy]) => contains(dx, dy))
}

export function panelDecoration(n: HmiNode) {
  return n.type === "shape" && n.shape === "line" && !Object.keys(n.bind).length &&
    n.props.stroke === "var(--hmi-faint)" && n.props.stroke_width === 1 &&
    !n.props.arrow && !n.props.casing && n.points.length === 2 &&
    n.points[0][0] === 0 && n.points[0][1] === 0 &&
    ((n.h === 1 && n.points[1][0] === n.w && n.points[1][1] === 0) ||
      (n.w === 1 && n.points[1][0] === 0 && n.points[1][1] === n.h))
}

function standalone(n: HmiNode) {
  return n.type === "operation" || n.type === "alarmbar" || n.type === "alarmlist" || n.type === "trend"
}

// Project a v1 document into sections without sorting, rewriting or cloning
// its widgets. Generated cards are a static rectangle followed by their
// contents in paint order. Keep process geometry together at authored size.
// With no reliable boundary, open the original drawing instead of guessing.
export function operatorLayout(children: HmiNode[]): { blocks: OperatorSection[]; initial: OperatorView; framedOnly: boolean } {
  const blocks: OperatorSection[] = []
  let spatial = false
  let rows: OperatorSection | undefined
  for (let i = 0; i < children.length; i++) {
    const n = children[i]
    if (n.type === "shape" && n.shape === "rect" && n.w > 0 && n.h > 0 && !Object.keys(n.bind).length) {
      const nodes: HmiNode[] = [n]
      while (i + 1 < children.length) {
        const next = children[i + 1]
        if (!inside(n, next)) {
          // An overlapping sibling with unknown or out-of-bounds content
          // cannot safely be treated as the start of an unrelated section.
          if (next.x < n.x + n.w && next.y < n.y + n.h &&
              next.x + next.w > n.x && next.y + next.h > n.y) spatial = true
          break
        }
        nodes.push(next)
        i++
      }
      // Static divider lines are replaced with CSS separators. Never discard
      // a bound line, pipe or shape whose state may carry information.
      if (nodes.length === 1) spatial = true
      const diagram = nodes.slice(1).some(child => needsCoordinates(child) && !panelDecoration(child))
      blocks.push({ kind: diagram ? "diagram" : "panel", nodes })
      rows = undefined
      continue
    }
    if (needsCoordinates(n)) spatial = true
    if (standalone(n) || n.type === "group") {
      blocks.push({ kind: n.type === "group" ? "panel" : "wide", nodes: [n] })
      rows = undefined
      continue
    }
    const heading = n.type === "text" && (n.style === "section" || n.style === "title")
    if (!rows || (heading && rows.kind !== "heading")) {
      rows = { kind: heading ? "heading" : "rows", nodes: [] }
      blocks.push(rows)
    }
    rows.nodes.push(n)
    if (rows.kind === "heading" && n.type !== "text") rows.kind = "panel"
  }
  const diagram = blocks.some(block => block.kind === "diagram")
  const onlyDrawing = blocks.every(block => block.kind === "diagram")
  return { blocks, framedOnly: !spatial && diagram && onlyDrawing, initial: spatial || onlyDrawing ? "fit" : diagram ? "overview" : "controls" }
}
