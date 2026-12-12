/**
 * Interactive SVG renderer for the IEC 61131-3 SFC directed-graph flowchart.
 *
 * Renders:
 *   - Crisp double-framed initial step, rounded step cards with live active
 *     highlighting and subtle breathing pulse.
 *   - Right-side IEC action cards with qualifier badges (N / S / R) and inline
 *     `+ action` trigger.
 *   - Centered IEC thick horizontal transition bars, priority badges (#1/#2) on
 *     forks, clickable condition pills (with live boolean dot when online), and
 *     staggered left-margin rounded orthogonal return channels with arrowheads.
 */
import { useId, useState } from "react"
import { cn } from "@/lib/utils"
import type { DiagnosticIndex } from "@/components/editor/shared/diagnostics"
import { onlineBool, type OnlineVars } from "@/lib/online-vars"
import {
  ACTION_QUAL_W,
  fitLabel,
  STEP_H,
  TRANS_BAR_H,
  TRANS_BAR_W,
  type SfcLayout,
} from "./layout"

export type SfcSelection =
  | { kind: "step"; name: string }
  | { kind: "action"; step: string; index: number }
  | { kind: "transition"; index: number }
  | null

function qualifierTooltip(q: string): string {
  switch (q) {
    case "N":
      return "N (Non-stored): fires every scan while the step is active"
    case "S":
      return "S (Set): fires once on entry — typically asserts an output"
    case "R":
      return "R (Reset): fires once on entry — typically deasserts an output"
    default:
      return q
  }
}

function qualifierFillClass(q: string): string {
  switch (q) {
    case "S":
      return "fill-highlight/15"
    case "R":
      return "fill-warn/15"
    default:
      return "fill-muted"
  }
}

function qualifierTextClass(q: string): string {
  switch (q) {
    case "S":
      return "fill-highlight"
    case "R":
      return "fill-warn"
    default:
      return "fill-foreground"
  }
}

/** Evaluate simple boolean transition expressions (`var`, `NOT var`, `TRUE`, `FALSE`)
 *  for a subtle live status dot when online. Complex expressions return `null`. */
function evalSimpleCondition(
  cond: string,
  online: OnlineVars | null,
): boolean | null {
  if (!online) return null
  const trimmed = cond.trim()
  if (!trimmed) return null
  const upper = trimmed.toUpperCase()
  if (upper === "TRUE") return true
  if (upper === "FALSE") return false
  const notMatch = /^NOT\s+([A-Za-z_][A-Za-z0-9_.]*)$/i.exec(trimmed)
  if (notMatch) {
    const val = onlineBool(online, notMatch[1])
    return val === null ? null : !val
  }
  if (/^[A-Za-z_][A-Za-z0-9_.]*$/.test(trimmed)) {
    return onlineBool(online, trimmed)
  }
  return null
}

function activation(action: () => void) {
  return {
    tabIndex: 0,
    onClick: action,
    onKeyDown: (event: React.KeyboardEvent<SVGGElement>) => {
      if (event.key === "Enter" || event.key === " ") {
        event.preventDefault()
        action()
      }
    },
  }
}

