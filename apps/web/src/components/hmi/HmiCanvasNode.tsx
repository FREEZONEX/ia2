import { memo, useId, useRef, useState, type ReactNode } from "react"
import { ChevronRight } from "lucide-react"
import { roundedOrthoPath } from "@/components/editor/sfc/layout"
import { parseCommitText } from "@/lib/hmi-action"
import { canHostAction } from "@/lib/hmi-actions"
import {
  bindingVariable, colorBinding, cssColor, displayBinding, resolveBinding, resolveOn,
  type StateFeedback,
} from "@/lib/hmi-binding"
import { cn } from "@/lib/utils"
import { windowSlice, type TimedSample } from "@/lib/var-history"
import { TrendChart, type TrendSeries } from "@/components/charts/TrendChart"
import type { HmiAction } from "@/types/generated/HmiAction"
import type { HmiNode } from "@/types/generated/HmiNode"
import type { VarSnapshot } from "@/types/generated/VarSnapshot"
import { AlarmBar, AlarmList } from "./HmiAlarmNodes"
import { nodeWrites, type RequestHmiAction } from "./HmiCanvasActions"
import type { CanvasMode } from "./canvas-viewport"
import { HmiFeedbackNotice, HmiStaleSources, resolveNodeFeedback } from "./hmi-node-feedback"
import { useHmiHost, type HmiHost } from "./host"
import { diagramOnly } from "./operator-layout"
import { OperationPanel } from "./OperationPanel"
import { HmiSymbol, type SymbolLive } from "./symbols"
import type { SpawnAnimations } from "./use-hmi-document"
import { SPARKLINE_WINDOW_S } from "./use-hmi-history"

