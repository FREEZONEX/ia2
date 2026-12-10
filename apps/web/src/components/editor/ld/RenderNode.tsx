import { powerClass } from "@/components/editor/shared/power"
import {
  comparatorSymbol,
  evaluateNode,
  operandText,
  type LiveReadings,
  type NodePath,
} from "@/lib/ld-edit"
import type { LdNode } from "@/types/generated/LdNode"
import type { LdOperand } from "@/types/generated/LdOperand"
import type { LdProgram } from "@/types/generated/LdProgram"
import type { Selection } from "./selection"
import { CELL_W, CELL_H, measure } from "./layout"
import { ContactGlyph, ConstGlyph, CompareGlyph, FbCallGlyph } from "./Glyphs"

interface NodeRenderProps {
  node: LdNode
  path: NodePath
  x: number
  y: number
  cols: number
  rows: number
  rungIdx: number
  selection: Selection
  readOnly: boolean
  liveValues: LiveReadings | null
  /** Upstream rail power entering this subtree from the left.
   *  Defaults to `liveValues ? true : null` at the left power bus. */
  powerIn?: boolean | null
  onSelect: (s: Selection) => void
  onCommit: (transform: (prog: LdProgram) => LdProgram) => void
}

/** Combine incoming rail power with a local node's conduction state:
 *   - If upstream is dead (`false`), downstream power is always `false`.
 *   - If local is dead (`false`), output is `false`.
 *   - Only `true && true` energizes downstream (`true`).
 *   - Otherwise `null` (unknown, e.g. unpublished timer pin — never falsely dead). */
function combinePower(
  incoming: boolean | null,
  local: boolean | null,
): boolean | null {
  if (incoming === false || local === false) return false
  if (incoming === true && local === true) return true
  return null
}

function liveOperandBadge(
  op: LdOperand,
  liveValues: LiveReadings | null,
): string | null {
  if (!liveValues || op.kind !== "var") return null
  const num = liveValues.number(op.name)
  if (num === null) return null
  return Number.isInteger(num) ? String(num) : num.toFixed(1)
}

