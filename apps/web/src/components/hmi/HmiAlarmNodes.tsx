import { useId, useState } from "react"
import { Button } from "@/components/ui/button"
import { alarmPhase, alarmStanding, fmtAlarmClock, severityTone, standingCount, type AlarmTone } from "@/lib/alarms"
import { cn } from "@/lib/utils"
import { useRunId } from "@/state/live-feed"
import { useLiveAlarms } from "@/lib/use-live-alarms"
import type { HmiHost } from "./host"
import { usePanelStatus } from "./use-panel-status"
import { derivePanelHealth, type PanelTone } from "./panel-health"

/** Fault + run-state strip. Calm when nothing is wrong (ISA-101: color
 *  only when it means something). Polls the host — the IDE answers from
 *  its runtime status, the edge panel from the runtime's /status. A
 *  failing poll counts toward an explicit COMMS LOST state instead of
 *  keeping the last green state over frozen values. */
const ALARM_TONES: Record<PanelTone, { bar: string; mark: PriorityShape }> = {
  ok: {
    bar: "border-hmi-faint bg-hmi-surface text-[11px] text-hmi-text-muted",
    mark: "dot",
  },
  idle: {
    bar: "border-hmi-faint bg-hmi-surface text-[11px] text-hmi-text-muted",
    mark: "ring",
  },
  warn: {
    bar: "border-hmi-warn/60 bg-hmi-warn-soft text-[12px] font-medium text-foreground",
    mark: "triangle",
  },
  alert: {
    bar: "border-hmi-alarm/60 bg-hmi-alarm-soft text-[12px] font-medium text-hmi-alarm",
    mark: "square",
  },
}

/** Redundant shape coding for priority (ISA-101 / ISA-18.2 practice):
 *  every coloured state also has its own shape, so priority survives
 *  colour blindness and grayscale panels. square = critical (alarm
 *  colour), triangle = high / warn (warn colour), dot = running normally
 *  (ink), ring = idle or informational (hollow). */
type PriorityShape = "square" | "triangle" | "dot" | "ring"

function PriorityMark({ shape, className }: { shape: PriorityShape; className?: string }) {
  return (
    <svg width={10} height={10} viewBox="0 0 10 10" aria-hidden="true" className={cn("shrink-0", className)}>
      {shape === "square" && <rect x={0.5} y={0.5} width={9} height={9} rx={1.5} className="fill-hmi-alarm" />}
      {shape === "triangle" && <path d="M5 0.6 L9.6 9.2 L0.4 9.2 Z" strokeLinejoin="round" className="fill-hmi-warn stroke-hmi-warn" strokeWidth={0.8} />}
      {shape === "dot" && <circle cx={5} cy={5} r={4} className="fill-hmi-ink" />}
      {shape === "ring" && <circle cx={5} cy={5} r={3.75} className="fill-none stroke-hmi-line-strong" strokeWidth={1.5} />}
    </svg>
  )
}

export function AlarmBar({ host, summary = false }: { host: HmiHost; summary?: boolean }) {
  const { state, failedPolls } = usePanelStatus(host)
  const unavailable = host.alarmSummaryOnly && failedPolls > 0
  const health = derivePanelHealth(state, failedPolls)
  if (summary) {
    const count = !unavailable ? state?.alarmsStanding : undefined
    return (
      <div role="status" className="flex h-full flex-col justify-center gap-1 rounded border border-hmi-line px-3 py-2 text-xs">
        <span className="font-medium text-hmi-warn">
          {count == null ? "Alarm count unavailable" : `${count} standing · last edge status`}
        </span>
        <span className="text-hmi-text-muted">Alarm details unavailable · Read only</span>
      </div>
    )
  }
  const tone = ALARM_TONES[unavailable ? "warn" : health.tone]
  const text = unavailable ? "Edge status unavailable"
    : host.alarmSummaryOnly && health.kind === "running" ? "Running · last edge status"
    : health.text
  return (
    <div
      className={cn(
        "flex h-full w-full items-center gap-2.5 rounded-[4px] border px-3 font-mono tracking-[0.01em]",
        tone.bar,
      )}
    >
      <PriorityMark shape={tone.mark} />
      <span className="truncate" title={text}>{text}</span>
    </div>
  )
}

/** Alarm summary table (the `alarmlist` node) — the operator-surface
 *  cousin of the Monitor's alarm section. Polls the host every 2 s; the
 *  backend pre-sorts standing-first. Calm until something stands
 *  (ISA-101): muted rows, severity colour only on standing ones, and ACK
 *  buttons only in Operate. `maxRows` caps visible rows (0 = 8). */
const CANVAS_ALARM_TONE: Record<AlarmTone, { mark: PriorityShape; sev: string; text: string }> = {
  muted: { mark: "ring", sev: "text-hmi-text-muted", text: "text-hmi-text-muted" },
  warn: { mark: "triangle", sev: "text-foreground", text: "text-foreground" },
  alert: { mark: "square", sev: "text-hmi-alarm", text: "text-foreground" },
}

