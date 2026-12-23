/**
 * The built-in HMI symbol library — high-performance operator graphics
 * (ISA-101, the High Performance HMI Handbook) drawn with ISA-5.1 glyph
 * shapes on the Tier0 neutrals (`--hmi-*` tokens in styles.css).
 *
 * One grammar for every symbol:
 * - Equipment is gray. State is carried by form, not hue: dark "ink" fill
 *   means running / open / on, a hollow outline means stopped / closed /
 *   off. No red-green pairs, no gradients, no gloss.
 * - Hue appears only when it means something: the alarm colour (always
 *   with the alarm badge, so the state survives colour blindness and
 *   grayscale screens), the warn colour, the setpoint marker and the
 *   product itself (a muted steel blue).
 * - Measured values are IBM Plex Mono with tabular figures; tag numbers
 *   are small mono captions; descriptive labels are IBM Plex Sans.
 * - Strokes are 1.5 px, fault outlines 2 px, corners follow the Tier0
 *   4 px control radius.
 *
 * Contract per symbol (mirrored by the server's /api/hmi-symbols catalog):
 * a `live` map with the resolved numeric value per bind key (null when
 * unresolved), a feedback state for binary status glyphs, and the node's
 * static `props`.
 */

import { useId, type ReactNode } from "react"

import { cn } from "@/lib/utils"
import { cssColor, type StateFeedback } from "@/lib/hmi-binding"
import { sampleSegments } from "@/lib/var-history"

export type SymbolLive = Record<string, number | null>
export const SYMBOL_STATE_BINDINGS: ReadonlyMap<string, string> = new Map([
  ["valve", "open"],
  ["pump", "running"],
  ["motor", "running"],
  ["fan", "running"],
  ["conveyor", "running"],
  ["indicator", "on"],
  ["switch", "on"],
])

/** State binding key carrying feedback quality for a binary status symbol.
 *  Alarm-only indicators (as emitted by `cs hmi generate overview`) bind
 *  `alarm` without `on`, so their quality follows `alarm`. */
export function symbolStateBindKey(
  symbol: string,
  bind: Readonly<Record<string, unknown>>,
): string | undefined {
  if (symbol === "indicator" && bind["on"] === undefined && bind["alarm"] !== undefined) {
    return "alarm"
  }
  return SYMBOL_STATE_BINDINGS.get(symbol)
}

type Props = {
  symbol: string
  w: number
  h: number
  live: SymbolLive
  props: Record<string, unknown>
  feedback?: StateFeedback
  /** Inline feedback badge for horizontal row symbols (`indicator`, `switch`)
   *  so quality markers sit in-flow without covering icons, alarms, or labels. */
  feedbackBadge?: ReactNode
  /** Mapped-input warning for a row whose state badge uses a different bind. */
  sourceBadge?: ReactNode
  /** Resolved color from the node's `color` bind (map output), when set.
   *  Wins over `props.color`; both fall back to the symbol default. */
  liveColor?: string | null
  /** Recent samples for history-drawing symbols (sparkline). */
  history?: (number | null)[]
}

type SymProps = {
  w: number
  h: number
  live: SymbolLive
  props: Record<string, unknown>
  liveColor?: string | null
}

type FeedbackSymProps = SymProps & { feedback: StateFeedback; feedbackBadge?: ReactNode; sourceBadge?: ReactNode }

const STROKE = 1.5
const FAULT_STROKE = 2
/** Height reserved under a glyph for its tag caption. */
const TAG_H = 15

const alarmActive = (v: number | null | undefined) => v != null && v !== 0

function label(props: Record<string, unknown>): string | null {
  const l = props["label"]
  return typeof l === "string" && l.length > 0 ? l : null
}

function num(props: Record<string, unknown>, key: string, dflt: number): number {
  const v = props[key]
  return typeof v === "number" && Number.isFinite(v) ? v : dflt
}

function str(props: Record<string, unknown>, key: string): string | null {
  const v = props[key]
  return typeof v === "string" && v.length > 0 ? v : null
}

/** Compact numeric text: integers stay whole, everything else one decimal. */
function fmt(v: number): string {
  return Number.isInteger(v) ? String(v) : v.toFixed(1)
}

/** Effective accent color for a symbol: live map output, then the static
 *  prop, then the given default — always run through the token table. */
function accent(
  liveColor: string | null | undefined,
  props: Record<string, unknown>,
  dflt: string,
): string {
  return cssColor(liveColor ?? str(props, "color") ?? dflt)
}

export function HmiSymbol({ symbol, w, h, live, props, feedback = "unknown", feedbackBadge, sourceBadge, liveColor, history }: Props) {
  switch (symbol) {
    case "tank":
      return <Tank w={w} h={h} live={live} props={props} liveColor={liveColor} />
    case "valve":
      return <Valve w={w} h={h} live={live} props={props} feedback={feedback} />
    case "pump":
      return <Pump w={w} h={h} live={live} props={props} feedback={feedback} />
    case "motor":
      return <Motor w={w} h={h} live={live} props={props} feedback={feedback} />
    case "pipe_h":
      return <Pipe w={w} h={h} live={live} props={{ ...props, orientation: "h" }} liveColor={liveColor} />
    case "pipe_v":
      return <Pipe w={w} h={h} live={live} props={{ ...props, orientation: "v" }} liveColor={liveColor} />
    case "pipe":
      return <Pipe w={w} h={h} live={live} props={props} liveColor={liveColor} />
    case "gauge":
      return <Gauge w={w} h={h} live={live} props={props} />
    case "indicator":
      return <Indicator w={w} h={h} live={live} props={props} feedback={feedback} feedbackBadge={feedbackBadge} sourceBadge={sourceBadge} />
    case "setpoint":
      return <SetpointChip w={w} h={h} live={live} props={props} />
    case "analog":
      return props.orientation === "h"
        ? <HorizontalAnalog w={w} h={h} live={live} props={props} />
        : <Analog w={w} h={h} live={live} props={props} />
    case "bar":
      return <Bar w={w} h={h} live={live} props={props} liveColor={liveColor} />
    case "led":
      return <Led w={w} h={h} live={live} props={props} liveColor={liveColor} />
    case "sparkline":
      return <Sparkline w={w} h={h} live={live} props={props} history={history ?? []} />
    case "fan":
      return <Fan w={w} h={h} live={live} props={props} feedback={feedback} />
    case "conveyor":
      return <Conveyor w={w} h={h} live={live} props={props} feedback={feedback} />
    case "switch":
      return <Switch w={w} h={h} live={live} props={props} feedback={feedback} feedbackBadge={feedbackBadge} sourceBadge={sourceBadge} />
    default:
      // Unknown symbol: visible placeholder, never a silent hole —
      // validate warns about it too.
      return (
        <div className="flex h-full w-full items-center justify-center rounded border border-dashed border-hmi-warn/70 font-mono text-[10px] text-hmi-warn">
          {symbol}?
        </div>
      )
  }
}

