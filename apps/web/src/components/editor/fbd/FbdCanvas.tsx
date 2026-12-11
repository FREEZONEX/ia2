import { useCallback, useEffect, useRef, useState } from "react"
import type { DiagnosticIndex } from "@/components/editor/shared/diagnostics"
import { powerClass } from "@/components/editor/shared/power"
import { roundedOrthoPath } from "@/components/editor/sfc/layout"
import { blockOutputs } from "@/lib/fbd-edit"
import { cn } from "@/lib/utils"
import type { FbdProgram } from "@/types/generated/FbdProgram"
import {
  type LivePins,
  type SelectedWire,
  type WireDrag,
  type WireDropTarget,
} from "./types"
import {
  PIN_ROW_H,
  HEADER_H,
  STUB_LEN,
  type BlockLayout,
  type FbdLayout,
  outputPinCy,
} from "./layout"
import { BlockGlyph } from "./BlockGlyph"

/** Route an orthogonal Manhattan polyline with crisp 6px rounded corners
 *  between an output stub `(x1, y1)` and an input stub `(x2, y2)`.
 *  - Forward edges spread parallel vertical segments across clean lane offsets.
 *  - Backward / feedback edges detour neatly around the involved block boxes. */
function buildOrthogonalWirePath(
  x1: number,
  y1: number,
  x2: number,
  y2: number,
  from: BlockLayout,
  to: BlockLayout,
  laneIndex: number,
): string {
  const MIN_CLEAR = 16
  if (x2 >= x1 + MIN_CLEAR * 2) {
    if (Math.abs(y1 - y2) < 1) {
      return `M ${x1} ${y1} L ${x2} ${y2}`
    }
    const baseMid = (x1 + x2) / 2
    const spread = ((laneIndex % 5) - 2) * 10
    const midX = Math.max(
      x1 + MIN_CLEAR,
      Math.min(x2 - MIN_CLEAR, Math.round(baseMid + spread)),
    )
    return roundedOrthoPath(
      [
        { x: x1, y: y1 },
        { x: midX, y: y1 },
        { x: midX, y: y2 },
        { x: x2, y: y2 },
      ],
      6,
    )
  }

  // Backward / tight-gap edge: step out right, route cleanly above or below
  // the higher/lower bounding box, then step into the target stub from left.
  const outX = x1 + 18 + (laneIndex % 3) * 8
  const inX = x2 - 18 - (laneIndex % 3) * 8
  const goBelow = y1 >= y2
  const detourY = goBelow
    ? Math.max(from.y + from.h, to.y + to.h) + 20 + (laneIndex % 4) * 12
    : Math.max(12, Math.min(from.y, to.y) - 22 - (laneIndex % 4) * 12)
  return roundedOrthoPath(
    [
      { x: x1, y: y1 },
      { x: outX, y: y1 },
      { x: outX, y: detourY },
      { x: inX, y: detourY },
      { x: inX, y: y2 },
      { x: x2, y: y2 },
    ],
    6,
  )
}

