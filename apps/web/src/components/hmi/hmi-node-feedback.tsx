import { Clock } from "lucide-react"
import {
  bindingVariable, resolveStateFeedback, snapshotVariable, type StateFeedback,
} from "@/lib/hmi-binding"
import { cn } from "@/lib/utils"
import type { HmiNode } from "@/types/generated/HmiNode"
import type { VarSnapshot } from "@/types/generated/VarSnapshot"
import { symbolStateBindKey } from "./symbols"

/** Binary feedback and per-input freshness are independent. An unrelated
 * mapped bind can be stale even while the state bit remains live. */
export function resolveNodeFeedback(node: HmiNode, snapshot: VarSnapshot | null, fresh: boolean) {
  const stateKey = node.type === "symbol"
    ? symbolStateBindKey(node.symbol, node.bind)
    : node.type === "button" && node.bind.on !== undefined ? "on" : undefined
  const state = stateKey === undefined ? undefined : resolveStateFeedback(snapshot, node.bind[stateKey], fresh)
  const names = Object.values(node.bind).flatMap(bind => bind === undefined ? [] : [bindingVariable(bind)])
  if (node.type === "trend") names.push(...node.series.map(s => s.variable))
  const sources = [...new Set(names.flatMap(name => {
    const input = snapshotVariable(snapshot, name)?.input
    return input?.stale ? [`${input.device}/${input.channel}`] : []
  }))]
  return { state, sources }
}

export function HmiFeedbackNotice({ id, state, compact, anchored }: {
  id: string
  state: StateFeedback | undefined
  compact: boolean
  anchored: boolean
}) {
  if (state !== "unknown" && state !== "stale") return null
  const notice = state === "unknown" ? "Unknown" : "Stale"
  return (
    <span id={id} data-hmi-feedback-notice={state} title={`Feedback ${notice.toLowerCase()}`}
      className={cn(
        "pointer-events-none z-10 inline-flex shrink-0 items-center rounded-[3px] border px-1 font-mono text-[10px] leading-[14px]",
        anchored && "absolute left-0 top-0",
        state === "stale"
          ? "border-hmi-warn/50 bg-hmi-warn-soft text-foreground"
          : "border-hmi-line bg-hmi-surface text-foreground",
      )}>
      {compact && (
        state === "stale" ? <Clock aria-hidden="true" className="size-[11px]" /> : <span aria-hidden="true">?</span>
      )}
      <span className={compact ? "sr-only" : undefined}>{notice}</span>
    </span>
  )
}

export function HmiStaleSources({ id, sources, placement, includesFeedback }: {
  id: string
  sources: string[]
  placement: "inline" | "canvas" | "controls"
  includesFeedback: boolean
}) {
  const list = sources.join(", ")
  return (
    <span id={id} data-hmi-stale-source className={cn(
      "block min-w-0 truncate rounded-[3px] border border-hmi-warn/50 bg-hmi-warn-soft px-1 text-[10px] leading-[12px] text-foreground",
      placement === "inline" && "max-w-[60%]",
      placement === "canvas" && "absolute bottom-0 right-0 z-10 max-h-full max-w-[60%]",
    )}
      title={`Last-known input, not live feedback: ${list}`}>
      {includesFeedback ? <span data-hmi-feedback-notice="stale">Stale</span> : "Stale"}
      {` · ${list}`}
    </span>
  )
}