// ---- shared pieces --------------------------------------------------

/** Tag caption under a glyph: small mono, muted, tracked out like a
 *  P&ID tag number. */
function Tag({ text }: { text: string | null }) {
  if (!text) return null
  return (
    <div title={text} className="h-[15px] max-w-full truncate pt-[2px] text-center font-mono text-[10px] leading-none tracking-[0.04em] text-hmi-text-muted">
      {text}
    </div>
  )
}

/** The alarm indicator: a filled rounded square with an exclamation
 *  mark. Colour plus shape, so an alarm reads on any screen and for any
 *  viewer (ISA-101 redundant coding). Drawn in SVG user units. */
function AlarmBadge({ x, y, size = 13 }: { x: number; y: number; size?: number }) {
  return (
    <g data-hmi-alarm="true" transform={`translate(${x} ${y})`}>
      <rect width={size} height={size} rx={2.5} className="fill-hmi-alarm" />
      <rect x={size / 2 - 0.9} y={size * 0.2} width={1.8} height={size * 0.38} rx={0.9} className="fill-hmi-alarm-foreground" />
      <circle cx={size / 2} cy={size * 0.76} r={1.05} className="fill-hmi-alarm-foreground" />
    </g>
  )
}

/** HTML twin of AlarmBadge for symbols laid out with CSS boxes. */
function AlarmBadgeBox({ className }: { className?: string }) {
  return (
    <svg data-hmi-alarm="true" width={13} height={13} viewBox="0 0 13 13" className={cn("shrink-0", className)} aria-hidden="true">
      <rect width={13} height={13} rx={2.5} className="fill-hmi-alarm" />
      <rect x={5.6} y={2.6} width={1.8} height={4.9} rx={0.9} className="fill-hmi-alarm-foreground" />
      <circle cx={6.5} cy={9.9} r={1.05} className="fill-hmi-alarm-foreground" />
    </svg>
  )
}

function unavailable(feedback: StateFeedback) {
  return feedback === "unknown" || feedback === "stale"
}

/** Equipment paint by state: ink when active, solid outline when
 *  inactive, dashed outline when feedback is unavailable. Fault is independent. */
function equipment(feedback: StateFeedback, fault: boolean) {
  const active = feedback === "on"
  return {
    body: active ? "fill-hmi-ink" : "fill-hmi-surface",
    outline: fault ? "stroke-hmi-alarm" : active ? "stroke-hmi-ink" : "stroke-hmi-line-strong",
    width: fault ? FAULT_STROKE : STROKE,
    dash: unavailable(feedback) ? "3 2" : undefined,
    detail: active ? "fill-hmi-ink-foreground" : "fill-hmi-line-strong",
    detailStroke: active ? "stroke-hmi-ink-foreground" : "stroke-hmi-line-strong",
  }
}

/** Glyph box for square equipment symbols: the drawing area above the
 *  tag caption, and the side of the largest centred square in it. */
function glyphBox(w: number, h: number, props: Record<string, unknown>) {
  const gh = Math.max(8, h - (label(props) ? TAG_H : 0))
  return { gw: w, gh, s: Math.max(8, Math.min(w, gh)) }
}

// ---- vessels & equipment -------------------------------------------

/** Vertical vessel with dished heads (the P&ID vessel outline). The
 *  product fills from the bottom in the muted process tone with a crisp
 *  surface line; a `color` bind/prop recolors the product; ticks mark the
 *  quarters; `alarm` turns the shell red and adds the alarm badge. */