// Memoized per-node renderer: prevents unchanged nodes from re-rendering
// unnecessarily during drags, selections, or hover interactions.
export const HmiCanvasNode = memo(function HmiCanvasNode({
  node,
  snapshot,
  snapshotFresh,
  spawn,
  selected,
  mode,
  controlsView,
  dragPos,
  history,
  onPointerDown,
  onAction,
}: {
  node: HmiNode
  snapshot: VarSnapshot | null
  snapshotFresh: boolean
  spawn: SpawnAnimations
  selected: string | null
  mode: CanvasMode
  controlsView: boolean
  dragPos: { id: string; x: number; y: number } | null
  history: Map<string, TimedSample[]>
  onPointerDown: (n: HmiNode, e: React.PointerEvent) => void
  onAction: RequestHmiAction
}) {
  const host = useHmiHost()
  const feedbackId = useId()
  const pos =
    dragPos && dragPos.id === node.id
      ? { x: dragPos.x, y: dragPos.y }
      : { x: node.x, y: node.y }
  const spawning = spawn.has(node.id)
  // Only control-surface node types fire gestures (mirrors validate_hmi's
  // action-host rule) — a tap on a text label must never reach the plant.
  const navigation: HmiAction | undefined = node.type === "nav" && node.target
    ? { kind: "nav", target: node.target } : undefined
  const tapAction = canHostAction(node.type) ? node.action.tap ?? navigation : undefined

  // `visible` bind: 0 hides the element in Operate; Arrange keeps it
  // ghosted so it can still be selected and edited.
  const visBind = node.bind["visible"]
  const hidden =
    visBind !== undefined && (resolveBinding(snapshot, visBind) ?? 1) === 0
  if (hidden && mode === "operate") return null

  const { state: feedback, sources: staleInputs } = resolveNodeFeedback(node, snapshot, snapshotFresh)
  const hasNotice = feedback === "unknown" || feedback === "stale"
  const rowSymbol = node.type === "symbol" && (node.symbol === "indicator" || node.symbol === "switch")
  const inlineFeedback = !controlsView && rowSymbol
  const inlineSource = !controlsView && (inlineFeedback || node.type === "value" || node.type === "input")
  const combined = inlineFeedback && feedback === "stale" && staleInputs.length > 0
  const sourceId = `${feedbackId}-sources`
  const sourceBadge = staleInputs.length > 0 ? (
    <HmiStaleSources id={sourceId} sources={staleInputs} includesFeedback={combined}
      placement={inlineSource ? "inline" : controlsView ? "controls" : "canvas"} />
  ) : null
  const feedbackBadge = combined ? sourceBadge : (
    <HmiFeedbackNotice id={feedbackId} state={feedback} compact={!controlsView && (node.w || 48) < 80}
      anchored={!inlineFeedback && (!controlsView || node.type === "button")} />
  )
  const feedbackDescription = [
    hasNotice && !combined ? feedbackId : undefined, sourceBadge ? sourceId : undefined,
  ].filter(Boolean).join(" ") || undefined
  // Movement represents a live signal. Keep the pipe geometry on a
  // stalled stream, but never keep travelling streaks alive from an old bit.
  const body = renderKind(node, snapshot, history, onAction, host, mode, {
    fresh: snapshotFresh,
    compactSymbol: controlsView && !rowSymbol,
    state: feedback,
    description: feedbackDescription,
    notice: inlineFeedback ? feedbackBadge : undefined,
    sources: inlineSource && !combined ? sourceBadge : undefined,
  })

  // In Operate mode a tap-actionable node IS a control: give it a real
  // role and a keyboard path (Enter/Space through the same gated
  // handler as the click). Button nodes already render a native
  // <button> inside, so the wrapper stays inert for them.
  const fireTap = () => {
    if (mode !== "operate" || !tapAction) return
    const enBind = node.bind["enable"]
    if (enBind !== undefined && !resolveOn(snapshot, enBind)) return
    onAction(node.id, tapAction)
  }
  const keyboardActionable =
    mode === "operate" && tapAction && node.type !== "button"

  return (
    <div
      data-hmi-id={node.id}
      data-hmi-type={node.type}
      data-hmi-row={rowSymbol || undefined}
      data-hmi-geometry={diagramOnly(node) || undefined}
      data-hmi-style={node.type === "text" ? node.style : undefined}
      data-hmi-feedback={feedback}
      aria-label={keyboardActionable && node.type === "symbol" ? String(node.props.label ?? node.id) : undefined}
      aria-describedby={keyboardActionable ? feedbackDescription : undefined}
      data-stale-input={staleInputs.length > 0 ? "true" : undefined}
      role={keyboardActionable ? "button" : undefined}
      tabIndex={keyboardActionable ? 0 : undefined}
      onKeyDown={
        keyboardActionable
          ? (e) => {
              if (e.target === e.currentTarget && (e.key === "Enter" || e.key === " ")) {
                e.preventDefault()
                fireTap()
              }
            }
          : undefined
      }
      className={cn(
        !controlsView && "absolute",
        !controlsView && spawning && "hmi-spawn",
        mode === "arrange" && "cursor-grab active:cursor-grabbing",
        mode === "operate" && tapAction && "cursor-pointer",
        selected === node.id &&
          "outline outline-1 outline-offset-2 outline-ring",
      )}
      style={controlsView ? undefined : {
        left: pos.x,
        top: pos.y,
        width: node.w > 0 ? node.w : undefined,
        height: node.h > 0 ? node.h : undefined,
        opacity: hidden ? 0.35 : undefined,
      }}
      onPointerDown={(e) => {
        e.stopPropagation()
        onPointerDown(node, e)
      }}
      onClick={(e) => {
        e.stopPropagation()
        // `bind.enable` gates the gesture itself, not just the visual —
        // a click on the wrapper around a disabled control must not
        // reach the plant either (fireTap applies the same gate).
        fireTap()
      }}
    >
      {body}
      {controlsView && node.type === "symbol" && !rowSymbol && tapAction && <span className="text-sm">{String(node.props.label ?? node.id)}</span>}
      {!inlineFeedback && feedbackBadge}
      {!inlineSource && sourceBadge}
      {node.type === "group" &&
        node.children.map((c) => (
          <HmiCanvasNode
            key={c.id}
            node={c}
            snapshot={snapshot}
            snapshotFresh={snapshotFresh}
            spawn={spawn}
            selected={selected}
            mode={mode}
            controlsView={controlsView}
            dragPos={dragPos}
            history={history}
            onPointerDown={onPointerDown}
            onAction={onAction}
          />
        ))}
    </div>
  )
})

