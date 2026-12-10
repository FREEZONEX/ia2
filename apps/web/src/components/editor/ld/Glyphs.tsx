import { powerClass } from "@/components/editor/shared/power"
import type { LdProgram } from "@/types/generated/LdProgram"

export function ContactGlyph({
  x,
  y,
  width,
  name,
  negated,
  selected,
  powered,
  closedOnly = false,
  onClick,
}: {
  x: number
  y: number
  width: number
  name: string
  negated: boolean
  selected: boolean
  powered: boolean | null
  /** True when this contact itself is closed, but upstream power is broken. */
  closedOnly?: boolean
  onClick: () => void
}) {
  const cx = x + width / 2
  const half = 10
  const wireClass = powerClass(powered)
  // If the contact is locally closed but unpowered from upstream, draw crisp
  // foreground contact bars on dimmed wires so operators distinguish
  // "closed waiting on upstream" from "open".
  const barClass = closedOnly ? "stroke-foreground" : powerClass(powered)
  const wireWidth = powered === true ? 2 : 1.5
  return (
    <g onClick={onClick} className="cursor-pointer">
      <rect
        x={x + 4}
        y={y - 18}
        width={width - 8}
        height={36}
        fill="transparent"
      />
      <line
        x1={x}
        y1={y}
        x2={cx - half}
        y2={y}
        className={wireClass}
        strokeWidth={wireWidth}
        vectorEffect="non-scaling-stroke"
      />
      <line
        x1={cx + half}
        y1={y}
        x2={x + width}
        y2={y}
        className={wireClass}
        strokeWidth={wireWidth}
        vectorEffect="non-scaling-stroke"
      />
      {powered === true && (
        <>
          <line
            x1={x}
            y1={y}
            x2={cx - half}
            y2={y}
            className="stroke-background/75 ia2-flow-dash pointer-events-none"
            strokeWidth={1.5}
          />
          <line
            x1={cx + half}
            y1={y}
            x2={x + width}
            y2={y}
            className="stroke-background/75 ia2-flow-dash pointer-events-none"
            strokeWidth={1.5}
          />
        </>
      )}
      <line
        x1={cx - half}
        y1={y - 9}
        x2={cx - half}
        y2={y + 9}
        className={barClass}
        strokeWidth={2}
        vectorEffect="non-scaling-stroke"
      />
      <line
        x1={cx + half}
        y1={y - 9}
        x2={cx + half}
        y2={y + 9}
        className={barClass}
        strokeWidth={2}
        vectorEffect="non-scaling-stroke"
      />
      {negated && (
        <line
          x1={cx - half}
          y1={y + 9}
          x2={cx + half}
          y2={y - 9}
          className={barClass}
          strokeWidth={1.75}
          vectorEffect="non-scaling-stroke"
        />
      )}
      <text
        x={cx}
        y={y - 14}
        textAnchor="middle"
        className="fill-foreground"
        fontSize="10"
        fontFamily='"IBM Plex Mono", ui-monospace, monospace'
      >
        {name}
      </text>
      {selected && (
        <rect
          x={cx - half - 3}
          y={y - 12}
          width={half * 2 + 6}
          height={24}
          fill="none"
          className="stroke-highlight"
          strokeWidth={1.5}
          vectorEffect="non-scaling-stroke"
          rx={2}
        />
      )}
    </g>
  )
}

export function ConstGlyph({
  x,
  y,
  width,
  value,
  selected,
  powered,
  onClick,
}: {
  x: number
  y: number
  width: number
  value: boolean
  selected: boolean
  powered: boolean | null
  onClick: () => void
}) {
  const effectivePowered = powered === null ? null : powered && value
  return (
    <g onClick={onClick} className="cursor-pointer">
      <rect
        x={x}
        y={y - 14}
        width={width}
        height={28}
        fill="transparent"
      />
      <line
        x1={x}
        y1={y}
        x2={x + width}
        y2={y}
        className={
          effectivePowered === null
            ? value
              ? "stroke-foreground"
              : "stroke-muted-foreground"
            : powerClass(effectivePowered)
        }
        strokeWidth={effectivePowered === true ? 2 : 1.5}
        strokeDasharray={value ? undefined : "4 3"}
        vectorEffect="non-scaling-stroke"
      />
      {effectivePowered === true && (
        <line
          x1={x}
          y1={y}
          x2={x + width}
          y2={y}
          className="stroke-background/75 ia2-flow-dash pointer-events-none"
          strokeWidth={1.5}
        />
      )}
      <text
        x={x + width / 2}
        y={y - 8}
        textAnchor="middle"
        className="fill-muted-foreground"
        fontSize="9"
        fontFamily='"IBM Plex Mono", ui-monospace, monospace'
      >
        {value ? "TRUE" : "FALSE"}
      </text>
      {selected && (
        <rect
          x={x + 4}
          y={y - 12}
          width={width - 8}
          height={24}
          fill="none"
          className="stroke-highlight"
          strokeWidth={1.5}
          vectorEffect="non-scaling-stroke"
          rx={2}
        />
      )}
    </g>
  )
}