function Tank({ w, h, live, props, liveColor }: SymProps) {
  const clipId = useId()
  const raw = live["value"]
  const min = num(props, "min", 0)
  const max = num(props, "max", 100)
  const span = max - min || 1
  const lo = num(props, "lo", NaN)
  const hi = num(props, "hi", NaN)
  const pct = raw == null ? 0 : Math.max(0, Math.min(100, ((raw - min) / span) * 100))
  const alarm = alarmActive(live["alarm"])
  const unit = typeof props["unit"] === "string" ? (props["unit"] as string) : "%"
  const scaled = props.scaled !== false
  const product = liveColor ?? str(props, "color")
  const { gw, gh } = glyphBox(w, h, props)
  const pad = alarm ? FAULT_STROKE : STROKE
  const x0 = pad, x1 = gw - pad, y0 = pad, y1 = gh - pad
  const head = Math.max(4, Math.min(14, (x1 - x0) * 0.16, (y1 - y0) * 0.2))
  const rx = (x1 - x0) / 2
  const shell = `M${x0} ${y0 + head} A${rx} ${head} 0 0 1 ${x1} ${y0 + head} L${x1} ${y1 - head} A${rx} ${head} 0 0 1 ${x0} ${y1 - head} Z`
  const inner0 = y0 + head * 0.35, inner1 = y1 - head * 0.35
  const surfaceY = inner1 - (inner1 - inner0) * (pct / 100)
  const tickX = x1 - 6
  const yForVal = (v: number) =>
    inner1 - (inner1 - inner0) * Math.max(0, Math.min(1, (v - min) / span))
  return (
    <div className="flex h-full w-full flex-col items-center">
      <svg width={gw} height={gh} viewBox={`0 0 ${gw} ${gh}`} className="overflow-visible">
        <defs>
          <clipPath id={clipId}>
            <path d={shell} />
          </clipPath>
        </defs>
        {/* Subtle side inlet/outlet vessel nozzle flanges */}
        <line x1={x0 - 4} y1={y0 + head + 12} x2={x0} y2={y0 + head + 12} className="stroke-hmi-line-strong" strokeWidth={2.5} strokeLinecap="round" />
        <line x1={x1} y1={y1 - head - 12} x2={x1 + 4} y2={y1 - head - 12} className="stroke-hmi-line-strong" strokeWidth={2.5} strokeLinecap="round" />
        <path d={shell} className="fill-hmi-surface" />
        {scaled && raw != null && (
          <g clipPath={`url(#${clipId})`}>
            <rect
              x={0}
              y={surfaceY}
              width={gw}
              height={Math.max(0, gh - surfaceY)}
              className={cn("hmi-ease-geom", !product && "fill-hmi-process")}
              style={product ? { fill: cssColor(product), fillOpacity: 0.26 } : undefined}
            />
            <rect
              x={0}
              y={surfaceY - 1}
              width={gw}
              height={2}
              className={cn("hmi-ease-geom", !product && "fill-hmi-process-line")}
              style={product ? { fill: cssColor(product) } : undefined}
            />
          </g>
        )}
        {Number.isFinite(lo) && Number.isFinite(hi) && (
          <line
            x1={x0 + 3}
            y1={yForVal(hi)}
            x2={x0 + 3}
            y2={yForVal(lo)}
            className="stroke-hmi-band"
            strokeWidth={3}
            strokeLinecap="round"
          />
        )}
        {scaled && [25, 50, 75].map((q) => {
          const y = inner1 - (inner1 - inner0) * (q / 100)
          return <line key={q} x1={tickX} y1={y} x2={x1 - 1} y2={y} className="stroke-hmi-line" strokeWidth={1} />
        })}
        <path
          d={shell}
          className={cn("fill-none", alarm ? "stroke-hmi-alarm" : "stroke-hmi-line-strong")}
          strokeWidth={alarm ? FAULT_STROKE : STROKE}
          strokeLinejoin="round"
        />
        <text
          x={gw / 2}
          y={(y0 + y1) / 2 + 4.5}
          textAnchor="middle"
          className="fill-foreground stroke-hmi-surface font-mono text-[13px] font-medium tabular-nums"
          style={{ paintOrder: "stroke", strokeWidth: 3, strokeLinejoin: "round" }}
        >
          {raw == null ? "—" : fmt(raw)}
          {raw != null && <tspan className="fill-hmi-text-muted text-[10px] font-normal" dx={1.5}>{unit}</tspan>}
        </text>
        {alarm && <AlarmBadge x={x1 - 6.5} y={Math.max(0, y0 - 2)} />}
      </svg>
      <Tag text={label(props)} />
    </div>
  )
}

/** ISA-5.1 actuated block valve: bowtie body centred on the line, a stem
 *  and a diaphragm actuator above. Open = ink body, closed = hollow.
 *  `orientation: "v"` turns the body for vertical lines. */
function Valve({ w, h, live, props, feedback }: FeedbackSymProps) {
  const fault = alarmActive(live["fault"])
  const vertical = str(props, "orientation") === "v"
  const { gw, gh, s } = glyphBox(w, h, props)
  const cx = gw / 2, cy = gh / 2
  const half = s * 0.42
  const bodyH = s * 0.27
  const paint = equipment(feedback, fault)
  const body = `M${cx - half} ${cy - bodyH} L${cx} ${cy} L${cx - half} ${cy + bodyH} Z M${cx + half} ${cy - bodyH} L${cx} ${cy} L${cx + half} ${cy + bodyH} Z`
  const stemTop = cy - s * 0.32
  const dome = Math.max(3, s * 0.15)
  return (
    <div className="flex h-full w-full flex-col items-center">
      <svg width={gw} height={gh} viewBox={`0 0 ${gw} ${gh}`} className="overflow-visible">
        <g transform={vertical ? `rotate(90 ${cx} ${cy})` : undefined}>
          <line x1={cx} y1={cy} x2={cx} y2={stemTop} className={paint.outline} strokeWidth={STROKE} />
          <path
            d={`M${cx - dome} ${stemTop} A${dome} ${dome} 0 0 1 ${cx + dome} ${stemTop} Z`}
            className={cn("fill-hmi-surface", fault ? "stroke-hmi-alarm" : "stroke-hmi-line-strong")}
            strokeWidth={STROKE}
            strokeLinejoin="round"
          />
          <path d={body} className={cn(paint.body, paint.outline)} strokeWidth={paint.width} strokeDasharray={paint.dash} strokeLinejoin="round" />
        </g>
        {fault && <AlarmBadge x={cx + half - 4} y={Math.max(0, cy - s / 2 - 2)} />}
      </svg>
      <Tag text={label(props)} />
    </div>
  )
}

/** ISA-5.1 centrifugal pump: a casing circle with a tangential discharge
 *  nozzle and a foot. Running = ink casing, stopped = hollow. */
