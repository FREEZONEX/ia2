import { useEffect, useState } from "react"
import { Button } from "@/components/ui/button"
import { alarmStanding, fmtAlarmClock, severityTone, standingCount, type AlarmTone } from "@/lib/alarms"
import { cn } from "@/lib/utils"
import { liveFeedStore } from "@/state/live-feed"
import type { AlarmState } from "@/types/generated/AlarmState"
import type { HmiHost, HmiRuntimeState } from "./host"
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
  const [state, setState] = useState<HmiRuntimeState | null>(null)
  const [failedPolls, setFailedPolls] = useState(0)
  useEffect(() => {
    let cancelled = false
    let timer: ReturnType<typeof setTimeout> | null = null
    const tick = async () => {
      const generation = liveFeedStore.getGeneration()
      try {
        const s = await host.runtimeState()
        if (!cancelled && generation === liveFeedStore.getGeneration()) {
          setState(s)
          setFailedPolls(0)
          liveFeedStore.setScanPeriodMs(s.scanPeriodMs, generation)
        }
      } catch {
        if (!cancelled && generation === liveFeedStore.getGeneration()) setFailedPolls((n) => n + 1)
      }
      // Remote summaries make a shared SSH-backed read. Keep them off
      // the faster local poll and never queue a second outstanding call.
      if (!cancelled) timer = setTimeout(() => void tick(), host.alarmSummaryOnly ? 10_000 : 2000)
    }
    void tick()
    return () => {
      cancelled = true
      if (timer !== null) clearTimeout(timer)
    }
  }, [host])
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
      <span className="truncate">{text}</span>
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
  const [alarms, setAlarms] = useState<AlarmState[]>([])
  const [failed, setFailed] = useState(false)
  const [acking, setAcking] = useState<string | null>(null)
  const [ackError, setAckError] = useState<string | null>(null)
  const [showAll, setShowAll] = useState(false)
  useEffect(() => {
    let cancelled = false
    let timer: ReturnType<typeof setTimeout> | null = null
    const tick = async () => {
      try {
        const a = await host.alarms()
        if (!cancelled) {
          setAlarms(a)
          setFailed(false)
        }
      } catch {
        if (!cancelled) setFailed(true)
      }
      if (!cancelled) timer = setTimeout(() => void tick(), 2000)
    }
    void tick()
    return () => {
      cancelled = true
      if (timer !== null) clearTimeout(timer)
    }
  }, [host])

  const ack = async (id: string) => {
    if (!operate || host.writesBlocked || acking) return
    setAcking(id)
    setAckError(null)
    try {
      const updated = await host.ackAlarm(id)
      setAlarms(previous => previous.map(alarm => alarm.id === id ? updated : alarm))
    } catch (error) { setAckError(`Acknowledge failed: ${String(error)}`) }
    finally { setAcking(null) }
  }

  const cap = maxRows > 0 ? maxRows : 8
  const standing = standingCount(alarms)
  const displayed = showAll ? alarms : alarms.filter(alarmStanding)
  const rows = displayed.slice(0, cap)
  const hidden = displayed.length - rows.length

  return (
    <div className="flex h-full w-full flex-col overflow-hidden rounded-[10px] border border-hmi-faint bg-hmi-surface">
      <div className="flex min-h-8 shrink-0 items-center justify-between gap-2 border-b border-hmi-faint pl-3 pr-1 text-[11px] font-medium uppercase tracking-[0.08em] text-hmi-text-muted">
        <span className="flex items-center gap-2">Alarms{standing > 0 && <span className="rounded-[3px] bg-hmi-alarm px-1.5 font-mono text-[10px] leading-4 tracking-normal text-hmi-alarm-foreground">{standing} standing</span>}</span>
        {alarms.length > standing && <Button variant="ghost" size="sm" className="h-6 px-2 text-[11px] normal-case tracking-normal" aria-expanded={showAll} onClick={() => setShowAll(value => !value)}>{showAll ? "Standing only" : `Show all ${alarms.length}`}</Button>}
      </div>
      {(ackError || failed) && <div role="alert" className="shrink-0 border-b border-hmi-faint bg-hmi-alarm-soft px-3 py-1 text-xs text-hmi-alarm">{ackError || "Alarm status unavailable · showing last known values"}</div>}
      {rows.length === 0 ? (
        <div className="flex flex-1 items-center gap-2 px-3 py-1.5 text-xs text-hmi-text-muted">
          <PriorityMark shape="ring" />
          {failed ? "Alarms unavailable" : "No standing alarms"}
        </div>
      ) : (
        <ul className="min-h-0 flex-1 divide-y divide-hmi-faint overflow-auto">
          {rows.map((a) => {
            const standing = alarmStanding(a)
            const tone = CANVAS_ALARM_TONE[severityTone(a.severity, standing)]
            return (
              <li
                key={a.id}
                className={cn(
                  "flex min-h-7 items-center gap-2 px-3 py-1 text-xs",
                  !standing && "opacity-60",
                )}
              >
                <PriorityMark shape={tone.mark} />
                <span
                  className={cn(
                    "w-[4.5rem] shrink-0 font-mono text-[10px] font-medium uppercase tracking-[0.06em]",
                    tone.sev,
                  )}
                >
                  {a.severity}
                </span>
                <span
                  className={cn("min-w-0 flex-1 truncate", tone.text, standing && !a.acked && "font-medium")}
                  title={`${a.variable} — ${a.message}`}
                >
                  {a.message}
                </span>
                <span className="shrink-0 font-mono text-[11px] tabular-nums text-hmi-text-muted">
                  {a.count === 0 ? "Never raised" : fmtAlarmClock(a.raised_at_us)}
                </span>
                {operate && !host.writesBlocked && !a.acked && (
                  <button
                    type="button"
                    onClick={() => void ack(a.id)}
                    disabled={acking !== null}
                    className="shrink-0 rounded-[4px] border border-hmi-line/60 bg-hmi-surface px-2 py-px text-[10px] font-medium uppercase tracking-[0.06em] text-foreground transition-colors hover:border-hmi-line-strong disabled:opacity-40"
                    title="Acknowledge"
                  >
                    ack
                  </button>
                )}
              </li>
            )
          })}
        </ul>
      )}
      {hidden > 0 && (
        <div className="shrink-0 border-t border-hmi-faint px-3 py-1 font-mono text-[11px] text-hmi-text-muted">
          +{hidden} more
        </div>
      )}
    </div>
  )
}