export function FbdCanvas({
  prog,
  layout,
  liveValues,
  diagIndex,
  selectedBlockId,
  selectedWire,
  readOnly,
  wireDrag,
  onSelectBlock,
  onSelectWire,
  onMoveBlock,
  onStartWireDrag,
  onUpdateWireDrag,
  onEndWireDrag,
}: {
  prog: FbdProgram
  layout: FbdLayout
  liveValues: LivePins | null
  diagIndex: DiagnosticIndex
  selectedBlockId: string | null
  selectedWire: SelectedWire | null
  readOnly: boolean
  wireDrag: WireDrag | null
  onSelectBlock: (id: string | null) => void
  onSelectWire: (wire: SelectedWire | null) => void
  onMoveBlock: (id: string, pos: { x: number; y: number }) => void
  onStartWireDrag: (drag: WireDrag) => void
  onUpdateWireDrag: (pos: { x: number; y: number }) => void
  onEndWireDrag: (target: WireDropTarget | null) => void
}) {
  const [hoveredWireKey, setHoveredWireKey] = useState<string | null>(null)
  const dragRef = useRef<{
    id: string
    origX: number
    origY: number
    startClientX: number
    startClientY: number
    scale: number
  } | null>(null)
  const svgRef = useRef<SVGSVGElement | null>(null)

  // Expand viewBox leftwards when a block sits near x=0 so left-side live
  // input value hints (`TRUE` / `FALSE` / numbers) never clip at x=0.
  let minX = 0
  if (liveValues) {
    for (const b of prog.blocks) {
      const lay = layout.blockById.get(b.id)
      if (!lay) continue
      if (b.inputs.some((inp) => inp.value.kind === "var")) {
        minX = Math.min(minX, Math.floor(lay.x - 68))
      }
    }
  }
  const viewWidth = layout.width - minX

  const clientToSvg = (clientX: number, clientY: number): { x: number; y: number } => {
    const svg = svgRef.current
    if (!svg) return { x: clientX, y: clientY }
    const rect = svg.getBoundingClientRect()
    if (rect.width <= 0 || rect.height <= 0) return { x: minX, y: 0 }
    const scaleX = viewWidth / rect.width
    const scaleY = layout.height / rect.height
    return {
      x: minX + (clientX - rect.left) * scaleX,
      y: (clientY - rect.top) * scaleY,
    }
  }

  const onCanvasPointerMove = (e: React.PointerEvent) => {
    const drag = dragRef.current
    if (drag) {
      const dx = (e.clientX - drag.startClientX) / drag.scale
      const dy = (e.clientY - drag.startClientY) / drag.scale
      let nx = Math.round(drag.origX + dx)
      let ny = Math.round(drag.origY + dy)
      // Opt-in Shift grid snap (10px); normal drags remain exact 1:1 SVG units.
      if (e.shiftKey) {
        nx = Math.round(nx / 10) * 10
        ny = Math.round(ny / 10) * 10
      }
      onMoveBlock(drag.id, { x: nx, y: ny })
      return
    }
    if (wireDrag) {
      const p = clientToSvg(e.clientX, e.clientY)
      onUpdateWireDrag(p)
    }
  }

  const findDropTarget = (svgX: number, svgY: number): WireDropTarget | null => {
    const HIT_RADIUS = 14
    for (const block of prog.blocks) {
      if (wireDrag && block.id === wireDrag.fromBlockId) continue
      const lay = layout.blockById.get(block.id)
      if (!lay) continue
      for (let i = 0; i < Math.max(block.inputs.length, 1); i++) {
        const input = block.inputs[i]
        if (!input) continue
        const x = lay.x - STUB_LEN
        const y = lay.y + HEADER_H + i * PIN_ROW_H + PIN_ROW_H / 2
        const d = Math.hypot(svgX - x, svgY - y)
        if (d <= HIT_RADIUS) {
          return { blockId: block.id, pin: input.pin }
        }
      }
    }
    return null
  }

  const onCanvasPointerUp = (e: React.PointerEvent) => {
    dragRef.current = null
    if (wireDrag) {
      const p = clientToSvg(e.clientX, e.clientY)
      const target = findDropTarget(p.x, p.y)
      onEndWireDrag(target)
    }
  }

  const wireDragRef = useRef(wireDrag)
  wireDragRef.current = wireDrag
  const onEndWireDragRef = useRef(onEndWireDrag)
  onEndWireDragRef.current = onEndWireDrag

  const endDrag = useCallback(() => {
    dragRef.current = null
    if (wireDragRef.current) onEndWireDragRef.current(null)
  }, [])

  useEffect(() => {
    window.addEventListener("blur", endDrag)
    return () => window.removeEventListener("blur", endDrag)
  }, [endDrag])

  // Track which `(block_id.pin)` pairs already drive a downstream inter-block
  // wire so bound output pills on intermediate pins tap cleanly below the
  // block instead of colliding horizontally with the next block.
  const pinsWithDownstreamWire = new Set<string>()
  for (const b of prog.blocks) {
    for (const inp of b.inputs) {
      if (inp.value.kind === "block") {
        pinsWithDownstreamWire.add(`${inp.value.block_id}.${inp.value.pin}`)
      }
    }
  }

  // Group output bindings by source block+pin so multi-bound pins fan out cleanly.
  const outCountBySourcePin = new Map<string, number>()

  let wireCounter = 0

  return (
    <svg
      ref={svgRef}
      viewBox={`${minX} 0 ${viewWidth} ${layout.height}`}
      width={viewWidth}
      height={layout.height}
      className="block max-w-full select-none"
      onPointerMove={onCanvasPointerMove}
      onPointerUp={onCanvasPointerUp}
      onPointerCancel={endDrag}
      onPointerLeave={endDrag}
      onMouseDown={(e) => {
        if (e.target === e.currentTarget) {
          onSelectBlock(null)
          onSelectWire(null)
        }
      }}
    >
      {/* Orthogonal inter-block wires (drawn before blocks so cards sit crisp on top). */}
      {prog.blocks.flatMap((b) =>
        b.inputs
          .filter((inp) => inp.value.kind === "block")
          .map((inp) => {
            const src = inp.value
            if (src.kind !== "block") return null
            const from = layout.blockById.get(src.block_id)
            const to = layout.blockById.get(b.id)
            if (!from || !to) return null
            const targetPinIdx = b.inputs.findIndex((x) => x.pin === inp.pin)
            const x1 = from.x + from.w + STUB_LEN
            const y1 = outputPinCy(prog.blocks, from, src.block_id, src.pin)
            const x2 = to.x - STUB_LEN
            const y2 = to.y + HEADER_H + targetPinIdx * PIN_ROW_H + PIN_ROW_H / 2
            const lane = wireCounter++
            const d = buildOrthogonalWirePath(x1, y1, x2, y2, from, to, lane)
            const srcBlock = prog.blocks.find((bb) => bb.id === src.block_id)
            const powered =
              liveValues && srcBlock ? liveValues.pin(srcBlock, src.pin) : null
            const wireKey = `${src.block_id}.${src.pin}->${b.id}.${inp.pin}`
            const isSelected =
              selectedWire?.targetBlockId === b.id &&
              selectedWire?.targetPin === inp.pin
            const isConnectedToSelected =
              selectedBlockId === b.id || selectedBlockId === src.block_id
            const isHovered = hoveredWireKey === wireKey
            const dimOther = hoveredWireKey !== null && !isHovered
            const strokeCls = isSelected
              ? "stroke-highlight"
              : powerClass(powered)

            return (
              <g
                key={wireKey}
                className={cn(dimOther && "opacity-35")}
                onMouseEnter={() => setHoveredWireKey(wireKey)}
                onMouseLeave={() =>
                  setHoveredWireKey((cur) => (cur === wireKey ? null : cur))
                }
                onClick={(e) => {
                  e.stopPropagation()
                  onSelectBlock(null)
                  onSelectWire({
                    targetBlockId: b.id,
                    targetPin: inp.pin,
                    fromBlockId: src.block_id,
                    fromPin: src.pin,
                  })
                }}
              >
                {/* Invisible wide hit target for easy click-to-select/delete */}
                <path
                  d={d}
                  fill="none"
                  stroke="transparent"
                  strokeWidth={10}
                  style={{ cursor: readOnly ? "default" : "pointer" }}
                />
                {/* Crisp background crossing halo */}
                <path
                  d={d}
                  fill="none"
                  className="stroke-background pointer-events-none"
                  strokeWidth={4}
                />
                {/* Wire body */}
                <path
                  d={d}
                  fill="none"
                  strokeWidth={
                    isSelected || isHovered || isConnectedToSelected || powered === true
                      ? 2
                      : 1.5
                  }
                  vectorEffect="non-scaling-stroke"
                  className={cn(strokeCls, "pointer-events-none")}
                />
                {/* Animated energy pulse along energized wires */}
                {powered === true && (
                  <path
                    d={d}
                    fill="none"
                    className="stroke-background/75 ia2-flow-dash pointer-events-none"
                    strokeWidth={1.5}
                  />
                )}
                {/* Tiny directional chevron pointing right into the input stub */}
                <polygon
                  points={`${x2 - 2},${y2} ${x2 - 7},${y2 - 3} ${x2 - 7},${y2 + 3}`}
                  className={cn(
                    strokeCls.replace("stroke-", "fill-"),
                    "pointer-events-none",
                  )}
                />
              </g>
            )
          }),
      )}

      {prog.blocks.map((b) => {
        const blockLayout = layout.blockById.get(b.id)
        if (!blockLayout) return null
        return (
        <BlockGlyph
          key={b.id}
          block={b}
          layout={blockLayout}
          liveValues={liveValues}
          hasError={diagIndex.byElement.has(b.id)}
          selected={selectedBlockId === b.id}
          readOnly={readOnly}
          onPointerDown={(e) => {
            e.stopPropagation()
            onSelectWire(null)
            onSelectBlock(b.id)
            if (readOnly) return
            const svg = svgRef.current
            const rect = svg?.getBoundingClientRect()
            const rawScale = svg && rect && rect.width > 0 && viewWidth > 0 ? rect.width / viewWidth : 1
            const scale = Number.isFinite(rawScale) && rawScale > 0 ? rawScale : 1
            dragRef.current = {
              id: b.id,
              origX: blockLayout.x,
              origY: blockLayout.y,
              startClientX: e.clientX,
              startClientY: e.clientY,
              scale,
            }
            try {
              ;(e.currentTarget as Element).setPointerCapture(e.pointerId)
            } catch {
              /* synthetic events in tests have no active pointer */
            }
          }}
          onOutputPinPointerDown={(pin, e) => {
            e.stopPropagation()
            if (readOnly) return
            const outs = blockOutputs(b)
            const pinIdx = outs.indexOf(pin)
            const total = Math.max(outs.length, 1)
            const yOffset =
              HEADER_H + ((pinIdx + 0.5) * (blockLayout.h - HEADER_H)) / total
            onStartWireDrag({
              fromBlockId: b.id,
              fromPin: pin,
              fromX: blockLayout.x + blockLayout.w + STUB_LEN,
              fromY: blockLayout.y + yOffset,
              currentX: blockLayout.x + blockLayout.w + STUB_LEN,
              currentY: blockLayout.y + yOffset,
            })
          }}
        />
        )
      })}

      {/* Orthogonal wire-drag preview */}
      {wireDrag && (
        <g pointerEvents="none">
          <path
            d={(() => {
              const midX = (wireDrag.fromX + wireDrag.currentX) / 2
              return roundedOrthoPath(
                [
                  { x: wireDrag.fromX, y: wireDrag.fromY },
                  { x: midX, y: wireDrag.fromY },
                  { x: midX, y: wireDrag.currentY },
                  { x: wireDrag.currentX, y: wireDrag.currentY },
                ],
                6,
              )
            })()}
            fill="none"
            className="stroke-highlight"
            strokeWidth={1.75}
            strokeDasharray="4 3"
            vectorEffect="non-scaling-stroke"
          />
          <circle
            cx={wireDrag.currentX}
            cy={wireDrag.currentY}
            r={3.5}
            className="fill-highlight"
          />
        </g>
      )}

      {/* Output bindings: crisp right-side terminal badges with live values */}
      {prog.outputs.map((o, i) => {
        const from = layout.blockById.get(o.from_block)
        if (!from) return null
        const pinKey = `${o.from_block}.${o.from_pin}`
        const stackIdx = outCountBySourcePin.get(pinKey) ?? 0
        outCountBySourcePin.set(pinKey, stackIdx + 1)

        const x1 = from.x + from.w + STUB_LEN
        const y1 = outputPinCy(prog.blocks, from, o.from_block, o.from_pin)
        const hasDownstream = pinsWithDownstreamWire.has(pinKey)
        const targetY = hasDownstream
          ? from.y + from.h + 18 + stackIdx * 24
          : y1 + stackIdx * 24
        const tapX = x1 + 10
        const x2 = hasDownstream ? tapX + 12 : x1 + 36
        const srcBlock = prog.blocks.find((b) => b.id === o.from_block)
        const powered =
          liveValues && srcBlock ? liveValues.pin(srcBlock, o.from_pin) : null
        const liveText =
          liveValues?.varText?.(o.variable) ??
          (srcBlock ? liveValues?.pinText?.(srcBlock, o.from_pin) ?? null : null)
        const pathD =
          !hasDownstream && stackIdx === 0
            ? `M ${x1} ${y1} L ${x2} ${targetY}`
            : roundedOrthoPath(
                [
                  { x: x1, y: y1 },
                  { x: tapX, y: y1 },
                  { x: tapX, y: targetY },
                  { x: x2, y: targetY },
                ],
                5,
              )
        const nameW = Math.max(44, o.variable.length * 6.8 + 14)
        const valW = liveText ? Math.max(32, liveText.length * 6.6 + 12) : 0
        const pillW = nameW + valW

        return (
          <g key={`out-${i}`} pointerEvents="none">
            <path
              d={pathD}
              fill="none"
              strokeWidth={powered === true ? 2 : 1.5}
              vectorEffect="non-scaling-stroke"
              className={powerClass(powered)}
            />
            {powered === true && (
              <path
                d={pathD}
                fill="none"
                className="stroke-background/75 ia2-flow-dash"
                strokeWidth={1.5}
              />
            )}
            <rect
              x={x2}
              y={targetY - 10}
              width={pillW}
              height={20}
              rx={4}
              className={cn(
                "fill-card",
                powered === true ? "stroke-highlight" : "stroke-border",
              )}
              strokeWidth={powered === true ? 1.5 : 1}
            />
            <text
              x={x2 + 7}
              y={targetY + 3.5}
              className="fill-foreground"
              fontSize="10.5"
              fontFamily='"IBM Plex Mono", ui-monospace, monospace'
              fontWeight={500}
            >
              {o.variable}
            </text>
            {liveText && (
              <>
                <line
                  x1={x2 + nameW}
                  y1={targetY - 10}
                  x2={x2 + nameW}
                  y2={targetY + 10}
                  className="stroke-border"
                  strokeWidth={1}
                />
                <text
                  x={x2 + nameW + valW / 2}
                  y={targetY + 3.5}
                  textAnchor="middle"
                  className={
                    powered === true ? "fill-highlight" : "fill-muted-foreground"
                  }
                  fontSize="10"
                  fontFamily='"IBM Plex Mono", ui-monospace, monospace'
                  fontWeight={600}
                >
                  {liveText}
                </text>
              </>
            )}
          </g>
        )
      })}
    </svg>
  )
}