function Pump({ w, h, live, props, feedback }: FeedbackSymProps) {
  const running = feedback === "on"
  const fault = alarmActive(live["fault"])
  const { gw, gh, s } = glyphBox(w, h, props)
  const cx = gw / 2, cy = gh / 2 - s * 0.03
  const r = s * 0.33
  const paint = equipment(feedback, fault)
  const nozzleH = r * 0.5
  const casing = `M${cx} ${cy - r} L${cx + r * 1.32} ${cy - r} L${cx + r * 1.32} ${cy - r + nozzleH} L${cx + r * 0.86} ${cy - r + nozzleH} A${r} ${r} 0 1 1 ${cx} ${cy - r} Z`
  const foot = `M${cx - r * 0.5} ${cy + r * 0.86} L${cx - r * 0.86} ${cy + r * 1.32} L${cx + r * 0.86} ${cy + r * 1.32} L${cx + r * 0.5} ${cy + r * 0.86}`
  const vane = `M${cx} ${cy} Q${cx + r * 0.25} ${cy - r * 0.35} ${cx} ${cy - r * 0.62}`
  return (
    <div className="flex h-full w-full flex-col items-center">
      <svg width={gw} height={gh} viewBox={`0 0 ${gw} ${gh}`} className="overflow-visible">
        <path d={foot} className="fill-none stroke-hmi-line-strong" strokeWidth={STROKE} strokeLinejoin="round" />
        <path d={casing} className={cn(paint.body, paint.outline)} strokeWidth={paint.width} strokeDasharray={paint.dash} strokeLinejoin="round" />
        {/* Discharge flange cap */}
        <line
          x1={cx + r * 1.32}
          y1={cy - r - 1.5}
          x2={cx + r * 1.32}
          y2={cy - r + nozzleH + 1.5}
          className={paint.outline}
          strokeWidth={2}
          strokeLinecap="round"
        />
        {/* 3-vane impeller turns steadily while running */}
        <g
          className={cn(running && "hmi-spin")}
          style={running ? { transformBox: "view-box", transformOrigin: `${cx}px ${cy}px` } : undefined}
        >
          {[0, 120, 240].map((a) => (
            <path
              key={a}
              d={vane}
              transform={`rotate(${a} ${cx} ${cy})`}
              className={cn("fill-none", paint.detailStroke)}
              strokeWidth={1.4}
              strokeLinecap="round"
            />
          ))}
        </g>
        <circle cx={cx} cy={cy} r={Math.max(1.8, r * 0.2)} className={paint.detail} />
        {fault && <AlarmBadge x={cx + r * 0.7} y={Math.max(0, cy + r * 0.45)} />}
      </svg>
      <Tag text={label(props)} />
    </div>
  )
}

/** ISA-5.1 motor: a circle with "M". Running = ink, stopped = hollow. */
function Motor({ w, h, live, props, feedback }: FeedbackSymProps) {
  const fault = alarmActive(live["fault"])
  const { gw, gh, s } = glyphBox(w, h, props)
  const cx = gw / 2, cy = gh / 2
  const r = s * 0.38
  const paint = equipment(feedback, fault)
  return (
    <div className="flex h-full w-full flex-col items-center">
      <svg width={gw} height={gh} viewBox={`0 0 ${gw} ${gh}`} className="overflow-visible">
        <circle cx={cx} cy={cy} r={r} className={cn(paint.body, paint.outline)} strokeWidth={paint.width} strokeDasharray={paint.dash} />
        <text
          x={cx}
          y={cy + r * 0.34}
          textAnchor="middle"
          className={cn("font-sans font-semibold", paint.detail)}
          style={{ fontSize: Math.max(8, r * 0.95) }}
        >
          M
        </text>
        {fault && <AlarmBadge x={cx + r * 0.55} y={Math.max(0, cy - r - 4)} />}
      </svg>
      <Tag text={label(props)} />
    </div>
  )
}

/** Fan / blower: housing circle with three swept blades that turn slowly
 *  while running. Running = ink blades, stopped = hollow blades. */
function Fan({ w, h, live, props, feedback }: FeedbackSymProps) {
  const running = feedback === "on"
  const fault = alarmActive(live["fault"])
  const { gw, gh, s } = glyphBox(w, h, props)
  const c = { x: gw / 2, y: gh / 2 }
  const r = s * 0.42
  const blade = `M${c.x} ${c.y} C${c.x - r * 0.34} ${c.y - r * 0.2} ${c.x - r * 0.42} ${c.y - r * 0.74} ${c.x - r * 0.06} ${c.y - r * 0.82} C${c.x + r * 0.22} ${c.y - r * 0.74} ${c.x + r * 0.2} ${c.y - r * 0.3} ${c.x} ${c.y} Z`
  return (
    <div className="flex h-full w-full flex-col items-center">
      <svg width={gw} height={gh} viewBox={`0 0 ${gw} ${gh}`} className="overflow-visible">
        <circle
          cx={c.x}
          cy={c.y}
          r={r}
          className={cn("fill-hmi-surface", fault ? "stroke-hmi-alarm" : "stroke-hmi-line-strong")}
          strokeWidth={fault ? FAULT_STROKE : STROKE}
          strokeDasharray={unavailable(feedback) ? "3 2" : undefined}
        />
        <g
          className={cn(running && "hmi-spin")}
          style={running ? { transformBox: "view-box", transformOrigin: `${c.x}px ${c.y}px` } : undefined}
        >
          {[0, 120, 240].map((a) => (
            <path
              key={a}
              d={blade}
              transform={`rotate(${a} ${c.x} ${c.y})`}
              className={running ? "fill-hmi-ink stroke-hmi-ink" : "fill-hmi-surface stroke-hmi-line-strong"}
              strokeWidth={1.2}
              strokeLinejoin="round"
            />
          ))}
        </g>
        <circle cx={c.x} cy={c.y} r={Math.max(1.8, r * 0.13)} className={running ? "fill-hmi-ink-foreground stroke-hmi-ink" : "fill-hmi-surface stroke-hmi-line-strong"} strokeWidth={1.2} />
        {fault && <AlarmBadge x={c.x + r * 0.6} y={Math.max(0, c.y - r - 4)} />}
      </svg>
      <Tag text={label(props)} />
    </div>
  )
}

/** Belt conveyor in side view: two pulleys and a belt. While running the
 *  pulleys fill with ink and the cleats travel; `reverse` flips travel. */
