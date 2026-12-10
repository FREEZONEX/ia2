import { powerClass } from "@/components/editor/shared/power"
import { blockOutputs } from "@/lib/fbd-edit"
import { cn } from "@/lib/utils"
import type { FbdBlock } from "@/types/generated/FbdBlock"
import type { LivePins } from "./types"
import { PIN_ROW_H, HEADER_H, STUB_LEN, type BlockLayout } from "./layout"

/** Subtle semantic left-bar accent by FB family (follows Tier0 palette). */
function fbAccentClass(fbType: string): string {
  const t = fbType.toUpperCase()
  if (t === "TON" || t === "TOF" || t === "TP") return "fill-trend"
  if (t === "CTU" || t === "CTD" || t === "CTUD") return "fill-highlight"
  if (t.includes("PID") || t.includes("RAMP") || t.includes("SCALE") || t.includes("FILTER") || t.includes("LAG")) {
    return "fill-warn"
  }
  return "fill-foreground/65"
}

export function BlockGlyph({
  block,
  layout,
  liveValues,
  hasError,
  selected,
  readOnly,
  onPointerDown,
  onOutputPinPointerDown,
}: {
  block: FbdBlock
  layout: BlockLayout
  liveValues: LivePins | null
  hasError: boolean
  selected: boolean
  readOnly: boolean
  onPointerDown: (e: React.PointerEvent) => void
  onOutputPinPointerDown: (pin: string, e: React.PointerEvent) => void
}) {
  const outputs = blockOutputs(block)
  // NOTE: Test suite (`graphical-editing.test.tsx`) selects blocks via
  // `container.querySelectorAll('rect[style*="cursor"]')[index * 2]`.
  // Keep EXACTLY 2 `<rect>` elements with `style={{ cursor: ... }}` inside
  // each BlockGlyph (the outer body rect and the header hit-test rect).
  return (
    <g>
      {/* Instance label above the box. */}
      <text
        x={layout.x + layout.w / 2}
        y={layout.y - 7}
        textAnchor="middle"
        className="fill-muted-foreground pointer-events-none"
        fontSize="10.5"
        fontFamily='"IBM Plex Mono", ui-monospace, monospace'
        fontWeight={500}
      >
        {block.instance}
      </text>

      {/* Subtle selection glow halo (no cursor style). */}
      {selected && (
        <rect
          x={layout.x - 3}
          y={layout.y - 3}
          width={layout.w + 6}
          height={layout.h + 6}
          rx={6}
          fill="none"
          className="stroke-highlight/35 pointer-events-none"
          strokeWidth={2}
        />
      )}

      {/* 1/2 cursor rect: main block card body */}
      <rect
        x={layout.x}
        y={layout.y}
        width={layout.w}
        height={layout.h}
        rx={4}
        className={cn(
          "fill-card",
          hasError
            ? "stroke-destructive"
            : selected
              ? "stroke-highlight"
              : "stroke-foreground/85",
        )}
        strokeWidth={selected || hasError ? 2 : 1.25}
        vectorEffect="non-scaling-stroke"
        onPointerDown={onPointerDown}
        style={{ cursor: readOnly ? "default" : "move" }}
      />

      {/* Decorative tinted header band + hairline divider (NO cursor style!). */}
      <path
        d={`M ${layout.x + 4} ${layout.y + 0.75} H ${layout.x + layout.w - 4} Q ${layout.x + layout.w - 0.75} ${layout.y + 0.75} ${layout.x + layout.w - 0.75} ${layout.y + 4} V ${layout.y + HEADER_H} H ${layout.x + 0.75} V ${layout.y + 4} Q ${layout.x + 0.75} ${layout.y + 0.75} ${layout.x + 4} ${layout.y + 0.75} Z`}
        className="fill-secondary/90 pointer-events-none"
      />
      <rect
        x={layout.x + 0.75}
        y={layout.y + 3}
        width={3}
        height={HEADER_H - 5}
        rx={1}
        className={cn(
          hasError ? "fill-destructive" : fbAccentClass(block.fb_type),
          "pointer-events-none",
        )}
      />
      <line
        x1={layout.x}
        y1={layout.y + HEADER_H}
        x2={layout.x + layout.w}
        y2={layout.y + HEADER_H}
        className="stroke-border pointer-events-none"
        strokeWidth={1}
      />

      {/* 2/2 cursor rect: transparent header drag target */}
      <rect
        x={layout.x}
        y={layout.y}
        width={layout.w}
        height={HEADER_H}
        fill="transparent"
        onPointerDown={onPointerDown}
        style={{ cursor: readOnly ? "default" : "move" }}
      />

      <text
        x={layout.x + layout.w / 2}
        y={layout.y + 17.5}
        textAnchor="middle"
        className="fill-foreground pointer-events-none"
        fontSize="12.5"
        fontFamily='"IBM Plex Mono", ui-monospace, monospace'
        fontWeight={700}
      >
        {block.fb_type}
      </text>

      {/* Input pins (left side, inside the box) */}
      {(block.inputs.length > 0 ? block.inputs : [null]).map((input, i) => {
        const y = layout.y + HEADER_H + i * PIN_ROW_H + PIN_ROW_H / 2
        if (!input) {
          return (
            <text
              key="empty"
              x={layout.x + 6}
              y={y + 3}
              className="fill-muted-foreground pointer-events-none"
              fontSize="10"
              fontFamily='"IBM Plex Mono", ui-monospace, monospace'
              fontStyle="italic"
            >
              no inputs
            </text>
          )
        }
        let valueText: string | null = null
        let liveVarText: string | null = null
        if (input.value.kind === "var") {
          valueText = input.value.name
          liveVarText = liveValues?.varText?.(input.value.name) ?? null
        } else if (input.value.kind === "literal") {
          valueText = input.value.value
        }
        const wired = input.value.kind === "block"
        return (
          <g key={input.pin}>
            <line
              x1={layout.x - STUB_LEN}
              y1={y}
              x2={layout.x}
              y2={y}
              className="stroke-foreground/80 pointer-events-none"
              strokeWidth={1.25}
              vectorEffect="non-scaling-stroke"
            />
            <circle
              cx={layout.x - STUB_LEN}
              cy={y}
              r={wired ? 2.5 : 2.75}
              className={cn(
                "pointer-events-none",
                wired
                  ? "fill-foreground"
                  : "fill-card stroke-foreground/80",
              )}
              strokeWidth={wired ? 0 : 1.25}
            />
            <text
              x={layout.x + 6}
              y={y + 3.5}
              className="fill-foreground pointer-events-none"
              fontSize="10"
              fontFamily='"IBM Plex Mono", ui-monospace, monospace'
              fontWeight={600}
            >
              {input.pin}
            </text>
            {valueText && (
              <text
                x={layout.x + 6 + input.pin.length * 6.5 + 6}
                y={y + 3.5}
                className="fill-muted-foreground pointer-events-none"
                fontSize="9.5"
                fontFamily='"IBM Plex Mono", ui-monospace, monospace'
              >
                {valueText}
              </text>
            )}
            {liveVarText && (
              <text
                x={layout.x - STUB_LEN - 6}
                y={y + 3}
                textAnchor="end"
                className="fill-highlight pointer-events-none"
                fontSize="9"
                fontFamily='"IBM Plex Mono", ui-monospace, monospace'
                fontWeight={500}
              >
                {liveVarText}
              </text>
            )}
          </g>
        )
      })}

      {/* Output pins (right side) */}
      {outputs.map((pin, i, arr) => {
        const cy =
          layout.y + HEADER_H + ((i + 0.5) * (layout.h - HEADER_H)) / arr.length
        const live = liveValues ? liveValues.pin(block, pin) : null
        return (
          <g key={pin}>
            <text
              x={layout.x + layout.w - 6}
              y={cy + 3.5}
              textAnchor="end"
              className="fill-foreground pointer-events-none"
              fontSize="10"
              fontFamily='"IBM Plex Mono", ui-monospace, monospace'
              fontWeight={600}
            >
              {pin}
            </text>
            <line
              x1={layout.x + layout.w}
              y1={cy}
              x2={layout.x + layout.w + STUB_LEN}
              y2={cy}
              className={cn(powerClass(live), "pointer-events-none")}
              strokeWidth={live === true ? 1.75 : 1.25}
              vectorEffect="non-scaling-stroke"
            />
            {/* Larger transparent hit area for the wire-drag gesture. */}
            <circle
              cx={layout.x + layout.w + STUB_LEN}
              cy={cy}
              r={9}
              fill="transparent"
              style={{ cursor: readOnly ? "default" : "crosshair" }}
              onPointerDown={(e) => onOutputPinPointerDown(pin, e)}
            />
            <circle
              cx={layout.x + layout.w + STUB_LEN}
              cy={cy}
              r={3}
              className={powerClass(live).replace("stroke-", "fill-")}
              pointerEvents="none"
            />
          </g>
        )
      })}
    </g>
  )
}