export function SfcCanvas({
  layout,
  activeStep,
  online,
  selection,
  diagIndex,
  readOnly,
  onSelect,
  onAddAction,
}: {
  layout: SfcLayout
  activeStep: string | null
  online: OnlineVars | null
  selection: SfcSelection
  diagIndex: DiagnosticIndex
  readOnly: boolean
  onSelect: (sel: SfcSelection) => void
  onAddAction: (stepName: string) => void
}) {
  const [hoveredEdge, setHoveredEdge] = useState<number | null>(null)

  const prefix = useId()
  const arrow = (active: boolean) => `url(#${prefix}-${active ? "active" : "default"})`
  const stepFocus = selection?.kind === "step" ? selection.name :
    selection?.kind === "action" ? selection.step : null
  const transitionFocus = layout.edges.find(edge =>
    edge.index === (hoveredEdge ?? (selection?.kind === "transition" ? selection.index : -1)))?.transition
  const inFocus = (name: string) => name === stepFocus ||
    name === transitionFocus?.from || name === transitionFocus?.to

  return (
    <svg
      viewBox={`0 0 ${layout.width} ${layout.height}`}
      width={layout.width}
      height={layout.height}
      className="block select-none [&_[role=button]:focus-visible]:outline-2 [&_[role=button]:focus-visible]:outline-ring"
      aria-label="Sequential function chart"
      onKeyDown={event => { if (event.key === "Escape") onSelect(null) }}
      onMouseDown={(e) => {
        if (e.target === e.currentTarget) onSelect(null)
      }}
    >
      <defs>
        <marker
          id={`${prefix}-default`}
          viewBox="0 0 10 10"
          refX="8.5"
          refY="5"
          markerWidth="6.5"
          markerHeight="6.5"
          orient="auto-start-reverse"
        >
          <path d="M 1 1.5 L 9 5 L 1 8.5 z" className="fill-foreground/75" />
        </marker>
        <marker
          id={`${prefix}-active`}
          viewBox="0 0 10 10"
          refX="8.5"
          refY="5"
          markerWidth="7"
          markerHeight="7"
          orient="auto-start-reverse"
        >
          <path d="M 1 1.5 L 9 5 L 1 8.5 z" className="fill-highlight" />
        </marker>
      </defs>

      {/* Divergence rails (selection fork — horizontal IEC branch rail) */}
      {layout.divergenceRails.map((rail) => {
        const isActive = activeStep === rail.stepName
        return (
          <g key={`div-${rail.stepName}`} pointerEvents="none">
            <line
              x1={rail.stemX}
              y1={rail.stemY1}
              x2={rail.stemX}
              y2={rail.y}
              className={isActive ? "stroke-highlight" : "stroke-foreground/75"}
              strokeWidth={isActive ? 2 : 1.5}
              vectorEffect="non-scaling-stroke"
            />
            <line
              x1={rail.x1}
              y1={rail.y}
              x2={rail.x2}
              y2={rail.y}
              className={isActive ? "stroke-highlight" : "stroke-foreground/75"}
              strokeWidth={isActive ? 2 : 1.5}
              strokeLinecap="round"
              vectorEffect="non-scaling-stroke"
            />
          </g>
        )
      })}

      {/* Convergence rails (selection merge — horizontal rail into target top) */}
      {layout.convergenceRails.map((rail) => {
        const isActive = activeStep === rail.stepName
        return (
          <g key={`conv-${rail.stepName}`} pointerEvents="none">
            <line
              x1={rail.x1}
              y1={rail.y}
              x2={rail.x2}
              y2={rail.y}
              className={isActive ? "stroke-highlight" : "stroke-foreground/75"}
              strokeWidth={isActive ? 2 : 1.5}
              strokeLinecap="round"
              vectorEffect="non-scaling-stroke"
            />
            <line
              x1={rail.stemX}
              y1={rail.y}
              x2={rail.stemX}
              y2={rail.stemY2}
              className={isActive ? "stroke-highlight" : "stroke-foreground/75"}
              strokeWidth={isActive ? 2 : 1.5}
              markerEnd={arrow(isActive)}
              vectorEffect="non-scaling-stroke"
            />
          </g>
        )
      })}

      {/* Transition edges & IEC transition bars */}
      {layout.edges.map((edge) => {
        const fromActive = activeStep === edge.transition.from
        const isSelected =
          selection?.kind === "transition" && selection.index === edge.index
        const isHovered = hoveredEdge === edge.index
        const related = stepFocus === edge.transition.from || stepFocus === edge.transition.to
        const emphasized = related || isSelected || isHovered
        const condLive = evalSimpleCondition(edge.transition.condition, online)
        const strokeCls = emphasized
          ? "stroke-trend"
          : edge.kind !== "forward"
            ? "stroke-muted-foreground"
            : "stroke-foreground/70"
        const marker = edge.postPath.endsWith(` ${edge.arrowTip.x} ${edge.arrowTip.y}`)
          ? arrow(emphasized) : undefined
        const pillW = edge.labelW
        const returning = edge.kind !== "forward"

        return (
          <g
            key={`edge-${edge.index}`}
            opacity={(stepFocus || transitionFocus) && !emphasized && !fromActive ? 0.48 : 1}
            onMouseEnter={() => setHoveredEdge(edge.index)}
            onMouseLeave={() => setHoveredEdge((h) => (h === edge.index ? null : h))}
          >
            {/* Pre-bar wire */}
            <path
              d={edge.prePath}
              fill="none"
              className={strokeCls}
              strokeWidth={emphasized ? 2 : 1.5}
              vectorEffect="non-scaling-stroke"
            />
            {/* Post-bar wire with background halo for crisp crossings */}
            <path
              d={edge.postPath}
              fill="none"
              className="stroke-background"
              strokeWidth={4}
              pointerEvents="none"
            />
            <path
              d={edge.postPath}
              fill="none"
              className={strokeCls}
              strokeWidth={emphasized ? 2 : 1.5}
              strokeDasharray={edge.kind === "back" && !emphasized ? "5 3" : undefined}
              markerEnd={marker}
              vectorEffect="non-scaling-stroke"
            />
            {/* An active step alone cannot tell which transition fired.
                Trace a path only on explicit inspection. */}
            {(isHovered || isSelected) && (
              <path
                d={edge.postPath}
                fill="none"
                className="stroke-background/75 ia2-flow-dash"
                strokeWidth={1.5}
                pointerEvents="none"
              />
            )}

            {/* Clickable IEC horizontal transition cross-bar */}
            <g
              {...activation(() => onSelect({ kind: "transition", index: edge.index }))}
              aria-pressed={isSelected}
              className="cursor-pointer"
              role="button"
              aria-label={`Transition ${edge.transition.from} to ${edge.transition.to}`}
            >
              <title>
                {`Transition #${edge.index}: ${edge.transition.from} → ${edge.transition.to} [${edge.transition.condition}]`}
              </title>
              {/* Generous invisible hit area over bar + pill */}
              <rect
                x={edge.barX - TRANS_BAR_W / 2 - 4}
                y={edge.barY - 12}
                width={TRANS_BAR_W + 16 + pillW}
                height={24}
                fill="transparent"
              />
              {isSelected && (
                <rect
                  x={edge.barX - TRANS_BAR_W / 2 - 3}
                  y={edge.barY - TRANS_BAR_H / 2 - 3}
                  width={TRANS_BAR_W + 6}
                  height={TRANS_BAR_H + 6}
                  rx={3}
                  fill="none"
                  className="stroke-highlight"
                  strokeWidth={1.5}
                />
              )}
              <rect
                x={edge.barX - TRANS_BAR_W / 2}
                y={edge.barY - TRANS_BAR_H / 2}
                width={TRANS_BAR_W}
                height={TRANS_BAR_H}
                rx={2}
                className={emphasized ? "fill-trend" : "fill-foreground"}
              />

              {/* Condition pill cleanly anchored to the right of the transition bar */}
              <rect
                x={edge.labelX}
                y={edge.labelY - 11}
                width={pillW}
                height={22}
                rx={4}
                className={cn(
                  emphasized ? "fill-selection stroke-trend" : "fill-card stroke-border",
                  fromActive && "stroke-highlight",
                )}
                strokeWidth={isSelected ? 1.5 : 1}
              />
              {edge.siblingCount > 1 && (
                <text
                  x={edge.labelX + 7}
                  y={edge.labelY + 3.5}
                  className="fill-muted-foreground"
                  fontSize="9.5"
                  fontFamily='"IBM Plex Mono", ui-monospace, monospace'
                  fontWeight={600}
                >
                  #{edge.priority}
                </text>
              )}
              {condLive !== null && (
                <circle
                  cx={edge.labelX + (edge.siblingCount > 1 ? 34 : 10)}
                  cy={edge.labelY}
                  r={3.2}
                  className={
                    condLive
                      ? "fill-highlight"
                      : "fill-none stroke-muted-foreground/60"
                  }
                  strokeWidth={1.25}
                />
              )}
              <text
                x={
                  edge.labelX +
                  (edge.siblingCount > 1 ? 32 : 8) +
                  (condLive !== null ? 12 : 0)
                }
                y={edge.labelY + 3.5}
                className={cn(
                  fromActive ? "fill-foreground" : "fill-foreground/90",
                )}
                fontSize="11"
                fontFamily='"IBM Plex Mono", ui-monospace, monospace'
              >
                {edge.label}
                {returning && <tspan className="fill-muted-foreground"> ↩</tspan>}
              </text>
            </g>
          </g>
        )
      })}

      {/* Step boxes + right-side action stacks */}
      {layout.steps.map((step, stepIndex) => {
        const isActive = activeStep === step.name
        const isSelected =
          selection?.kind === "step" && selection.name === step.name
        const hasError = diagIndex.byElement.has(step.name)
        const midY = step.y + STEP_H / 2

        return (
          <g key={`step-${step.name}`}>
            {/* Active step subtle pulse halo */}
            {isActive && (
              <rect
                x={step.x - 5}
                y={step.y - 5}
                width={step.w + 10}
                height={step.h + 10}
                rx={7}
                fill="none"
                className="stroke-highlight ia2-step-pulse"
                strokeWidth={2}
                pointerEvents="none"
              />
            )}

            {/* Step box — classic IEC double frame for initial step */}
            <g
              {...activation(() => onSelect({ kind: "step", name: step.name }))}
              aria-pressed={isSelected}
              className="cursor-pointer"
              role="button"
              aria-label={`Step ${step.name}`}
            >
              {isSelected && (
                <rect
                  x={step.x - 4}
                  y={step.y - 4}
                  width={step.w + 8}
                  height={step.h + 8}
                  rx={6}
                  fill="none"
                  className="stroke-trend"
                  strokeWidth={2}
                />
              )}
              <rect
                x={step.x}
                y={step.y}
                width={step.w}
                height={step.h}
                rx={4}
                className={cn(
                  hasError
                    ? "fill-card stroke-destructive"
                    : isActive
                      ? "fill-highlight stroke-highlight"
                      : inFocus(step.name)
                        ? "fill-selection stroke-trend"
                        : "fill-card stroke-foreground/65",
                )}
                strokeWidth={step.isInitial || isActive ? 1.75 : 1.25}
                strokeDasharray={!step.reachable ? "4 3" : undefined}
              />
              {step.isInitial && (
                <rect
                  x={step.x + 4}
                  y={step.y + 4}
                  width={step.w - 8}
                  height={step.h - 8}
                  rx={2}
                  fill="none"
                  className={cn(
                    hasError
                      ? "stroke-destructive"
                      : isActive
                        ? "stroke-highlight-foreground/80"
                        : "stroke-foreground",
                  )}
                  strokeWidth={1.25}
                  pointerEvents="none"
                />
              )}
              <rect x={step.x + 10} y={step.y + 10} width={32} height={24} rx={3}
                className={isActive ? "fill-highlight-foreground/15" : "fill-muted"} />
              <text x={step.x + 26} y={midY + 4} textAnchor="middle"
                className={cn("font-mono", isActive ? "fill-highlight-foreground" : "fill-muted-foreground")}
                fontSize="11" fontWeight={500}>
                {String(stepIndex + 1).padStart(2, "0")}
              </text>
              <text
                x={step.cx + 17}
                y={midY + 4.5}
                textAnchor="middle"
                className={cn(
                  "pointer-events-none",
                  hasError
                    ? "fill-foreground"
                    : isActive
                      ? "fill-highlight-foreground"
                      : "fill-foreground",
                )}
                fontSize="13"
                fontFamily='"IBM Plex Mono", ui-monospace, monospace'
                fontWeight={600}
              >
                {step.name}
              </text>
              {!step.reachable && (
                <text
                  x={step.cx}
                  y={step.y - 6}
                  textAnchor="middle"
                  className="fill-muted-foreground pointer-events-none"
                  fontSize="9.5"
                  fontFamily='"IBM Plex Sans", system-ui, sans-serif'
                >
                  unreachable
                </text>
              )}
            </g>

            {/* Stem connecting step right edge to its action stack */}
            {step.actions.length > 0 && (
              <g pointerEvents="none">
                <line
                  x1={step.x + step.w}
                  y1={midY}
                  x2={step.actions[0].x - 8}
                  y2={midY}
                  className={isActive ? "stroke-highlight" : "stroke-foreground/75"}
                  strokeWidth={1.5}
                />
                {step.actions.length > 1 && (
                  <line
                    x1={step.actions[0].x - 8}
                    y1={step.actions[0].y + step.actions[0].h / 2}
                    x2={step.actions[0].x - 8}
                    y2={
                      step.actions[step.actions.length - 1].y +
                      step.actions[step.actions.length - 1].h / 2
                    }
                    className={isActive ? "stroke-highlight" : "stroke-foreground/75"}
                    strokeWidth={1.5}
                  />
                )}
                {step.actions.map((act) => (
                  <line
                    key={`act-stem-${act.index}`}
                    x1={act.x - 8}
                    y1={act.y + act.h / 2}
                    x2={act.x}
                    y2={act.y + act.h / 2}
                    className={isActive ? "stroke-highlight" : "stroke-foreground/75"}
                    strokeWidth={1.5}
                  />
                ))}
              </g>
            )}

            {/* Action cards */}
            {step.actions.map((act) => {
              const actSelected =
                selection?.kind === "action" &&
                selection.step === step.name &&
                selection.index === act.index
              const emptyBody = !act.action.body.trim()
              const bodyDisplay = emptyBody
                ? "empty — add ST"
                : fitLabel(act.action.body, act.w - ACTION_QUAL_W - 14, 7.2)
              return (
                <g
                  key={`act-${step.name}-${act.index}`}
                  {...activation(() => onSelect({ kind: "action", step: step.name, index: act.index }))}
                  aria-pressed={actSelected}
                  className="cursor-pointer"
                  role="button"
                  aria-label={`Action ${act.action.qualifier} on ${step.name}`}
                >
                  <title>{qualifierTooltip(act.action.qualifier)}{"\n"}{act.action.body}</title>
                  <rect
                    x={act.x}
                    y={act.y}
                    width={act.w}
                    height={act.h}
                    rx={4}
                    className={cn(
                      "fill-card",
                      actSelected
                        ? "stroke-highlight"
                        : isActive
                          ? "stroke-highlight/70"
                          : "stroke-border",
                    )}
                    strokeWidth={actSelected ? 1.75 : 1.25}
                  />
                  {/* Qualifier chip background */}
                  <rect
                    x={act.x + 1}
                    y={act.y + 1}
                    width={ACTION_QUAL_W - 1}
                    height={act.h - 2}
                    rx={3}
                    className={qualifierFillClass(act.action.qualifier)}
                  />
                  <line
                    x1={act.x + ACTION_QUAL_W}
                    y1={act.y}
                    x2={act.x + ACTION_QUAL_W}
                    y2={act.y + act.h}
                    className="stroke-border"
                    strokeWidth={1}
                  />
                  <text
                    x={act.x + ACTION_QUAL_W / 2}
                    y={act.y + act.h / 2 + 4}
                    textAnchor="middle"
                    className={qualifierTextClass(act.action.qualifier)}
                    fontSize="11"
                    fontFamily='"IBM Plex Mono", ui-monospace, monospace'
                    fontWeight={700}
                  >
                    {act.action.qualifier}
                  </text>
                  <text
                    x={act.x + ACTION_QUAL_W + 8}
                    y={act.y + act.h / 2 + 4}
                    className={
                      emptyBody
                        ? "fill-destructive/80 italic"
                        : "fill-foreground"
                    }
                    fontSize="11.5"
                    fontFamily='"IBM Plex Mono", ui-monospace, monospace'
                  >
                    {bodyDisplay}
                  </text>
                </g>
              )
            })}

            {/* Subtle inline `+ action` pill right beside/below the step's actions */}
            {!readOnly && (
              <g
                {...activation(() => onAddAction(step.name))}
                className="cursor-pointer opacity-65 transition-opacity hover:opacity-100"
                role="button"
                aria-label={`Add an action to ${step.name}`}
              >
                <title>{`Add an action to ${step.name}`}</title>
                <rect
                  x={step.addActionPos.x}
                  y={step.addActionPos.y}
                  width={22}
                  height={22}
                  rx={4}
                  className="fill-card/70 stroke-muted-foreground/45"
                  strokeWidth={1}
                  strokeDasharray="3 2"
                />
                <text
                  x={step.addActionPos.x + 11}
                  y={step.addActionPos.y + 16}
                  textAnchor="middle"
                  className="fill-muted-foreground"
                  fontSize="17"
                  fontFamily='"IBM Plex Sans", system-ui, sans-serif'
                >
                  +
                </text>
              </g>
            )}
          </g>
        )
      })}
    </svg>
  )
}