function Conveyor({ w, h, live, props, feedback }: FeedbackSymProps) {
  const running = feedback === "on"
  const fault = alarmActive(live["fault"])
  const reverse = props["reverse"] === true
  const lbl = label(props)
  const beltH = Math.max(12, Math.min(h - (lbl ? TAG_H : 0), 28))
  const pulley = beltH - 8
  const cleats = `repeating-linear-gradient(90deg, var(--hmi-line) 0 1.5px, transparent 1.5px 18px)`
  return (
    <div className="flex h-full w-full flex-col items-center justify-center" style={{ width: w }}>
      <div className="relative w-full" style={{ height: beltH }}>
        <div
          className={cn(
            "absolute inset-0 overflow-hidden rounded-full border bg-hmi-surface",
            fault ? "border-[2px] border-hmi-alarm" : "border-[1.5px] border-hmi-line-strong",
            unavailable(feedback) && "border-dashed",
          )}
        >
          <div
            className={cn("absolute top-[3px] h-[4px]", running && (reverse ? "hmi-flow-rev" : "hmi-flow"))}
            style={{ background: cleats, backgroundSize: "18px 100%", left: pulley + 6, right: pulley + 6 }}
          />
          <div
            className="absolute inset-x-0 top-1/2 h-px -translate-y-1/2 bg-hmi-faint"
            style={{ left: pulley + 6, right: pulley + 6 }}
          />
        </div>
        {[0, 1].map((side) => (
          <div
            key={side}
            className={cn(
              "absolute top-1/2 -translate-y-1/2 rounded-full border-[1.5px]",
              running ? "border-hmi-ink bg-hmi-ink" : "border-hmi-line-strong bg-hmi-surface",
            )}
            style={{ width: pulley, height: pulley, [side ? "right" : "left"]: 4 }}
          >
            <div className={cn("absolute left-1/2 top-1/2 size-[3px] -translate-x-1/2 -translate-y-1/2 rounded-full", running ? "bg-hmi-ink-foreground" : "bg-hmi-line-strong")} />
          </div>
        ))}
        {fault && <AlarmBadgeBox className="absolute -right-1 -top-2" />}
      </div>
      <Tag text={lbl} />
    </div>
  )
}

/** Process line. A neutral line; bind `flow` and nonzero travel streaks
 *  move along it (the sign sets the direction). A `color` bind/prop
 *  tints the line for product identity. */
function Pipe({ w, h, live, props, liveColor }: SymProps) {
  const vertical = str(props, "orientation") === "v"
  const flow = live["flow"] ?? 0
  const tinted = liveColor != null || str(props, "color") != null
  const moving = flow !== 0
  const color = tinted
    ? accent(liveColor, props, "muted")
    : moving
      ? "var(--hmi-process-line)"
      : "var(--hmi-line)"
  const thickness = Math.max(4, Math.min(10, vertical ? w : h))
  const len = Math.max(8, vertical ? h : w)
  const cx = w / 2
  const cy = h / 2
  const path = vertical ? `M${cx} 0 L${cx} ${len}` : `M0 ${cy} L${len} ${cy}`
  return (
    <svg width={w} height={h} viewBox={`0 0 ${w} ${h}`} className="block overflow-visible">
      {/* Subtle outer pipe casing wall */}
      <path
        d={path}
        className="fill-none stroke-hmi-line-strong/40"
        strokeWidth={thickness + 2}
        strokeLinecap="round"
      />
      {/* Main process line */}
      <path
        d={path}
        fill="none"
        style={{ stroke: color }}
        strokeWidth={thickness}
        strokeLinecap="round"
      />
      {/* Animated travel streaks when flowing */}
      {moving && (
        <path
          d={path}
          className="fill-none stroke-hmi-surface/85 ia2-flow-dash"
          style={flow < 0 ? { animationDirection: "reverse" } : undefined}
          strokeWidth={Math.max(1.5, thickness * 0.38)}
          strokeLinecap="round"
        />
      )}
    </svg>
  )
}

// ---- analog displays ------------------------------------------------

/** Radial gauge — supports `min`/`max`, optional `lo`/`hi` normal band arc,
 *  and optional `bind.sp` setpoint tick. */
function Gauge({ w, h, live, props }: SymProps) {
  const raw = live["value"]
  const sp = live["sp"]
  const min = num(props, "min", 0)
  const max = num(props, "max", 100)
  const span = max - min || 1
  const lo = num(props, "lo", NaN)
  const hi = num(props, "hi", NaN)
  const frac = raw == null ? 0 : Math.max(0, Math.min(1, (raw - min) / span))
  const { gw, gh, s } = glyphBox(w, h, props)
  const cx = gw / 2, cy = gh / 2 + s * 0.04
  const r = s / 2 - 6
  const start = Math.PI * (5 / 6), sweep = Math.PI * (4 / 3)
  const pt = (a: number, rr = r) => ({ x: cx + rr * Math.cos(a), y: cy + rr * Math.sin(a) })
  const arc = (a0: number, a1: number, rr = r) => {
    const p0 = pt(a0, rr), p1 = pt(a1, rr)
    return `M${p0.x} ${p0.y} A${rr} ${rr} 0 ${a1 - a0 > Math.PI ? 1 : 0} 1 ${p1.x} ${p1.y}`
  }
  const end = start + sweep * frac
  const banded = Number.isFinite(lo) && Number.isFinite(hi) && hi > lo
  const inBand = raw == null || !banded ? true : raw >= lo && raw <= hi
  const unit = str(props, "unit")
  return (
    <div className="flex h-full w-full flex-col items-center">
      <svg width={gw} height={gh} viewBox={`0 0 ${gw} ${gh}`}>
        <path d={arc(start, start + sweep)} className="fill-none stroke-hmi-faint" strokeWidth={5} strokeLinecap="round" />
        {banded && (
          <path
            d={arc(
              start + sweep * Math.max(0, Math.min(1, (lo - min) / span)),
              start + sweep * Math.max(0, Math.min(1, (hi - min) / span)),
            )}
            className="fill-none stroke-hmi-band"
            strokeWidth={5}
          />
        )}
        {[0, 0.5, 1].map((f) => {
          const a = start + sweep * f
          const p0 = pt(a, r + 4.5), p1 = pt(a, r + 7.5)
          return <line key={f} x1={p0.x} y1={p0.y} x2={p1.x} y2={p1.y} className="stroke-hmi-line" strokeWidth={1} />
        })}
        {raw != null && frac > 0 && (
          <path
            d={arc(start, end)}
            className={cn("fill-none", inBand ? "stroke-hmi-ink" : "stroke-hmi-alarm")}
            strokeWidth={5}
            strokeLinecap="round"
          />
        )}
        {sp != null && (() => {
          const a = start + sweep * Math.max(0, Math.min(1, (sp - min) / span))
          const p0 = pt(a, r - 4), p1 = pt(a, r + 5)
          return <line x1={p0.x} y1={p0.y} x2={p1.x} y2={p1.y} className="stroke-hmi-setpoint" strokeWidth={2} strokeLinecap="round" />
        })()}
        <text
          x={cx}
          y={cy + 5}
          textAnchor="middle"
          className={cn("font-mono text-[15px] font-medium tabular-nums", inBand ? "fill-foreground" : "fill-hmi-alarm")}
        >
          {raw == null ? "—" : min === 0 && max === 100 && (!unit || unit === "%") ? Math.round(raw) : fmt(raw)}
        </text>
        {unit && (
          <text x={cx} y={cy + 18} textAnchor="middle" className="fill-hmi-text-muted font-mono text-[10px]">
            {unit}
          </text>
        )}
      </svg>
      <Tag text={label(props)} />
    </div>
  )
}