function renderKind(
  node: HmiNode,
  snapshot: VarSnapshot | null,
  history: Map<string, TimedSample[]>,
  onAction: RequestHmiAction,
  host: HmiHost,
  mode: CanvasMode,
  feedback: {
    fresh: boolean
    compactSymbol: boolean
    state: StateFeedback | undefined
    description: string | undefined
    notice: ReactNode
    sources: ReactNode
  },
) {
  switch (node.type) {
    case "group":
      return null
    case "operation":
      return mode === "arrange"
        ? <div className="size-full rounded-md border border-dashed p-4 text-sm">Operation · {node.group}</div>
        : <OperationPanel key={node.group} group={node.group} transport={host.operationFetch} blocked={host.writesBlocked} />
    case "text": {
      const cls =
        node.style === "title"
          ? "font-heading text-[16px] font-semibold tracking-[-0.01em] text-foreground"
          : node.style === "section"
            ? "text-[11px] font-medium uppercase tracking-[0.08em] text-hmi-text-muted"
            : node.style === "caption"
              ? "text-[11px] text-hmi-text-muted"
              : "text-[12px] text-foreground"
      // Live text (a mapped state label) wins over the static string;
      // a live color (map output) wins over the prop color.
      const textBind = node.bind["text"]
      const liveText =
        textBind !== undefined ? displayBinding(snapshot, textBind) : null
      const colorB = node.bind["color"]
      const liveColor =
        colorB !== undefined ? colorBinding(snapshot, colorB) : null
      const p = node.props
      const color = liveColor ?? (typeof p["color"] === "string" ? (p["color"] as string) : null)
      const style: React.CSSProperties = {}
      if (color) style.color = cssColor(color)
      if (typeof p["size"] === "number") style.fontSize = p["size"] as number
      if (typeof p["align"] === "string")
        style.textAlign = p["align"] as React.CSSProperties["textAlign"]
      if (typeof p["weight"] === "number" || typeof p["weight"] === "string")
        style.fontWeight = p["weight"] as React.CSSProperties["fontWeight"]
      return (
        <div className={cn("truncate", cls)} style={style}>
          {liveText ?? node.text}
        </div>
      )
    }
    case "value": {
      const b = node.bind["value"]
      const display = b !== undefined ? displayBinding(snapshot, b) : null
      const colorB = node.bind["color"]
      const liveColor =
        colorB !== undefined ? colorBinding(snapshot, colorB) : null
      return (
        <div className="flex h-full w-full items-center justify-between gap-3 overflow-hidden border-b border-hmi-faint">
          {node.label && (
            <span className="truncate text-[12px] text-hmi-text-muted">
              {node.label}
            </span>
          )}
          <span
            className="ml-auto shrink-0 whitespace-nowrap font-mono text-[13px] font-medium tabular-nums text-foreground"
            style={liveColor ? { color: cssColor(liveColor) } : undefined}
          >
            {display ?? "—"}
            {node.unit && (
              <span className="ml-1 text-[10px] font-normal text-hmi-text-muted">
                {node.unit}
              </span>
            )}
          </span>
          {feedback.sources}
        </div>
      )
    }
    case "symbol": {
      const live: SymbolLive = {}
      for (const [k, b] of Object.entries(node.bind)) {
        live[k] = b === undefined || (k === "flow" && !feedback.fresh) ? null : resolveBinding(snapshot, b)
      }
      const colorB = node.bind["color"]
      const liveColor =
        colorB !== undefined ? colorBinding(snapshot, colorB) : null
      const valueBind = node.bind["value"]
      const sparkline =
        node.symbol === "sparkline" && valueBind !== undefined
          ? windowSlice(
              history.get(bindingVariable(valueBind)) ?? [],
              SPARKLINE_WINDOW_S,
            ).map((p) => p.v)
          : undefined
      const compact = feedback.compactSymbol
      return (
        <HmiSymbol
          symbol={node.symbol}
          w={compact ? 52 : (node.w || 48)}
          h={compact ? 52 : (node.h || 48)}
          live={live}
          props={compact ? { ...node.props, label: null } : node.props}
          feedback={feedback.state}
          feedbackBadge={feedback.notice}
          sourceBadge={feedback.sources}
          liveColor={liveColor}
          history={sparkline}
        />
      )
    }
    case "trend": {
      const series: TrendSeries[] = node.series.map((s, i) => {
        const buf = windowSlice(
          history.get(s.variable) ?? [],
          node.window_s,
        )
        return {
          name: s.label ?? s.variable,
          points: buf.map((p) => ({ t: p.t, v: p.v, lo: p.lo, hi: p.hi })),
          color: TREND_COLORS[i % TREND_COLORS.length],
          binary: false,
        }
      })
      return (
        <div className="h-full w-full rounded-[10px] border border-hmi-faint bg-hmi-surface p-2">
          <TrendChart
            key={node.shared_scale ? "shared" : "separate"}
            initiallyShared={node.shared_scale}
            series={series}
            fit
            windowS={node.window_s}
          />
        </div>
      )
    }
    case "alarmbar":
      return <AlarmBar host={host} />
    case "alarmlist":
      return host.alarmSummaryOnly ? <AlarmBar host={host} summary /> : (
        <AlarmList host={host} maxRows={node.max_rows} operate={mode === "operate"} />
      )
    case "button": {
      // Optional state feedback: with `bind.on` the button lights while
      // the bound value is truthy (the indicator's lit treatment), so a
      // toggle shows the state it controls. `bind.enable` gates the
      // control: 0 (or no live data — same refusal posture as the write
      // resolver) renders it disabled, the context-dependent-controls
      // lever from RFC #33-C4.
      const lit = feedback.state === "on"
      const enBind = node.bind["enable"]
      const disabled =
        (enBind !== undefined && !resolveOn(snapshot, enBind)) ||
        (host.writesBlocked != null && nodeWrites(node))
      return (
        <button
          type="button"
          disabled={disabled}
          aria-describedby={feedback.description}
          className={cn(
            "h-full w-full rounded-[4px] border px-3 text-[12px] font-medium tracking-[0.02em] transition-colors",
            "focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-ring",
            lit
              ? "border-hmi-ink bg-hmi-ink text-hmi-ink-foreground hover:bg-hmi-ink/90"
              : "border-hmi-line/60 bg-hmi-surface text-foreground hover:border-hmi-line-strong active:bg-hmi-faint",
            disabled && "cursor-not-allowed opacity-40 hover:border-hmi-line/60",
          )}
        >
          {node.label}
        </button>
      )
    }
    case "input":
      return <InputNode key={JSON.stringify(node.action.commit)} node={node} snapshot={snapshot} onAction={onAction}
        sourceBadge={feedback.sources} feedbackDescription={feedback.description} />
    case "nav":
      return (
        <div className="flex h-full w-full items-center justify-between gap-2 rounded-[4px] border border-hmi-line/60 bg-hmi-surface pl-3 pr-2 text-[12px] font-medium text-foreground transition-colors hover:border-hmi-line-strong">
          <span className="truncate">{node.label}</span>
          <ChevronRight aria-hidden="true" className="size-3.5 shrink-0 text-hmi-text-muted" />
        </div>
      )
    case "shape": {
      // Style: props give the static look, `fill`/`stroke` binds (map
      // outputs) override it live — free-form P&ID pieces that carry
      // state color without a dedicated symbol.
      const p = node.props
      const fillB = node.bind["fill"]
      const strokeB = node.bind["stroke"]
      const liveFill = fillB !== undefined ? colorBinding(snapshot, fillB) : null
      const liveStroke =
        strokeB !== undefined ? colorBinding(snapshot, strokeB) : null
      const fill =
        liveFill ?? (typeof p["fill"] === "string" ? (p["fill"] as string) : null)
      const stroke =
        liveStroke ??
        (typeof p["stroke"] === "string" ? (p["stroke"] as string) : null)
      const strokeW =
        typeof p["stroke_width"] === "number" ? (p["stroke_width"] as number) : null
      const dash = typeof p["dash"] === "string" ? (p["dash"] as string) : null

      if (node.shape === "rect" || node.shape === "ellipse") {
        const rx = typeof p["rx"] === "number" ? (p["rx"] as number) : 4
        return (
          <div
            className={cn(
              "h-full w-full border",
              !stroke && "border-hmi-line",
            )}
            style={{
              borderRadius: node.shape === "ellipse" ? "50%" : rx,
              background: fill ? cssColor(fill) : undefined,
              borderColor: stroke ? cssColor(stroke) : undefined,
              borderWidth: strokeW ?? undefined,
              borderStyle: dash ? "dashed" : undefined,
            }}
          />
        )
      }
      // line / polyline: supports optional rounded corners (`radius`/`rx`),
      // double-wall pipe casing (`casing`), end arrowhead (`arrow`), and
      // live animated flow streaks (`bind.flow`).
      const pts =
        node.points.length >= 2
          ? node.points
          : ([[0, 0], [node.w || 100, node.h || 0]] as [number, number][])
      const bendRadius =
        typeof p["radius"] === "number"
          ? (p["radius"] as number)
          : typeof p["rx"] === "number"
            ? (p["rx"] as number)
            : 0
      const path =
        bendRadius > 0 && pts.length > 2
          ? roundedOrthoPath(
              pts.map(([x, y]) => ({ x, y })),
              bendRadius,
            )
          : pts.map(([x, y], i) => `${i === 0 ? "M" : "L"}${x} ${y}`).join(" ")
      const flowB = node.bind["flow"]
      const flowVal = feedback.fresh && flowB !== undefined ? resolveBinding(snapshot, flowB) : null
      const flowing = flowVal != null && flowVal !== 0
      const casing = p["casing"] === true
      const arrow = p["arrow"] === true
      const sw = strokeW ?? (casing ? 4 : 3)
      const last = pts[pts.length - 1]
      const prev = pts[pts.length - 2]
      const angleDeg =
        arrow && last && prev
          ? (Math.atan2(last[1] - prev[1], last[0] - prev[0]) * 180) / Math.PI
          : 0

      return (
        <svg
          width={node.w || 100}
          height={Math.max(node.h, 8)}
          className="overflow-visible"
        >
          {casing && (
            <path
              d={path}
              className="fill-none stroke-hmi-line-strong/45"
              strokeWidth={sw + 2.5}
              strokeLinecap="round"
              strokeLinejoin="round"
            />
          )}
          <path
            d={path}
            className={cn(
              "fill-none",
              flowing && !stroke ? "stroke-hmi-process-line" : !stroke && "stroke-hmi-line",
            )}
            style={stroke ? { stroke: cssColor(stroke) } : undefined}
            strokeWidth={sw}
            strokeDasharray={dash ?? undefined}
            strokeLinecap="round"
            strokeLinejoin="round"
          />
          {flowing && (
            <path
              d={path}
              className="fill-none stroke-hmi-surface/85 ia2-flow-dash"
              style={flowVal < 0 ? { animationDirection: "reverse" } : undefined}
              strokeWidth={Math.max(1.5, sw * 0.42)}
              strokeLinecap="round"
              strokeLinejoin="round"
            />
          )}
          {arrow && last && (
            <polygon
              points="0,0 -8,-4 -8,4"
              transform={`translate(${last[0]} ${last[1]}) rotate(${angleDeg})`}
              className={cn(
                flowing && !stroke ? "fill-hmi-process-line" : !stroke && "fill-hmi-line-strong",
              )}
              style={stroke ? { fill: cssColor(stroke) } : undefined}
            />
          )}
        </svg>
      )
    }
  }
}