export function AlarmList({
  host,
  maxRows,
  operate,
}: {
  host: HmiHost
  maxRows: number
  operate: boolean
}) {
  // Pin the first read to the same run as status or the live feed. Otherwise
  // the first frame can replace an already paged list underneath the pointer.
  const frame = useRunId()
  const { state, failedPolls, lastRunId } = usePanelStatus(host)
  const waiting = frame === null && !lastRunId && !state && !failedPolls
  const changedRun = !!frame && !!state?.runId && frame !== state.runId
  const runId = frame === null ? lastRunId : frame
  const { alarms, loaded, pollError: failed, ackError, acking, ack } = useLiveAlarms(waiting ? null : host, runId)
  const stale = !!failed || changedRun
  const listId = useId()
  const [showAll, setShowAll] = useState(false)
  const [page, setPage] = useState(0)

  const cap = maxRows > 0 ? maxRows : 8
  const standing = standingCount(alarms)
  const displayed = showAll ? alarms : alarms.filter(alarmStanding)
  const pages = Math.ceil(displayed.length / cap)
  // A return or ACK can remove the last page during a live update.
  const current = Math.min(page, Math.max(0, pages - 1))
  if (loaded && current !== page) setPage(current)
  const start = current * cap
  const rows = displayed.slice(start, start + cap)

  return (
    <div className="@container/alarms flex h-full w-full flex-col overflow-auto rounded-[10px] border border-hmi-faint bg-hmi-surface">
      <div className="flex min-h-8 shrink-0 flex-wrap items-center justify-between gap-x-2 border-b border-hmi-faint pl-3 pr-1 text-[11px] font-medium uppercase tracking-[0.08em] text-hmi-text-muted">
        <span className="flex items-center gap-2">Alarms{!stale && standing > 0 && <span className="rounded-[3px] bg-hmi-alarm px-1.5 font-mono text-[10px] leading-4 tracking-normal text-hmi-alarm-foreground">{standing} standing</span>}</span>
        {alarms.length > standing && (
          <Button variant="ghost" size="sm" className="h-6 px-2 text-[11px] normal-case tracking-normal"
            aria-expanded={showAll} onClick={() => { setShowAll(!showAll); setPage(0) }}>
            {showAll ? "Standing only" : `Show all ${alarms.length}`}
          </Button>
        )}
      </div>
      {(ackError || stale) && (
        <div role="alert" className="shrink-0 border-b border-hmi-faint bg-hmi-alarm-soft px-3 py-1 text-xs text-hmi-alarm">
          {changedRun ? "Run changed · waiting for matching status and values"
            : failed ? loaded ? "Alarm status unavailable · showing last known values" : "Alarm status unavailable"
            : ackError}
        </div>
      )}
      {rows.length === 0 ? (
        <div className="flex flex-1 items-center gap-2 px-3 py-1.5 text-xs text-hmi-text-muted">
          <PriorityMark shape="ring" />
          {stale ? "Alarms unavailable" : loaded ? "No standing alarms" : "Loading alarms…"}
        </div>
      ) : (
        <ul key={`${showAll}-${current}`} className="min-h-12 flex-1 divide-y divide-hmi-faint overflow-auto">
          {rows.map((a, index) => {
            const standing = alarmStanding(a)
            const tone = CANVAS_ALARM_TONE[severityTone(a.severity, standing)]
            const description = `${listId}-alarm-${index}`
            return (
              <li
                key={a.id}
                className={cn(
                  "flex min-h-7 items-center gap-x-2 gap-y-1 px-3 py-1 text-xs @max-[28rem]/alarms:flex-wrap",
                  !standing && "opacity-60",
                )}
              >
                <PriorityMark shape={tone.mark} />
                <span
                  className={cn(
                    "shrink-0 font-mono text-[10px] font-medium uppercase tracking-[0.06em] @min-[28rem]/alarms:w-[4.5rem]",
                    tone.sev,
                  )}
                >
                  {a.severity}
                </span>
                <span className="min-w-0 flex-1 wrap-anywhere @max-[28rem]/alarms:contents">
                  <span id={`${description}-phase`} className="block font-medium">{alarmPhase(a)}</span>
                  <span id={description} className={cn("block @max-[28rem]/alarms:order-last @max-[28rem]/alarms:basis-full", tone.text)}
                    title={`${a.variable} — ${a.message}`}>{a.message}</span>
                </span>
                <span className="shrink-0 font-mono text-[11px] tabular-nums text-hmi-text-muted @max-[28rem]/alarms:ml-auto">
                  {a.count === 0 ? "Never raised" : fmtAlarmClock(a.raised_at_us)}
                </span>
                {operate && !host.writesBlocked && !a.acked && (
                  <button
                    type="button"
                    onClick={() => void ack(a.id)}
                    aria-describedby={`${description}-phase ${description}`}
                    disabled={frame === null || stale || acking !== null}
                    className="min-h-6 shrink-0 rounded-[4px] border border-hmi-line/60 bg-hmi-surface px-2 py-px text-[10px] font-medium uppercase tracking-[0.06em] text-foreground transition-colors hover:border-hmi-line-strong disabled:opacity-40"
                    title={frame === null ? "Waiting for the first scan" : "Acknowledge"}
                  >
                    ack
                  </button>
                )}
              </li>
            )
          })}
        </ul>
      )}
      {pages > 1 && (
        <div className="flex shrink-0 flex-wrap items-center justify-between gap-1 border-t border-hmi-faint px-2 text-xs text-hmi-text-muted">
          <Button variant="ghost" size="sm" aria-label="Previous alarms" disabled={current === 0}
            onClick={() => setPage(current - 1)}>Previous</Button>
          <span className="font-mono tabular-nums">{start + 1}–{start + rows.length} / {displayed.length}</span>
          <Button variant="ghost" size="sm" aria-label="Next alarms" disabled={current + 1 === pages}
            onClick={() => setPage(current + 1)}>Next</Button>
        </div>
      )}
    </div>
  )
}