/** Preserve the authored instrument's limits when projecting it into a row.
 * Only the original vertical gauge has a default range. */
export function analogScale(props: Record<string, unknown> | undefined, value: number | null | undefined) {
  const vertical = props !== undefined && props.orientation !== "h"
  const min = num(props ?? {}, "min", vertical ? 0 : NaN)
  const max = num(props ?? {}, "max", vertical ? 100 : NaN)
  const lo = num(props ?? {}, "lo", NaN)
  const hi = num(props ?? {}, "hi", NaN)
  const scaled = Number.isFinite(max - min) && max > min
  const banded = vertical ? Number.isFinite(lo) && Number.isFinite(hi) : scaled && lo < hi
  const alarm = banded && value != null && (value < lo || value > hi)
  const position = (v: number) => `${Math.max(0, Math.min(100, 100 * ((v - min) / (max - min))))}%`
  return { min, max, lo, hi, scaled, banded, alarm, position }
}

/** A compact PV/SP readout. Without a declared scale the values stand
 * alone, so a missing engineering range cannot look like a 0–100 sensor. */
function HorizontalAnalog({ live, props }: SymProps) {
  const value = live.value
  const sp = live.sp
  const unit = str(props, "unit")
  const { min, max, lo, hi, scaled, banded, alarm, position } = analogScale(props, value)
  return (
    <div className="flex h-full min-w-0 flex-col justify-center gap-1 overflow-hidden">
      <div className="flex items-baseline justify-between gap-2">
        <span title={label(props) ?? undefined} className="truncate text-[13px] font-medium">{label(props)}</span>
        {sp !== undefined && (
          <span className="shrink-0 font-mono text-[13px] font-medium tabular-nums text-hmi-setpoint">
            <span className="text-[10px]">SP </span>{sp == null ? "—" : fmt(sp)}
          </span>
        )}
      </div>
      <div className="flex items-center gap-3">
        <span className={cn("flex min-w-0 items-baseline gap-1 font-mono text-[22px] font-medium leading-7 tabular-nums", alarm && "text-hmi-alarm")}>
          {alarm && <AlarmBadgeBox />}
          {value == null ? "—" : fmt(value)}
          {unit && <span className="text-[12px] text-hmi-text-muted">{unit}</span>}
        </span>
        {scaled && (
          <div className="min-w-12 flex-1 px-1 pt-3">
            <div className="relative h-[6px] rounded-full bg-hmi-faint">
              {banded && <div className="absolute inset-y-0 bg-hmi-band" style={{left:position(lo),right:`calc(100% - ${position(hi)})`}} />}
              {value != null && <div className={cn("absolute inset-y-0 rounded-full", alarm ? "bg-hmi-alarm" : "bg-hmi-process-line")} style={{width:position(value)}} />}
              {sp != null && <div className="absolute -top-[5px] h-4 w-[2px] -translate-x-1/2 bg-hmi-setpoint" style={{left:position(sp)}} />}
            </div>
            <div className="mt-1 flex justify-between font-mono text-[10px] leading-3 tabular-nums text-hmi-text-muted"><span>{fmt(min)}</span><span>{fmt(max)}</span></div>
          </div>
        )}
      </div>
    </div>
  )
}

/** Moving analog indicator — the ISA-101 / High Performance HMI analog
 *  display: a vertical scale with the normal operating band, a pointer
 *  with its reading, and a hollow setpoint marker. Leaving the band turns
 *  pointer and reading to the alarm colour and adds the alarm badge —
 *  nothing flashes. */
function Analog({ w, h, live, props }: SymProps) {
  const { min, max, lo, hi, banded, alarm } = analogScale(props, live.value)
  const span = max - min || 1
  const unit = str(props, "unit") ?? ""
  const lbl = label(props)
  const svgH = Math.max(40, h - (lbl ? TAG_H : 0))
  const top = 10
  const bottom = svgH - 10
  const railX = Math.min(30, Math.max(22, w * 0.3))
  const railW = 8
  const yFor = (v: number) => bottom - ((Math.max(min, Math.min(max, v)) - min) / span) * (bottom - top)
  const v = live["value"]
  const sp = live["sp"]
  const inBand = !alarm
  return (
    <div className="flex h-full w-full flex-col items-center">
      <svg width={w} height={svgH} viewBox={`0 0 ${w} ${svgH}`} className="overflow-visible">
        <text x={railX - railW / 2 - 4} y={top + 3} textAnchor="end" className="fill-hmi-text-muted font-mono text-[9px] tabular-nums">{fmt(max)}</text>
        <text x={railX - railW / 2 - 4} y={bottom + 3} textAnchor="end" className="fill-hmi-text-muted font-mono text-[9px] tabular-nums">{fmt(min)}</text>
        <rect x={railX - railW / 2} y={top} width={railW} height={bottom - top} rx={railW / 2} className="fill-hmi-faint" />
        {banded && (
          <rect
            x={railX - railW / 2}
            y={yFor(hi)}
            width={railW}
            height={Math.max(0, yFor(lo) - yFor(hi))}
            rx={1.5}
            className="fill-hmi-band"
          />
        )}
        {sp != null && (
          <g className="hmi-ease-transform" transform={`translate(0 ${yFor(sp)})`}>
            <line x1={railX - railW / 2 - 1} y1={0} x2={railX + railW / 2 + 1} y2={0} className="stroke-hmi-setpoint" strokeWidth={1.5} />
            <path
              d={`M${railX - railW / 2 - 10} -4.5 L${railX - railW / 2 - 3} 0 L${railX - railW / 2 - 10} 4.5 Z`}
              className="fill-hmi-surface stroke-hmi-setpoint"
              strokeWidth={1.5}
              strokeLinejoin="round"
            />
          </g>
        )}
        {v != null ? (
          <g className="hmi-ease-transform" transform={`translate(0 ${yFor(v)})`}>
            <path
              d={`M${railX + railW / 2 + 2} 0 L${railX + railW / 2 + 10} -5.5 L${railX + railW / 2 + 10} 5.5 Z`}
              className={inBand ? "fill-hmi-ink" : "fill-hmi-alarm"}
              strokeLinejoin="round"
            />
            <text
              x={railX + railW / 2 + 14}
              y={4.5}
              className={cn("font-mono text-[13px] font-medium tabular-nums", inBand ? "fill-foreground" : "fill-hmi-alarm")}
            >
              {fmt(v)}
              {unit && <tspan className="fill-hmi-text-muted text-[10px] font-normal" dx={2}>{unit}</tspan>}
            </text>
            {!inBand && <AlarmBadge x={railX + railW / 2 + 14} y={-21} size={12} />}
          </g>
        ) : (
          <text x={railX + railW / 2 + 14} y={(top + bottom) / 2 + 4} className="fill-hmi-text-muted font-mono text-[13px]">
            —
          </text>
        )}
      </svg>
      <Tag text={lbl} />
    </div>
  )
}