export function CompareGlyph({
  x,
  y,
  width,
  left,
  cmp,
  right,
  liveHint,
  selected,
  powered,
  onClick,
}: {
  x: number
  y: number
  width: number
  left: string
  cmp: string
  right: string
  liveHint?: string | null
  selected: boolean
  powered: boolean | null
  onClick: () => void
}) {
  const pad = 10
  const boxX = x + pad
  const boxW = width - pad * 2
  const boxH = 38
  const boxY = y - boxH / 2
  const cls = powerClass(powered)
  const wireWidth = powered === true ? 2 : 1.5
  const labelClass =
    powered === null
      ? "fill-foreground"
      : powered
        ? "fill-highlight"
        : "fill-muted-foreground"
  return (
    <g onClick={onClick} className="cursor-pointer">
      <rect
        x={x + 2}
        y={y - 22}
        width={width - 4}
        height={44}
        fill="transparent"
      />
      <line
        x1={x}
        y1={y}
        x2={boxX}
        y2={y}
        className={cls}
        strokeWidth={wireWidth}
        vectorEffect="non-scaling-stroke"
      />
      <line
        x1={boxX + boxW}
        y1={y}
        x2={x + width}
        y2={y}
        className={cls}
        strokeWidth={wireWidth}
        vectorEffect="non-scaling-stroke"
      />
      <rect
        x={boxX}
        y={boxY}
        width={boxW}
        height={boxH}
        rx={3}
        className={`fill-card ${cls}`}
        strokeWidth={powered === true ? 1.75 : 1.25}
        vectorEffect="non-scaling-stroke"
      />
      <text
        x={boxX + boxW / 2}
        y={boxY + 11}
        textAnchor="middle"
        className={labelClass}
        fontSize="10"
        fontFamily='"IBM Plex Mono", ui-monospace, monospace'
      >
        {left}
      </text>
      <text
        x={boxX + boxW / 2}
        y={boxY + 22}
        textAnchor="middle"
        className={labelClass}
        fontSize="11"
        fontFamily='"IBM Plex Mono", ui-monospace, monospace'
        fontWeight={700}
      >
        {cmp}
      </text>
      <text
        x={boxX + boxW / 2}
        y={boxY + 33}
        textAnchor="middle"
        className={labelClass}
        fontSize="10"
        fontFamily='"IBM Plex Mono", ui-monospace, monospace'
      >
        {right}
      </text>
      {liveHint && (
        <text
          x={boxX + boxW / 2}
          y={boxY + boxH + 10}
          textAnchor="middle"
          className="fill-muted-foreground pointer-events-none"
          fontSize="8.5"
          fontFamily='"IBM Plex Mono", ui-monospace, monospace'
        >
          {liveHint}
        </text>
      )}
      {selected && (
        <rect
          x={boxX - 2}
          y={boxY - 2}
          width={boxW + 4}
          height={boxH + 4}
          rx={4}
          fill="none"
          className="stroke-highlight"
          strokeWidth={1.5}
          vectorEffect="non-scaling-stroke"
        />
      )}
    </g>
  )
}