export function RenderNode(props: NodeRenderProps) {
  const { node, path, x, y, cols, rows, rungIdx, selection, liveValues, onSelect } = props
  const powerIn = props.powerIn !== undefined ? props.powerIn : liveValues ? true : null
  const midY = y + ((rows - 1) * CELL_H) / 2 + CELL_H / 2
  const selected =
    selection?.kind === "node" &&
    selection.rungIdx === rungIdx &&
    pathsEqual(selection.path, path)
  const localPowered = liveValues ? evaluateNode(node, liveValues) : null
  const powered = combinePower(powerIn, localPowered)

  const click = () => onSelect(selected ? null : { kind: "node", rungIdx, path })

  switch (node.op) {
    case "contact":
      return (
        <ContactGlyph
          x={x}
          y={midY}
          width={CELL_W}
          name={node.var}
          negated={node.negated}
          selected={selected}
          powered={powered}
          closedOnly={localPowered === true && powerIn === false}
          onClick={click}
        />
      )
    case "const":
      return (
        <ConstGlyph
          x={x}
          y={midY}
          width={CELL_W}
          value={node.value}
          selected={selected}
          powered={powered}
          onClick={click}
        />
      )
    case "compare": {
      const leftLive = liveOperandBadge(node.left, liveValues)
      const rightLive = liveOperandBadge(node.right, liveValues)
      const liveHint =
        leftLive && rightLive
          ? `${leftLive} ${comparatorSymbol(node.cmp)} ${rightLive}`
          : leftLive ?? rightLive
      return (
        <CompareGlyph
          x={x}
          y={midY}
          width={cols * CELL_W}
          left={operandText(node.left)}
          cmp={comparatorSymbol(node.cmp)}
          right={operandText(node.right)}
          liveHint={liveHint}
          selected={selected}
          powered={powered}
          onClick={click}
        />
      )
    }
    case "fb_call":
      return (
        <FbCallGlyph
          x={x}
          y={midY}
          width={cols * CELL_W}
          instance={node.instance}
          fbType={node.fb_type}
          outputPin={node.output_pin}
          selected={selected}
          powered={powered}
          onClick={click}
        />
      )
    case "not": {
      if (node.arg.op === "contact") {
        return (
          <ContactGlyph
            x={x}
            y={midY}
            width={CELL_W}
            name={node.arg.var}
            negated={!node.arg.negated}
            selected={selected}
            powered={powered}
            closedOnly={localPowered === true && powerIn === false}
            onClick={click}
          />
        )
      }
      const m = measure(node.arg)
      return (
        <g>
          <RenderNode
            {...props}
            node={node.arg}
            path={[...path, 0]}
            cols={m.cols}
            rows={m.rows}
            powerIn={powerIn}
          />
          <rect
            x={x + 2}
            y={y + 2}
            width={m.cols * CELL_W - 4}
            height={m.rows * CELL_H - 4}
            rx={3}
            fill="none"
            className="stroke-muted-foreground"
            strokeWidth={1}
            strokeDasharray="3 3"
            vectorEffect="non-scaling-stroke"
          />
          <text
            x={x + 5}
            y={y + 12}
            className="fill-muted-foreground"
            fontSize="9"
            fontFamily='"IBM Plex Mono", ui-monospace, monospace'
          >
            NOT
          </text>
        </g>
      )
    }
    case "and": {
      if (node.args.length === 0) {
        return (
          <ConstGlyph
            x={x}
            y={midY}
            width={CELL_W}
            value={true}
            selected={selected}
            powered={powered}
            onClick={click}
          />
        )
      }
      let cursor = x
      let curPower: boolean | null = powerIn
      const elems: React.ReactNode[] = []
      // True left-to-right power-flow propagation: once an upstream contact
      // breaks the circuit (`curPower === false`), downstream contacts cannot
      // falsely light up green.
      node.args.forEach((child, i) => {
        const m = measure(child)
        elems.push(
          <RenderNode
            key={i}
            {...props}
            node={child}
            path={[...path, i]}
            x={cursor}
            cols={m.cols}
            rows={rows}
            powerIn={curPower}
          />,
        )
        const childLocal = liveValues ? evaluateNode(child, liveValues) : null
        curPower = combinePower(curPower, childLocal)
        cursor += m.cols * CELL_W
      })
      return <g>{elems}</g>
    }
    case "or": {
      if (node.args.length === 0) {
        return (
          <ConstGlyph
            x={x}
            y={midY}
            width={CELL_W}
            value={false}
            selected={selected}
            powered={powered}
            onClick={click}
          />
        )
      }
      let rowCursor = 0
      const elems: React.ReactNode[] = []
      const inX = x
      const outX = x + cols * CELL_W
      node.args.forEach((child, i) => {
        const m = measure(child)
        const laneY = y + rowCursor * CELL_H
        const laneMidY = laneY + ((m.rows - 1) * CELL_H) / 2 + CELL_H / 2
        const branchLocal = liveValues ? evaluateNode(child, liveValues) : null
        const branchPowered = combinePower(powerIn, branchLocal)
        elems.push(
          <RenderNode
            key={i}
            {...props}
            node={child}
            path={[...path, i]}
            x={inX}
            y={laneY}
            cols={cols}
            rows={m.rows}
            powerIn={powerIn}
          />,
        )
        if (m.cols < cols) {
          elems.push(
            <g key={`pad-${i}`}>
              <line
                x1={inX + m.cols * CELL_W}
                y1={laneMidY}
                x2={outX}
                y2={laneMidY}
                className={powerClass(branchPowered)}
                strokeWidth={branchPowered === true ? 2 : 1.5}
                vectorEffect="non-scaling-stroke"
              />
              {branchPowered === true && (
                <line
                  x1={inX + m.cols * CELL_W}
                  y1={laneMidY}
                  x2={outX}
                  y2={laneMidY}
                  className="stroke-background/75 ia2-flow-dash pointer-events-none"
                  strokeWidth={1.5}
                />
              )}
            </g>,
          )
        }
        rowCursor += m.rows
      })
      const firstY = y + CELL_H / 2
      const lastChildRows = measure(node.args[node.args.length - 1]).rows
      const lastY =
        y + (rowCursor - lastChildRows) * CELL_H + lastChildRows * CELL_H - CELL_H / 2
      elems.push(
        <line
          key="merge-in"
          x1={inX}
          y1={firstY}
          x2={inX}
          y2={lastY}
          className={powerClass(powered)}
          strokeWidth={powered === true ? 2 : 1.5}
          vectorEffect="non-scaling-stroke"
        />,
        <line
          key="merge-out"
          x1={outX}
          y1={firstY}
          x2={outX}
          y2={lastY}
          className={powerClass(powered)}
          strokeWidth={powered === true ? 2 : 1.5}
          vectorEffect="non-scaling-stroke"
        />,
      )
      return <g>{elems}</g>
    }
  }
}

function pathsEqual(a: NodePath, b: NodePath) {
  if (a.length !== b.length) return false
  for (let i = 0; i < a.length; i++) if (a[i] !== b[i]) return false
  return true
}