/** Linear fill bar, horizontal or vertical: a gray track, the product
 *  tone (or a `color` bind/prop) as the fill, the reading in mono. */
function Bar({ w, h, live, props, liveColor }: SymProps) {
  const min = num(props, "min", 0)
  const max = num(props, "max", 100)
  const span = max - min || 1
  const vertical = str(props, "orientation") === "v"
  const v = live["value"]
  const frac = v == null ? 0 : Math.max(0, Math.min(1, (v - min) / span))
  const tinted = liveColor != null || str(props, "color") != null
  const fill = tinted ? accent(liveColor, props, "info") : "var(--hmi-process-line)"
  const unit = str(props, "unit") ?? ""
  const lbl = label(props)
  const reading = (
    <span className="font-mono text-[12px] font-medium tabular-nums text-foreground">
      {v == null ? "—" : fmt(v)}
      {v != null && unit && <span className="ml-0.5 text-[10px] font-normal text-hmi-text-muted">{unit}</span>}
    </span>
  )
  if (vertical) {
    const trackH = Math.max(16, h - (lbl ? TAG_H : 0) - 22)
    return (
      <div className="flex h-full w-full flex-col items-center" style={{ width: w }}>
        <div className="flex h-[18px] items-end">{reading}</div>
        <div className="relative mt-1 w-[12px] overflow-hidden rounded-[3px] bg-hmi-faint" style={{ height: trackH }}>
          <div
            className="hmi-ease-size absolute inset-x-0 bottom-0"
            style={{ height: `${frac * 100}%`, background: fill }}
          />
          {[0.25, 0.5, 0.75].map((q) => (
            <div key={q} className="absolute inset-x-0 h-px bg-hmi-surface/80" style={{ bottom: `${q * 100}%` }} />
          ))}
        </div>
        <Tag text={lbl} />
      </div>
    )
  }
  return (
    <div className="flex h-full w-full flex-col justify-center gap-1.5">
      <div className="flex min-w-0 items-baseline justify-between gap-2">
        <span className="truncate font-sans text-[11px] text-hmi-text-muted">{lbl ?? ""}</span>
        {reading}
      </div>
      <div className="relative h-[8px] w-full overflow-hidden rounded-[3px] bg-hmi-faint">
        <div className="hmi-ease-size absolute inset-y-0 left-0" style={{ width: `${frac * 100}%`, background: fill }} />
        {[0.25, 0.5, 0.75].map((q) => (
          <div key={q} className="absolute inset-y-0 w-px bg-hmi-surface/80" style={{ left: `${q * 100}%` }} />
        ))}
      </div>
    </div>
  )
}

/** Headline numeric readout on a quiet plate: a tracked caption, large
 *  mono figures, a muted unit. Bind `color` (with a map) to state-colour
 *  the figures. */
function Led({ w, h, live, props, liveColor }: SymProps) {
  const v = live["value"]
  const unit = str(props, "unit") ?? ""
  const lbl = label(props)
  const color = liveColor ?? str(props, "color")
  const size = Math.max(16, Math.min(30, h * 0.4, w / 6))
  return (
    <div className="flex h-full w-full flex-col justify-center overflow-hidden rounded-[6px] border border-hmi-faint bg-hmi-surface px-3.5 py-2">
      {lbl && (
        <div className="truncate font-sans text-[10px] font-medium uppercase tracking-[0.08em] text-hmi-text-muted">
          {lbl}
        </div>
      )}
      <div className="flex items-baseline gap-1.5">
        <span
          className="font-mono font-semibold leading-tight tracking-[-0.01em] tabular-nums"
          style={{ fontSize: size, color: color ? cssColor(color) : "var(--foreground)" }}
        >
          {v == null ? "—" : fmt(v)}
        </span>
        {unit && <span className="font-mono text-[11px] text-hmi-text-muted">{unit}</span>}
      </div>
    </div>
  )
}

/** Inline mini-trend: the recent history of one bound variable with a
 *  quiet baseline and the latest sample marked. */