export function FbCallGlyph({
  x,
  y,
  width,
  instance,
  fbType,
  outputPin,
  selected,
  powered,
  onClick,
}: {
  x: number
  y: number
  width: number
  instance: string
  fbType: string
  outputPin: string
  selected: boolean
  powered: boolean | null
  onClick: () => void
}) {
  const pad = 10
  const boxX = x + pad
  const boxW = width - pad * 2
  const boxH = 38
  const boxY = y - boxH / 2
  const cls = powerClass(powered)
  const wireWidth = powered === true ? 2 : 1.5
  const labelClass =
    powered === null
      ? "fill-foreground"
      : powered
        ? "fill-highlight"
        : "fill-muted-foreground"
  const showPinTag = outputPin !== "Q"
  return (
    <g onClick={onClick} className="cursor-pointer">
      <rect
        x={x + 2}
        y={y - 24}
        width={width - 4}
        height={48}
        fill="transparent"
      />
      <text
        x={boxX + boxW / 2}
        y={boxY - 4}
        textAnchor="middle"
        className="fill-foreground"
        fontSize="10"
        fontFamily='"IBM Plex Mono", ui-monospace, monospace'
      >
        {instance}
      </text>
      <line
        x1={x}
        y1={y}
        x2={boxX}
        y2={y}
        className={cls}
        strokeWidth={wireWidth}
        vectorEffect="non-scaling-stroke"
      />
      <line
        x1={boxX + boxW}
        y1={y}
        x2={x + width}
        y2={y}
        className={cls}
        strokeWidth={wireWidth}
        vectorEffect="non-scaling-stroke"
      />
      <rect
        x={boxX}
        y={boxY}
        width={boxW}
        height={boxH}
        rx={3}
        className={`fill-card ${cls}`}
        strokeWidth={powered === true ? 1.75 : 1.25}
        vectorEffect="non-scaling-stroke"
      />
      <text
        x={boxX + boxW / 2}
        y={y + 5}
        textAnchor="middle"
        className={labelClass}
        fontSize="13"
        fontFamily='"IBM Plex Mono", ui-monospace, monospace'
        fontWeight={700}
      >
        {fbType}
      </text>
      {showPinTag && (
        <text
          x={boxX + boxW - 4}
          y={boxY + boxH - 4}
          textAnchor="end"
          className={labelClass}
          fontSize="9"
          fontFamily='"IBM Plex Mono", ui-monospace, monospace'
        >
          .{outputPin}
        </text>
      )}
      {selected && (
        <rect
          x={boxX - 2}
          y={boxY - 2}
          width={boxW + 4}
          height={boxH + 4}
          rx={4}
          fill="none"
          className="stroke-highlight"
          strokeWidth={1.5}
          vectorEffect="non-scaling-stroke"
        />
      )}
    </g>
  )
}

export function CoilGlyph({
  coil,
  x,
  y,
  selected,
  energised,
  onClick,
}: {
  coil: LdProgram["rungs"][number]["coils"][number]
  x: number
  y: number
  selected: boolean
  energised: boolean | null
  onClick: () => void
}) {
  const w = 36
  const r = 10
  const cx = x + w / 2
  const inner =
    coil.kind === "set" ? "S" : coil.kind === "reset" ? "R" : null
  const arcClass =
    energised === null
      ? "stroke-foreground"
      : energised
        ? "stroke-highlight"
        : "stroke-muted-foreground/60"
  const innerClass =
    energised === null
      ? "fill-foreground"
      : energised
        ? "fill-highlight"
        : "fill-muted-foreground/60"
  return (
    <g onClick={onClick} className="cursor-pointer">
      <rect
        x={x - 4}
        y={y - 18}
        width={w + 8}
        height={36}
        fill="transparent"
      />
      {energised === true && (
        <circle
          cx={cx}
          cy={y}
          r={r - 1}
          className="fill-highlight/15 pointer-events-none"
        />
      )}
      <text
        x={cx}
        y={y - 14}
        textAnchor="middle"
        className="fill-foreground"
        fontSize="10"
        fontFamily='"IBM Plex Mono", ui-monospace, monospace'
      >
        {coil.var}
      </text>
      <path
        d={`M ${cx - r} ${y - r} A ${r * 1.2} ${r * 1.2} 0 0 0 ${cx - r} ${y + r}`}
        fill="none"
        className={arcClass}
        strokeWidth={energised === true ? 2 : 1.75}
        vectorEffect="non-scaling-stroke"
      />
      <path
        d={`M ${cx + r} ${y - r} A ${r * 1.2} ${r * 1.2} 0 0 1 ${cx + r} ${y + r}`}
        fill="none"
        className={arcClass}
        strokeWidth={energised === true ? 2 : 1.75}
        vectorEffect="non-scaling-stroke"
      />
      {inner && (
        <text
          x={cx}
          y={y + 4}
          textAnchor="middle"
          className={innerClass}
          fontSize="11"
          fontFamily='"IBM Plex Mono", ui-monospace, monospace'
          fontWeight={600}
        >
          {inner}
        </text>
      )}
      {selected && (
        <rect
          x={cx - r - 4}
          y={y - r - 4}
          width={(r + 4) * 2}
          height={(r + 4) * 2}
          fill="none"
          className="stroke-highlight"
          strokeWidth={1.5}
          vectorEffect="non-scaling-stroke"
          rx={2}
        />
      )}
    </g>
  )
}