/** Trend pens: three calm, distinguishable hues that never collide with
 *  the alarm / warn colours (ISA-101). */
const TREND_COLORS = ["var(--hmi-series-1)", "var(--hmi-series-2)", "var(--hmi-series-3)"]

function InputNode({
  node,
  snapshot,
  onAction,
  sourceBadge,
  feedbackDescription,
}: {
  node: Extract<HmiNode, { type: "input" }>
  snapshot: VarSnapshot | null
  onAction: RequestHmiAction
  sourceBadge: ReactNode
  feedbackDescription?: string
}) {
  const host = useHmiHost()
  const [text, setText] = useState("")
  const edit = useRef(0)
  const commit = node.action["commit"]
  const b = node.bind["value"]
  // Display resolution (not resolveBinding): the placeholder echoes the
  // current value, which may legitimately be text (STRING var).
  const current = b !== undefined ? displayBinding(snapshot, b) : null
  const draft = parseCommitText(text)
  function review() {
    if (!commit || disabled || draft === null) return
    // A previous write can finish after another edit, even to the same value.
    const revision = edit.current
    onAction(node.id, commit, draft, () => {
      if (revision === edit.current) setText("")
    })
  }
  const enBind = node.bind["enable"]
  const disabled =
    (enBind !== undefined && !resolveOn(snapshot, enBind)) ||
    (host.writesBlocked != null && nodeWrites(node))
  return (
    <div className="flex h-full w-full items-center gap-1.5 overflow-hidden">
      {node.label && (
        <span className="truncate text-[12px] text-hmi-text-muted">
          {node.label}
        </span>
      )}
      <input
        value={text}
        inputMode={commit?.kind === "set_value" && commit.min != null && commit.min >= 0 ? "decimal" : undefined}
        enterKeyHint="done"
        aria-label={node.label || (b === undefined ? node.id : bindingVariable(b))}
        aria-describedby={feedbackDescription}
        disabled={disabled}
        onChange={(e) => { edit.current++; setText(e.target.value) }}
        onClick={(e) => e.stopPropagation()}
        onPointerDown={(e) => e.stopPropagation()}
        onKeyDown={(e) => {
          if (e.key === "Escape" && text) {
            e.preventDefault()
            e.stopPropagation()
            setText("")
            return
          }
          if (e.key === "Enter" && !e.nativeEvent.isComposing && commit && !disabled) {
            // Number("") is 0, not NaN — an empty field must not commit.
            e.preventDefault()
            review()
          }
        }}
        placeholder={current == null ? "—" : String(current)}
        className={cn(
          "h-full min-w-0 flex-1 rounded-[4px] border border-hmi-line/60 bg-hmi-surface px-2 text-right font-mono text-[12px] tabular-nums text-foreground outline-none transition-colors placeholder:text-hmi-text-muted hover:border-hmi-line-strong focus:border-ring focus:ring-2 focus:ring-ring/25",
          disabled && "cursor-not-allowed opacity-40",
        )}
      />
      {commit && <button type="button" className="hmi-review" disabled={disabled || draft === null}
        onClick={e => { e.stopPropagation(); review() }}>
        Apply
      </button>}
      {node.unit && (
        <span className="font-mono text-[10px] text-hmi-text-muted">
          {node.unit}
        </span>
      )}
      {sourceBadge}
    </div>
  )
}