function Sparkline({
  w,
  h,
  live,
  props,
  history,
}: SymProps & { history: (number | null)[] }) {
  const lbl = label(props)
  const svgH = Math.max(12, h - (lbl ? 16 : 0))
  const segments = sampleSegments(history)
  let lo = Infinity
  let hi = -Infinity
  for (const run of segments) {
    for (const p of run) {
      if (p.value < lo) lo = p.value
      if (p.value > hi) hi = p.value
    }
  }
  if (!Number.isFinite(lo) || !Number.isFinite(hi)) {
    lo = 0
    hi = 1
  }
  if (hi - lo < 1e-9) {
    lo -= 1
    hi += 1
  }
  const step = w / Math.max(1, history.length - 1)
  const y = (value: number) => svgH - 4 - ((value - lo) / (hi - lo)) * (svgH - 8)
  const d = segments.map(run => run
    .map(({ index, value }, i) => `${i === 0 ? "M" : "L"}${(index * step).toFixed(1)} ${y(value).toFixed(1)}`)
    .join(" ")).join(" ")
  const area = segments
    .filter((run) => run.length >= 2)
    .map((run) => {
      const firstX = (run[0].index * step).toFixed(1)
      const lastX = (run[run.length - 1].index * step).toFixed(1)
      const line = run
        .map(({ index, value }, i) => `${i === 0 ? "M" : "L"}${(index * step).toFixed(1)} ${y(value).toFixed(1)}`)
        .join(" ")
      return `${line} L${lastX} ${(svgH - 1).toFixed(1)} L${firstX} ${(svgH - 1).toFixed(1)} Z`
    })
    .join(" ")
  const lastRun = segments[segments.length - 1]
  const last = lastRun?.[lastRun.length - 1]
  const v = live["value"]
  return (
    <div className="flex h-full w-full flex-col">
      <svg width={w} height={svgH} viewBox={`0 0 ${w} ${svgH}`} className="overflow-visible">
        <line x1={0} y1={svgH - 0.5} x2={w} y2={svgH - 0.5} className="stroke-hmi-faint" strokeWidth={1} />
        {area && <path d={area} className="fill-hmi-process/35" stroke="none" />}
        <path d={d} className="fill-none stroke-hmi-line-strong" strokeWidth={1.6} strokeLinejoin="round" strokeLinecap="round" />
        {last && <circle cx={last.index * step} cy={y(last.value)} r={2.5} className="fill-hmi-ink" />}
      </svg>
      {lbl && (
        <div className="flex h-4 items-baseline justify-between gap-2 pt-0.5">
          <span className="truncate font-sans text-[11px] text-hmi-text-muted">{lbl}</span>
          <span className="font-mono text-[12px] font-medium tabular-nums text-foreground">
            {v == null ? "—" : fmt(v)}
          </span>
        </div>
      )}
    </div>
  )
}

// ---- status & controls ---------------------------------------------

/** Status lamp + label. Off = hollow ring, on = ink dot, alarm = the
 *  alarm badge in place of the lamp (shape and colour both change). */
function Indicator({ live, props, feedback, feedbackBadge, sourceBadge }: FeedbackSymProps) {
  const isOn = feedback === "on"
  const alarm = alarmActive(live["alarm"])
  return (
    <div className="flex h-full w-full items-center gap-2 overflow-hidden">
      {alarm ? (
        <AlarmBadgeBox />
      ) : (
        <svg width={13} height={13} viewBox="0 0 13 13" className="shrink-0" aria-hidden="true">
          <circle
            cx={6.5}
            cy={6.5}
            r={isOn ? 5 : 4.5}
            className={isOn ? "fill-hmi-ink" : "fill-none stroke-hmi-line-strong"}
            strokeWidth={1.5}
            strokeDasharray={unavailable(feedback) ? "2 1" : undefined}
          />
        </svg>
      )}
      <span
        title={label(props) ?? undefined}
        className={cn(
          "min-w-0 flex-1 truncate font-sans text-[13px]",
          alarm ? "font-medium text-hmi-alarm" : isOn ? "text-foreground" : "text-hmi-text-muted",
        )}
      >
        {label(props) ?? "—"}
      </span>
      {props.state_text === true && !unavailable(feedback) && (
        <span className={cn("shrink-0 font-mono text-[11px] font-medium", isOn ? "text-foreground" : "text-hmi-text-muted")}>
          {isOn ? "ON" : "OFF"}
        </span>
      )}
      {feedbackBadge}
      {sourceBadge}
    </div>
  )
}

/** Maintained switch — a STATE toggle, visually distinct from a
 *  momentary button (RFC #33-C1): track and thumb, the state word in
 *  mono. On = ink track. Pair with an `action.tap` toggle; bind `on` to
 *  the state it shows. */
function Switch({ props, feedback, feedbackBadge, sourceBadge }: FeedbackSymProps) {
  const isOn = feedback === "on"
  const known = !unavailable(feedback)
  const onText = str(props, "on_text") ?? "ON"
  const offText = str(props, "off_text") ?? "OFF"
  const lbl = label(props)
  return (
    <div className="flex h-full w-full items-center gap-2.5 overflow-hidden">
      <div
        className={cn(
          "relative h-[20px] w-[36px] shrink-0 rounded-full border transition-colors",
          isOn ? "border-hmi-ink bg-hmi-ink" : "border-hmi-line/60 bg-hmi-faint",
          !known && "border-dashed",
        )}
      >
        {known && <div
          className="absolute top-[1px] size-[16px] rounded-full bg-hmi-surface shadow-[0_1px_2px_rgb(5_11_20/0.25)]"
          style={{ left: isOn ? 17 : 1, transition: "left 0.18s ease" }}
        />}
      </div>
      {known ? (
        <span
          className={cn(
            "font-mono text-[11px] font-medium tracking-[0.04em]",
            isOn ? "text-foreground" : "text-hmi-text-muted",
          )}
        >
          {isOn ? onText : offText}
        </span>
      ) : feedbackBadge}
      {lbl && (
        <span className="ml-auto min-w-0 truncate font-sans text-[12px] text-hmi-text-muted">{lbl}</span>
      )}
      {sourceBadge}
    </div>
  )
}

/** Read-only setpoint chip: an SP tag, the label, the target value. */
function SetpointChip({ live, props }: SymProps) {
  const unit = typeof props["unit"] === "string" ? (props["unit"] as string) : ""
  const v = live["value"]
  return (
    <div className="flex h-full w-full items-center gap-2 overflow-hidden rounded-[4px] border border-hmi-faint bg-hmi-surface pl-1.5 pr-2.5">
      <span className="shrink-0 rounded-[3px] border border-hmi-setpoint/40 px-1 font-mono text-[9px] font-medium leading-[14px] tracking-[0.06em] text-hmi-setpoint">
        SP
      </span>
      <span className="min-w-0 flex-1 truncate font-sans text-[11px] text-hmi-text-muted">
        {label(props) ?? ""}
      </span>
      <span className="font-mono text-[12px] font-medium tabular-nums text-foreground">
        {v == null ? "—" : v}
        {unit && <span className="ml-0.5 text-[10px] font-normal text-hmi-text-muted">{unit}</span>}
      </span>
    </div>
  )
}
