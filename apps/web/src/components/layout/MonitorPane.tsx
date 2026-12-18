import { deviceProblems } from "@/lib/device-health"
import {
  AlertCircle,
  ChevronDown,
  ChevronUp,
  Maximize2,
  Minimize2,
  Lock,
  Pause,
  Pin,
  Play,
  Search,
  StepForward,
  Unlock,
  X,
} from "@/components/ui/icons"
import { outputLatchMessage, projectRuntimeError } from "@/lib/output-latch"
import { memo, useCallback, useEffect, useId, useMemo, useRef, useState } from "react"

import { Button } from "@/components/ui/button"
import { EmptyState } from "@/components/ui/empty-state"
import { Table } from "@/components/ui/table"
import { PaneHeader } from "@/components/ui/pane-header"
import { canWriteMonitorType, currentForceValue, monitorWriteValue } from "./monitor-values"

import { Sparkline } from "@/components/charts/Sparkline"
import { TrendChart, type TrendSeries } from "@/components/charts/TrendChart"
import {
  alarmPhase,
  alarmStanding,
  fmtAlarmClock,
  fmtAlarmValue,
  severityTone,
  standingCount,
  type AlarmTone,
} from "@/lib/alarms"
import { cn } from "@/lib/utils"
import {
  ackRuntimeAlarm,
  fetchRuntimeAlarms,
  fetchRuntimeHistory,
  fetchRuntimeStatus,
  forceVariable,
  pauseRuntime,
  resumeRuntime,
  stepRuntime,
  unforceVariable,
  writeVariable,
} from "@/lib/api"
import {
  classifyType,
  colorFor,
  backfillTrends,
  isBoolType,
  parseVarValue,
  prettyTime,
  pushHistory,
  pushTimedHistory,
  stripHexPrefix,
  windowSlice,
  type TimedSample,
  type VarCategory,
} from "@/lib/var-history"
import { useRuntime, type RunningInfo } from "@/state/runtime"
import { ScanOverruns, useScanOverruns } from "./ScanOverruns"
import { MonitorRows, WINDOW_THRESHOLD } from "./MonitorRows"
import { ScanDetails, type ScanTiming } from "./ScanDetails"
import { liveFeedStore, useConnected, useLastSnapshot, useSnapshotFresh } from "@/state/live-feed"
import { useLiveAlarms } from "@/lib/use-live-alarms"
import type { AlarmState } from "@/types/generated/AlarmState"
import type { VarSnapshot } from "@/types/generated/VarSnapshot"
import type { VarValue } from "@/types/generated/VarValue"
import type { RuntimeStatus } from "@/types/generated/RuntimeStatus"
import { FaultStack } from "./FaultStack"
import { useStoppedSnapshot } from "./use-stopped-snapshot"

/** Maximum history retention (seconds) stored in timed buffers; users can
 *  inspect 30s, 2m, or 5m windows without losing buffered history. */
const MONITOR_MAX_TREND_WINDOW_S = 300
const TREND_WINDOW_PRESETS = [
  { label: "30s", seconds: 30 },
  { label: "2m", seconds: 120 },
  { label: "5m", seconds: 300 },
] as const

type QuickFilter = "all" | "pinned" | "forced" | "stale"

function runningKeyOf(running: RunningInfo): string {
  if (!running) return "stopped"
  if (running.kind === "isolated") return `iso:${running.filePath}:${running.program}`
  if (running.kind === "scheduled") return `sched:${running.programs.join(",")}`
  return `remote:${running.edge}`
}

const localAlarms = { alarms: fetchRuntimeAlarms, ackAlarm: ackRuntimeAlarm }

export function MonitorPane({
  collapsed,
  onToggleCollapse,
  focused = false,
  onFocus,
}: {
  collapsed: boolean
  onToggleCollapse: () => void
  focused?: boolean
  onFocus?: () => void
}) {
  const { isRunning, running, runningProject, attached, project, stoppedRevision } = useRuntime()
  const otherProject = !attached && runningProject && runningProject !== project?.name ? runningProject : null
  const live = useLastSnapshot()
  const [statusRun, setStatusRun] = useState<string>()
  const runId = live?.run_id ?? statusRun
  const differentRun = !!statusRun && !!live?.run_id && live.run_id !== statusRun
  const [failure, setFailure] = useState<RuntimeStatus | null>(null)
  const localProject = !attached && !otherProject ? project?.name : undefined
  const fault = !isRunning && !differentRun && localProject && failure?.project === localProject ? failure : null
  const faultTrace = fault?.fault_trace
  const stopped = useStoppedSnapshot(localProject, live, isRunning, statusRun, fault)
  const lastSnapshot = otherProject ? null : live ?? stopped
  const connected = useConnected()
  const fresh = useSnapshotFresh()

  const [mode, setMode] = useState<"running" | "paused" | "step" | null>(null)
  const [forces, setForces] = useState<Set<string>>(new Set())
  const [pendingCommand, setPendingCommand] = useState<string | null>(null)
  const [feedback, setFeedback] = useState<{ project?: string; text: string } | null>(null)
  const commandError = !attached && !otherProject && feedback?.project === project?.name ? feedback?.text : null
  const [retainNotice, setRetainNotice] = useState<string | null>(null)
  const [retainAttention, setRetainAttention] = useState(false)
  const [statusError, setStatusError] = useState<string | null>(null)
  const [runtimeFault, setRuntimeFault] = useState<string | null>(null)
  const [scanTiming, setScanTiming] = useState<ScanTiming | null>(null)
  const feedStale = !!project && isRunning && !!live && (!connected || (!fresh && mode !== "paused"))
  const canWrite = isRunning && !attached && !otherProject && !feedStale && !statusError && !differentRun
  const [query, setQuery] = useState("")
  const [quickFilter, setQuickFilter] = useState<QuickFilter>("all")
  const [trendWindowS, setTrendWindowS] = useState<number>(MONITOR_MAX_TREND_WINDOW_S)
  const commandRef = useRef(false)
  const revisionRef = useRef(0)

  // Alarms state lives in MonitorPane so collapsed headers stay accurate
  // while heavy table/chart DOM stays unmounted when collapsed.
  const { alarms, pollError: alarmPollError, ackError: alarmAckError, acking: ackingAlarmId, ack: ackAlarm } =
    useLiveAlarms(isRunning && !attached && !otherProject && (live || statusRun) ? localAlarms : null, runId, project?.name)
  const [showAllAlarms, setShowAllAlarms] = useState(false)

  const { observation, observe } = useScanOverruns()
  const issuedPoll = useRef(0)
  const appliedPoll = useRef(0)
  const refreshStatus = useCallback(async () => {
    const revision = revisionRef.current
    const poll = ++issuedPoll.current
    const generation = liveFeedStore.getGeneration()
    try {
      const data = await fetchRuntimeStatus()
      if (revision !== revisionRef.current || poll <= appliedPoll.current) return
      appliedPoll.current = poll
      // Reconciliation can clear the feed while this GET is in flight.
      // A stopped program has no regular poll to replace the discarded GET.
      if (generation !== liveFeedStore.getGeneration()) return true
      liveFeedStore.setScanPeriodMs(data.scan_period_ms, generation)
      observe(data.running ? data : null, `${data.running_project}/${generation}`)
      const retain = data.retain
      setRetainAttention(!!retain?.attention)
      setRetainNotice(
        retain && retain.recovery.kind !== "disabled"
          ? `RETAIN ${retain.recovery.kind}: ${retain.attention ?? retain.recovery.reason} · durable scan ${retain.persistence.last_durable?.scan_count ?? "not yet"} · pending ${retain.persistence.pending_age_ms ?? 0} ms${retain.persistence.writing ? " · saving" : ""}${retain.persistence.queued ? " · queued" : ""} · final ${retain.persistence.final_save}`
          : null,
      )
      setStatusRun(data.run_id ?? undefined)
      const nextMode = data.mode?.kind
      setMode(
        nextMode === "running" || nextMode === "paused" || nextMode === "step"
          ? nextMode
          : null,
      )
      setForces(new Set(data.forces.map((force) => force.name)))
      const failedDevices = deviceProblems(data.device_health)
      const latch = outputLatchMessage(data)
      setFailure(!data.running && data.fault_trace ? data : null)
      setRuntimeFault(
        [projectRuntimeError(data), latch].filter(Boolean).join(". ") ||
          (failedDevices.length ? `Check I/O · ${failedDevices.join(", ")}` : null),
      )
      const stopped = data.teardown
      if (data.running && data.last_scan_us != null && data.max_scan_us != null) {
        setScanTiming({
          running: true, timer: data.timer, periodMs: data.scan_period_ms,
          lastUs: Number(data.last_scan_us), maxUs: Number(data.max_scan_us),
        })
      } else if (!data.running && stopped?.timer?.watchdog && !stopped.pending && stopped.project === data.project) {
        setScanTiming({ running: false, timer: stopped.timer, project: stopped.project })
      } else {
        setScanTiming(null)
      }
      setStatusError(null)
      return data.teardown?.pending === true
    } catch (error) {
      if (revision === revisionRef.current && poll > appliedPoll.current) {
        appliedPoll.current = poll
        observe(null)
        setStatusError(`Runtime status unavailable: ${String(error)}`)
      }
      throw error
    }
  }, [observe])

  // Fetch status immediately on mount and whenever run/attach state changes;
  // Keep observing a stopped run until its final device and RETAIN
  // results arrive. A completed shutdown has no idle polling timer.
  useEffect(() => {
    observe(null)
    setFailure(null)
    setRuntimeFault(null)
    setScanTiming(null)
    if (attached || otherProject) {
      setStatusError(null)
      setRetainNotice(null)
      setMode(null)
      setStatusRun(undefined)
      setForces(new Set())
      return
    }
    let cancelled = false
    let timer: ReturnType<typeof setTimeout> | null = null
    let pending = false
    let retryMs = 0
    const tick = async () => {
      if (!commandRef.current) {
        try {
          pending = (await refreshStatus()) ?? pending
          retryMs = 0
        } catch {
          // A lost status response need not interrupt the SSE connection.
          retryMs = Math.min(10_000, retryMs * 2 || 1000)
        }
      }
      if (!cancelled && (isRunning || pending || retryMs || commandRef.current)) {
        timer = setTimeout(() => void tick(), retryMs || (isRunning ? 1000 : 500))
      }
    }
    void tick()
    return () => {
      cancelled = true
      if (timer !== null) clearTimeout(timer)
      revisionRef.current++
    }
  }, [isRunning, stoppedRevision, connected, attached, refreshStatus, observe, otherProject, project?.name, live?.run_id])

  const command = useCallback(
    async (label: string, action: () => Promise<string | null | void>) => {
      if (commandRef.current) return false
      commandRef.current = true
      revisionRef.current++
      setPendingCommand(label)
      setFeedback(null)
      const report = (text: string) => setFeedback({ project: project?.name, text })
      let accepted = false
      try {
        const notice = await action()
        accepted = true
        await refreshStatus()
        if (notice) report(`${label} accepted; ${notice}`)
        return true
      } catch (error) {
        const detail = error instanceof Error && error.cause ? error.message : String(error)
        report(accepted ? `${label} accepted; status unconfirmed: ${detail}` : `${label} failed: ${detail}`)
        return false
      } finally {
        commandRef.current = false
        setPendingCommand(null)
      }
    },
    [refreshStatus, project?.name],
  )

  // History buffers ingested in an effect (StrictMode & concurrent-render safe).
  const historyRef = useRef<Map<string, (number | null)[]>>(new Map())
  const timedRef = useRef<Map<string, TimedSample[]>>(new Map())
  const typeRef = useRef<Map<string, string>>(new Map())
  const lastIngestedRef = useRef<VarSnapshot | null>(null)
  const [historyVersion, setHistoryVersion] = useState(0)
  const [pinned, setPinned] = useState<Set<string>>(new Set())

  // Preserve pinned trends across POU tab switches! Reset history/pins only
  // when switching projects or starting a different running target.
  const scopeKey = `${project?.name ?? ""}/${attached?.localPort ?? "local"}::${runningKeyOf(running)}${isRunning && runId ? `/${runId}` : ""}`
  const prevScopeRef = useRef<string>(scopeKey)
  useEffect(() => {
    if (prevScopeRef.current === scopeKey) return
    // Keep pins when transitioning stopped -> running on the same project so
    // restarting a run keeps the user's trend workspace intact.
    const [prevProj, prevRun] = prevScopeRef.current.split("::")
    const [curProj, curRun] = scopeKey.split("::")
    prevScopeRef.current = scopeKey
    if (prevProj !== curProj || curRun === "stopped" || prevRun === "stopped") setFeedback(null)
    if (prevProj !== curProj) {
      historyRef.current.clear()
      timedRef.current.clear()
      typeRef.current.clear()
      lastIngestedRef.current = null
      setPinned(new Set())
    } else if (curRun !== "stopped") {
      historyRef.current.clear()
      timedRef.current.clear()
      lastIngestedRef.current = null
    }
    setHistoryVersion((n) => n + 1)
  }, [scopeKey])

  // Ingest each unique snapshot reference once inside an effect (never mutating refs during render).
  useEffect(() => {
    if (!lastSnapshot || lastSnapshot === lastIngestedRef.current) return
    lastIngestedRef.current = lastSnapshot
    const tsec = Number(lastSnapshot.timestamp_us) / 1e6
    const timeOk = lastSnapshot.timestamp_us > 0n
    for (const v of lastSnapshot.vars) {
      typeRef.current.set(v.name, v.type_name)
      let arr = historyRef.current.get(v.name)
      if (!arr) {
        arr = []
        historyRef.current.set(v.name, arr)
      }
      const n = v.input?.stale ? null : parseVarValue(v)
      pushHistory(arr, n)
      if (timeOk) {
        const tbuf = timedRef.current.get(v.name)
        if (tbuf) pushTimedHistory(tbuf, tsec, n, MONITOR_MAX_TREND_WINDOW_S)
      }
    }
    if (!collapsed) setHistoryVersion((v) => v + 1)
  }, [lastSnapshot, collapsed])

  // Use the frame's own run ID even after Stop, when no live guard
  // exists. A late reply from a prior project or pin selection is ignored.
  const historyRunId = lastSnapshot?.run_id
  useEffect(() => {
    const buffers = timedRef.current
    for (const key of buffers.keys()) if (!pinned.has(key)) buffers.delete(key)
    for (const key of pinned) if (!buffers.has(key)) buffers.set(key, [])
    const frame = lastIngestedRef.current
    if (!pinned.size || attached || otherProject || !frame || frame.run_id !== historyRunId) return
    const windows = new Map(Array.from(pinned, key => [key, MONITOR_MAX_TREND_WINDOW_S] as const))
    const request = new AbortController()
    void backfillTrends(fetchRuntimeHistory, frame, windows, buffers, request.signal, !isRunning)
      .then(changed => { if (changed) setHistoryVersion(v => v + 1) })
    return () => request.abort()
  }, [pinned, scopeKey, historyRunId, attached, otherProject, isRunning])

  const togglePin = useCallback((name: string) => {
    setPinned((prev) => {
      const next = new Set(prev)
      if (next.has(name)) next.delete(name)
      else next.add(name)
      return next
    })
  }, [])

  const pinnedList = useMemo(() => Array.from(pinned), [pinned])
  const colorByName = useMemo(
    () => Object.fromEntries(pinnedList.map((name, idx) => [name, colorFor(idx)])),
    [pinnedList],
  )
  const pinnedSeries: TrendSeries[] = useMemo(() => {
    if (collapsed || pinnedList.length === 0) return []
    return pinnedList.map((name, idx) => {
      const buf = windowSlice(timedRef.current.get(name) ?? [], trendWindowS)
      return {
        name,
        points: buf.map((s) => ({ t: s.t, v: s.v, lo: s.lo, hi: s.hi })),
        color: colorFor(idx),
        binary: isBoolType(typeRef.current.get(name) ?? ""),
      }
    })
    // historyVersion invalidates when new samples are ingested or history backfill finishes.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [collapsed, pinnedList, trendWindowS, historyVersion])

  const vars = lastSnapshot?.vars ?? []
  const stale = !!lastSnapshot && (!isRunning || feedStale)
  const staleCount = vars.reduce((total, v) => total + Number(v.input?.stale === true), 0)
  const lowerQuery = query.trim().toLowerCase()

  const visibleVars = useMemo(() => {
    if (collapsed) return []
    if (quickFilter === "all" && !lowerQuery) return vars
    return vars.filter((variable) => {
      if (quickFilter === "pinned" && !pinned.has(variable.name)) return false
      if (quickFilter === "stale" && !variable.input?.stale) return false
      if (quickFilter === "forced" && !forces.has(variable.name)) return false
      if (!lowerQuery) return true
      return [variable.name, variable.type_name, variable.input?.device, variable.input?.channel]
        .some(field => field?.toLowerCase().includes(lowerQuery))
    })
  }, [collapsed, vars, quickFilter, pinned, forces, lowerQuery])

  const onToggleForce = useCallback(
    (variable: VarValue) => {
      const currentlyForced = forces.has(variable.name)
      void command(`${currentlyForced ? "Unforce" : "Force"} ${variable.name}`, () =>
        currentlyForced
          ? unforceVariable(variable.name, runId)
          : forceVariable(variable.name, currentForceValue(variable), variable.type_name, runId),
      )
    },
    [forces, command, runId],
  )

  const onWriteVar = useCallback(
    (name: string, typeName: string, value: number | bigint) =>
      command(`Write ${name}`, () => writeVariable(name, value, typeName, undefined, runId)),
    [command, runId],
  )

  const staleAlarms = !!alarmPollError || differentRun
  const alarmCount = staleAlarms ? 0 : standingCount(alarms)
  const alarmLabel = alarmCount === 1 ? "standing alarm" : "standing alarms"
  const alarmError = alarmPollError || alarmAckError
  const error =
    [
      commandError,
      statusError,
      runtimeFault,
      differentRun && "Run changed · waiting for matching status and values",
      feedStale && (connected ? "Scan feedback stale" : "Live feedback disconnected"),
      collapsed ? alarmError : null,
      collapsed && retainAttention ? retainNotice : null,
    ]
      .filter(Boolean)
      .join(". ") || null

  return (
    <section aria-label="Monitor" className="@container/monitor flex h-full min-h-0 min-w-0 flex-col bg-background">
      <div className="shrink-0">
        <PaneHeader
          compact={!focused}
          title={focused ? "Runtime monitor" : "Monitor"}
          meta={
            <>
              {alarmCount > 0 && (
                <span className="inline-flex shrink-0 items-center text-destructive" title={alarmCount + " " + alarmLabel}>
                  <AlertCircle aria-hidden="true" className="mr-1 hidden size-3.5 @max-[40rem]/monitor:block" />
                  {alarmCount}
                  <span className="ml-1 @max-[40rem]/monitor:sr-only"> {alarmLabel}</span>
                </span>
              )}
              {otherProject
                ? <span className="truncate text-warn">Running in {otherProject}</span>
                : <RunningPill running={running} isRunning={isRunning} instances={differentRun ? undefined : live?.instances} />}
              {mode && mode !== "running" && (
                <span className="text-xs text-warn">
                  {mode === "step" ? "Stepping" : "Paused"}
                </span>
              )}
              {collapsed && error && (
                <span role="alert" title={error} className="max-w-72 truncate text-destructive">
                  {error}
                </span>
              )}
              {collapsed && faultTrace && !statusError && (
                <button type="button" className="whitespace-nowrap underline underline-offset-2" onClick={onToggleCollapse}>
                  Show call stack
                </button>
              )}
            </>
          }
          actions={
            <>
              {scanTiming && scanTiming.running === isRunning && !attached && !otherProject &&
                !differentRun && !statusError && !feedStale && (scanTiming.running || scanTiming.project === localProject) && (
                  <ScanDetails timing={scanTiming} observation={observation} devices={lastSnapshot?.device_health ?? []} />
                )}
              {lastSnapshot && (
                <span className="whitespace-nowrap font-mono text-xs tabular-nums text-muted-foreground">
                  <span className={alarmCount ? "@max-[26rem]/monitor:sr-only" : undefined}>
                    {faultTrace ? "Last published scan" : stale ? "Last scan" : "scan"}{" "}
                  </span>
                  #{Number(lastSnapshot.scan_count)}
                </span>
              )}
              {onFocus && (
                <Button
                  variant={focused ? "outline" : "ghost"}
                  size={focused ? "sm" : "icon-sm"}
                  onClick={onFocus}
                  aria-label={focused ? "Return to editor" : "Focus monitor"}
                  title={focused ? "Return to editor" : "Focus monitor"}
                >
                  {focused ? (
                    <>
                      <Minimize2 />
                      Return to editor
                    </>
                  ) : (
                    <Maximize2 />
                  )}
                </Button>
              )}
              {!focused && (
                <Button
                  variant="ghost"
                  size="icon-sm"
                  title={collapsed ? "Expand Monitor" : "Collapse Monitor"}
                  aria-label={collapsed ? "Expand Monitor" : "Collapse Monitor"}
                  aria-expanded={!collapsed}
                  aria-controls="monitor-content"
                  onClick={onToggleCollapse}
                >
                  {collapsed ? <ChevronUp /> : <ChevronDown />}
                </Button>
              )}
            </>
          }
        />
      </div>
      {!collapsed && retainNotice && (
        <div
          role={retainAttention ? "alert" : "status"}
          className={cn("px-4 py-1 text-xs", retainAttention ? "text-warn" : "text-muted-foreground")}
        >
          {retainNotice}
        </div>
      )}
      {!collapsed && (
        <div id="monitor-content" className="flex min-h-0 flex-1 flex-col overflow-y-auto">
          {(vars.length > 0 || (isRunning && !attached && !otherProject)) && (
            <div className="@container flex shrink-0 flex-wrap items-center gap-2 px-4 py-2">
              {vars.length > 0 && (
                <>
                  <label className="flex h-8 min-w-28 max-w-72 flex-1 items-center gap-2 rounded border border-input bg-background px-2">
                    <Search className="size-4 shrink-0 text-muted-foreground" />
                    <input
                      aria-label="Search variables"
                      placeholder="Search variables"
                      value={query}
                      onChange={(event) => setQuery(event.target.value)}
                      className="min-w-0 flex-1 bg-transparent text-[13px] outline-none"
                    />
                    {query && (
                      <button
                        type="button"
                        aria-label="Clear search"
                        onClick={() => setQuery("")}
                        className="rounded p-0.5 text-muted-foreground hover:text-foreground"
                      >
                        <X className="size-3.5" />
                      </button>
                    )}
                    <span className="font-mono text-xs tabular-nums text-muted-foreground">
                      {visibleVars.length}
                    </span>
                  </label>
                  {(pinned.size > 0 || forces.size > 0 || staleCount > 0 || quickFilter !== "all") && (
                    <div
                      className="inline-flex max-w-full flex-wrap items-center rounded border border-border bg-secondary/40 p-0.5 text-xs @max-[38rem]:order-last @max-[38rem]:basis-full"
                      role="group"
                      aria-label="Filter variables"
                    >
                      {(
                        [
                          ["all", "All"],
                          ["pinned", `Pinned (${pinned.size})`],
                          ["forced", `Forced (${forces.size})`],
                          ["stale", `Stale (${staleCount})`],
                        ] as const
                      ).map(([key, lbl]) => key === "stale" && !staleCount && quickFilter !== "stale" ? null : (
                        <button
                          key={key}
                          aria-pressed={quickFilter === key}
                          type="button"
                          onClick={() => setQuickFilter(key)}
                          className={cn(
                            "whitespace-nowrap rounded px-2 py-0.5 transition-colors @max-[38rem]:flex-1",
                            quickFilter === key
                              ? "bg-card font-medium text-foreground shadow-2xs"
                              : "text-muted-foreground hover:text-foreground",
                          )}
                        >
                          {lbl}
                        </button>
                      ))}
                    </div>
                  )}
                </>
              )}
              {isRunning && !attached && <ScanOverruns observation={observation} />}
              {isRunning && !attached && (
                <DebugToolbar
                  mode={mode}
                  pending={pendingCommand}
                  disabled={!!pendingCommand || !!statusError || differentRun || !mode}
                  onPause={() => void command("Pause", () => pauseRuntime(runId))}
                  onResume={() => void command("Resume", () => resumeRuntime(runId))}
                  onStep={() => void command("Step", () => stepRuntime(1, runId))}
                />
              )}
              {attached && <span className="ml-auto text-xs text-muted-foreground">Remote values · read only</span>}
            </div>
          )}
          {error && (
            <div
              role="alert"
              className="max-h-20 shrink-0 overflow-auto break-words border-y border-destructive/20 bg-destructive/5 px-4 py-2 text-xs text-destructive"
            >
              {error}
              {commandError && (
                <button type="button" className="ml-2 inline-flex items-center gap-1 rounded px-1 underline underline-offset-2 hover:bg-destructive/10"
                  onClick={() => setFeedback(null)}>
                  Dismiss command message
                </button>
              )}
              {faultTrace && project && !attached && !otherProject && !statusError && (
                <FaultStack project={project.name} trace={faultTrace} onNavigate={focused ? onFocus : undefined} />
              )}
            </div>
          )}
          {pendingCommand && (
            <div role="status" className="shrink-0 px-4 pb-2 text-xs text-muted-foreground">
              {pendingCommand}… waiting for confirmation
            </div>
          )}
          <div className="min-h-24 flex-1 overflow-auto [scrollbar-gutter:stable]">
            {isRunning && !attached && !otherProject && (alarms.length > 0 || !!alarmError) && (
              <AlarmsSection
                alarms={alarms}
                alarmError={alarmError}
                stale={staleAlarms}
                ackingId={ackingAlarmId}
                showAll={showAllAlarms}
                onToggleShowAll={() => setShowAllAlarms((v) => !v)}
                onAck={ackAlarm}
              />
            )}
            {!otherProject && pinnedSeries.length > 0 && (
              <div className="border-b border-border px-4 py-3">
                <div className="mb-1 flex items-center justify-end gap-1">
                  {TREND_WINDOW_PRESETS.map((preset) => (
                    <button
                      key={preset.seconds}
                      type="button"
                      onClick={() => setTrendWindowS(preset.seconds)}
                      className={cn(
                        "rounded border px-1.5 py-0.5 font-mono text-[11px]",
                        trendWindowS === preset.seconds
                          ? "border-foreground/40 bg-accent font-medium text-foreground"
                          : "border-border bg-card text-muted-foreground hover:text-foreground",
                      )}
                    >
                      {preset.label}
                    </button>
                  ))}
                </div>
                <TrendChart series={pinnedSeries} windowS={trendWindowS} />
              </div>
            )}
            {otherProject ? (
              <EmptyState className="px-4 py-4" title={`The controller is running ${otherProject}`}
                description="Open that project to inspect its values and issue debug commands." />
            ) : faultTrace && !lastSnapshot ? (
              <EmptyState
                className="px-4 py-4 [&_h2+div]:mt-1"
                title={!fault.scan_count ? "No scan was published" : stopped === undefined && statusRun
                  ? "Loading last published scan" : "Last published scan unavailable"}
                description="The interrupted scan produced no snapshot."
              />
            ) : !lastSnapshot ? (
              <EmptyState
                className="px-4 py-4 [&_h2+div]:mt-1"
                icon={<Play />}
                title={isRunning ? "Waiting for live values" : "No program running"}
                description={
                  isRunning
                    ? "The first scan snapshot will appear here."
                    : "Run a program to inspect values and trace variables."
                }
              />
            ) : vars.length === 0 ? (
              <EmptyState
                className="px-4 py-4 [&_h2+div]:mt-1"
                title="No variables in this snapshot"
                description="The monitor will update when variables become available."
              />
            ) : visibleVars.length === 0 ? (
              <EmptyState
                className="px-4 py-4 [&_h2+div]:mt-1"
                title="No matching variables"
                description="Search by variable, IEC type, input device or channel."
              />
            ) : (
              <Table data-windowed={visibleVars.length > WINDOW_THRESHOLD || undefined} aria-rowcount={visibleVars.length + 1} className="ia2-readings w-full min-w-[720px] table-fixed border-collapse">
                {/* Fixed 6-column layout: live values and history strips never shift column geometry. */}
                <colgroup>
                  <col className="w-10" />
                  <col className="w-[26%]" />
                  <col className="w-24" />
                  <col />
                  <col className="w-44" />
                  <col className="w-16" />
                </colgroup>
                <thead className="sticky top-0 z-10 bg-muted text-left text-xs text-muted-foreground">
                  <tr>
                    <th className="px-2 py-2">
                      <span className="sr-only">Trend</span>
                    </th>
                    <th className="px-2 py-2 font-medium">Variable</th>
                    <th className="px-2 py-2 font-medium">Type</th>
                    <th className="px-2 py-2 font-medium">Recent history</th>
                    <th className="px-2 py-2 text-right font-medium">Value</th>
                    <th className="px-2 py-2 text-center font-medium">Force</th>
                  </tr>
                </thead>
                <MonitorRows variables={visibleVars} renderRow={(variable, key, rowIndex, top) => (
                  <VarRow
                    key={`${runId ?? ""}/${key}`}
                    rowIndex={rowIndex}
                    top={top}
                    v={variable}
                    history={historyRef.current.get(variable.name) ?? EMPTY_HISTORY}
                    historyVersion={historyVersion}
                    isPinned={pinned.has(variable.name)}
                    sparkColor={colorByName[variable.name]}
                    onPin={togglePin}
                    stale={stale}
                    canWrite={canWrite && !pendingCommand}
                    forced={forces.has(variable.name)}
                    onToggleForce={onToggleForce}
                    onWrite={onWriteVar}
                  />
                )} />
              </Table>
            )}
          </div>
        </div>
      )}
    </section>
  )
}

const EMPTY_HISTORY: (number | null)[] = []

function RunningPill({
  instances,
  running,
  isRunning,
}: {
  running: RunningInfo
  isRunning: boolean
  instances?: { instance: string }[]
}) {
  if (!running) {
    if (isRunning) {
      return <Tag color="highlight">running</Tag>
    }
    return null
  }
  if (running.kind === "isolated") {
    return (
      <Tag color="highlight" title={`Running ${running.program} from ${running.filePath}`}>
        <span className="truncate font-mono">{running.program}</span>
      </Tag>
    )
  }
  if (running.kind === "scheduled") {
    const names = instances?.length ? instances.map((row) => row.instance) : running.programs
    const label =
      names.length === 0
        ? "Empty schedule"
        : names.length <= 3
          ? names.join(", ")
          : `${names.slice(0, 2).join(", ")} +${names.length - 2}`
    return (
      <Tag
        color={names.length === 0 ? "muted" : "highlight"}
        title={
          names.length > 0
            ? `Running ${names.length} scheduled ${instances?.length ? "instance" : "program"}${names.length > 1 ? "s" : ""} · ${names.join(", ")}`
            : "tasks.toml has no PROGRAM bindings"
        }
      >
        <span className="truncate font-mono">{label}</span>
      </Tag>
    )
  }
  return (
    <Tag color="muted" title={`Attached to edge ${running.edge}`}>
      <span className="truncate font-mono">{running.edge}</span>
      <span className="opacity-60">remote</span>
    </Tag>
  )
}

function DebugToolbar({
  mode,
  pending,
  disabled,
  onPause,
  onResume,
  onStep,
}: {
  mode: "running" | "paused" | "step" | null
  pending: string | null
  disabled: boolean
  onPause: () => void
  onResume: () => void
  onStep: () => void
}) {
  return (
    <div className="ml-auto flex shrink-0 items-center gap-2" aria-label="Scan controls" aria-busy={!!pending}>
      {mode === "paused" || mode === "step" ? (
        <Button size="sm" disabled={disabled} onClick={onResume} title="Resume continuous scanning">
          <Play />
          Resume
        </Button>
      ) : (
        <Button
          variant="outline"
          size="sm"
          disabled={disabled}
          onClick={onPause}
          title="Pause scan loop (freeze IO + program)"
        >
          <Pause />
          Pause
        </Button>
      )}
      <Button
        variant="outline"
        size="sm"
        disabled={disabled}
        onClick={onStep}
        title="Step one scan cycle (auto-pause after)"
      >
        <StepForward />
        Step
      </Button>
    </div>
  )
}

function Tag({
  color,
  title,
  children,
}: {
  color: "highlight" | "muted"
  title?: string
  children: React.ReactNode
}) {
  return (
    <span
      title={title}
      className={cn(
        "inline-flex min-w-0 items-center gap-1.5 rounded px-1.5 py-0.5 font-medium normal-case tracking-normal",
        color === "highlight"
          ? "bg-highlight/15 text-highlight"
          : "border border-border bg-muted/50 text-muted-foreground",
      )}
    >
      {children}
    </span>
  )
}

interface VarRowProps {
  top?: number
  rowIndex: number
  v: VarValue
  history: (number | null)[]
  historyVersion: number
  isPinned: boolean
  sparkColor: string | undefined
  onPin: (name: string) => void
  stale: boolean
  canWrite: boolean
  forced: boolean
  onToggleForce: (v: VarValue) => void
  onWrite: (name: string, typeName: string, value: number | bigint) => Promise<boolean>
}

const VarRow = memo(function VarRow({
  top,
  rowIndex,
  v,
  history,
  isPinned,
  sparkColor,
  onPin,
  stale,
  canWrite,
  forced,
  onToggleForce,
  onWrite,
}: VarRowProps) {
  const category = classifyType(v.type_name)
  const trendable = category === "numeric" || category === "bool" || category === "bits"
  const inputStale = v.input?.stale === true
  const supported = canWrite && canWriteMonitorType(v.type_name)
  const writable = supported && !inputStale && (!v.access || v.access === "write")
  const forceable = supported && (forced || (!inputStale && v.access !== "read_only"))
  const handleWrite = useCallback(
    (value: number | bigint) => onWrite(v.name, v.type_name, value),
    [onWrite, v.name, v.type_name],
  )
  return (
    <tr
      aria-rowindex={rowIndex}
      style={top == null ? undefined : { top }}
      className={cn(
        "h-10 border-b border-border/50 hover:bg-muted/50",
        (stale || inputStale) && "text-muted-foreground",
        isPinned && "bg-selection/50",
      )}
    >
      <td className="px-2">
        {trendable && (
          <Button
            variant="ghost"
            size="icon-xs"
            aria-label={`${isPinned ? "Unpin" : "Pin"} ${v.name} ${isPinned ? "from" : "to"} trend`}
            aria-pressed={isPinned}
            onClick={() => onPin(v.name)}
            title={isPinned ? "Unpin from trend" : "Pin to trend"}
          >
            <Pin
              className={cn(
                isPinned ? "text-foreground" : "text-muted-foreground",
                isPinned && "fill-current rotate-45",
              )}
            />
          </Button>
        )}
      </td>
      <th scope="row" className="px-2 text-left font-mono font-normal" title={v.name}>
        <div className="flex min-w-0 items-center gap-2">
          <span className="flex min-w-0 flex-col">
            <span className="truncate">{v.name}</span>
            {v.input && <span className="truncate text-[11px] leading-4 text-muted-foreground"
              title={`${v.input.device}/${v.input.channel}`}>{v.input.device}/{v.input.channel}</span>}
          </span>
          {inputStale && (
            <span
              className="shrink-0 text-xs text-warn"
              title={`Last-known input, not live feedback: ${v.input!.device}/${v.input!.channel}`}
            >
              Stale
            </span>
          )}
        </div>
      </th>
      <td className="truncate px-2 font-mono text-xs text-muted-foreground" title={v.type_name}>
        {v.type_name}
      </td>
      <td className="overflow-hidden px-2">
        <div className="h-5 w-full min-w-0 max-w-72 overflow-hidden">
          <CategoryVisual cat={category} v={v} history={history} sparkColor={sparkColor} />
        </div>
      </td>
      <td className="px-2 text-right">
        <ValueCell v={v} cat={category} canWrite={writable} onWrite={handleWrite} />
      </td>
      <td className="px-2 text-center">
        {forceable ? (
          <Button
            variant="ghost"
            size="icon-xs"
            aria-label={`${forced ? "Unforce" : "Force"} ${v.name}`}
            aria-pressed={forced}
            onClick={() => onToggleForce(v)}
            title={
              forced
                ? `Unforce ${v.name} (resume program control)`
                : `Force ${v.name} = current value`
            }
          >
            {forced ? (
              <Lock className="text-destructive" />
            ) : (
              <Unlock className="text-muted-foreground" />
            )}
          </Button>
        ) : forced ? (
          <Lock aria-label={`${v.name} is forced`} className="mx-auto size-4 text-destructive" />
        ) : (
          <span className="text-muted-foreground">—</span>
        )}
      </td>
    </tr>
  )
})

function ValueCell({
  v,
  cat,
  canWrite,
  onWrite,
}: {
  v: VarValue
  cat: VarCategory
  canWrite: boolean
  onWrite: (value: number | bigint) => Promise<boolean>
}) {
  if (canWrite && cat === "bool") {
    const on = v.value === "TRUE"
    return (
      <button
        type="button"
        onClick={() => void onWrite(on ? 0 : 1)}
        className={cn(
          "h-7 min-w-20 rounded px-2 text-right font-mono text-[13px]",
          on ? "bg-highlight/10 text-highlight" : "bg-muted text-foreground",
        )}
        aria-label={`Toggle ${v.name}`}
        title="Click to toggle"
      >
        {on ? "TRUE" : "FALSE"}
      </button>
    )
  }
  if (canWrite && (cat === "numeric" || cat === "bits")) {
    return <NumericEditor name={v.name} typeName={v.type_name} value={v.value} onWrite={onWrite} />
  }
  return (
    <span
      className="inline-block max-w-full truncate align-middle font-mono text-[13px] tabular-nums"
      title={v.value}
    >
      {renderValue(cat, v)}
    </span>
  )
}

/** Draft state stays local while snapshots continue. A ref consumes the draft
 * before blur fires, so Escape cannot submit and Enter cannot submit twice. */
export function NumericEditor({
  name,
  typeName,
  value,
  onWrite,
}: {
  name: string
  typeName: string
  value: string
  onWrite: (value: number | bigint) => Promise<boolean>
}) {
  const [draft, setDraft] = useState(value)
  const [editing, setEditing] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const dirty = useRef(false)
  const valueRef = useRef(value)
  valueRef.current = value
  const commit = async () => {
    if (!dirty.current) return
    dirty.current = false
    setEditing(false)
    try {
      const parsed = monitorWriteValue(draft, typeName)
      if (!(await onWrite(parsed))) setDraft(valueRef.current)
      else setError(null)
    } catch (cause) {
      setDraft(valueRef.current)
      setError(String(cause))
    }
  }
  return (
    <div className="inline-flex max-w-48 flex-col items-end">
      <input
        type="text"
        inputMode={classifyType(typeName) === "bits" ? "text" : "decimal"}
        aria-label={`Value for ${name}`}
        aria-invalid={!!error}
        value={editing ? draft : value}
        onFocus={() => {
          setDraft(value)
          setEditing(true)
        }}
        onChange={(event) => {
          dirty.current = true
          setDraft(event.target.value)
          setEditing(true)
          setError(null)
        }}
        onBlur={() => {
          setEditing(false)
          void commit()
        }}
        onKeyDown={(event) => {
          if (event.key === "Enter") {
            event.preventDefault()
            void commit()
            event.currentTarget.blur()
          }
          if (event.key === "Escape") {
            event.preventDefault()
            dirty.current = false
            setDraft(value)
            setEditing(false)
            setError(null)
            event.currentTarget.blur()
          }
        }}
        className={cn(
          "h-7 rounded border border-border/60 bg-background px-2 text-right font-mono text-[13px] tabular-nums hover:border-input focus:border-ring focus:outline-none",
          /^(LINT|ULINT|LWORD|LREAL)$/i.test(typeName) ? "w-48" : "w-24",
          error && "border-destructive",
        )}
        title={`${value} · Enter to write · Escape to cancel`}
      />
      {error && (
        <span role="alert" className="text-xs text-destructive">
          {error}
        </span>
      )}
    </div>
  )
}

function CategoryVisual({
  cat,
  v,
  history,
  sparkColor,
}: {
  cat: VarCategory
  v: VarValue
  history: (number | null)[]
  sparkColor: string | undefined
}) {
  switch (cat) {
    case "numeric": {
      const defaultColor = "text-trend"
      return (
        <span
          className={cn("block h-4 w-full", !sparkColor && defaultColor)}
          style={sparkColor ? { color: sparkColor } : undefined}
        >
          <Sparkline values={history} width={120} height={18} filled />
        </span>
      )
    }
    case "bool":
      return <BoolStrip history={history} sparkColor={sparkColor} />
    case "bits":
      return <BitsVisual hex={v.value} />
    case "time":
    case "text":
    case "fb":
    case "other":
      return <span className="block h-4 w-full" />
  }
}

/** Single-SVG boolean history strip (2 path nodes instead of 80 <span>s) —
 *  40x lower DOM overhead at 10 Hz while keeping crisp 1-sample resolution. */
function BoolStrip({
  history,
  sparkColor,
}: {
  history: (number | null)[]
  sparkColor: string | undefined
}) {
  const n = Math.min(history.length, 80)
  if (n === 0) {
    return (
      <span className="flex h-4 w-full items-center">
        <span className="text-xs text-muted-foreground/60">—</span>
      </span>
    )
  }
  const start = history.length - n
  const cellW = 160 / n
  const drawW = Math.max(0.8, cellW - 0.6)
  let onPath = ""
  let offPath = ""
  for (let i = 0; i < n; i++) {
    const v = history[start + i]
    if (v === null) continue
    const x = (i * cellW).toFixed(1)
    const w = drawW.toFixed(1)
    const rect = `M${x} 3 h${w} v10 h-${w} Z `
    if (v > 0.5) onPath += rect
    else offPath += rect
  }
  return (
    <svg
      viewBox="0 0 160 16"
      preserveAspectRatio="none"
      className="block h-4 w-full"
      aria-hidden="true"
    >
      {offPath && <path d={offPath} className="fill-muted-foreground/25" />}
      {onPath && (
        <path
          d={onPath}
          className={!sparkColor ? "fill-highlight/85" : undefined}
          style={sparkColor ? { fill: sparkColor } : undefined}
        />
      )}
    </svg>
  )
}

function BitsVisual({ hex }: { hex: string }) {
  const digits = stripHexPrefix(hex)
  return (
    <span className="flex h-4 items-center">
      <span className="rounded border border-border bg-muted/40 px-1.5 font-mono text-xs tracking-wider text-foreground">
        {digits}
      </span>
    </span>
  )
}

function renderValue(cat: VarCategory, v: VarValue): string {
  switch (cat) {
    case "time":
      return prettyTime(v.value)
    default:
      return v.value
  }
}

const ALARM_TONE_CLS: Record<AlarmTone, { chip: string; text: string }> = {
  muted: {
    chip: "bg-muted/60 text-muted-foreground",
    text: "text-muted-foreground",
  },
  warn: { chip: "bg-warn/15 text-warn", text: "text-foreground" },
  alert: {
    chip: "bg-destructive/15 text-destructive",
    text: "text-foreground",
  },
}

function AlarmsSection({
  alarms,
  alarmError,
  stale,
  ackingId,
  showAll,
  onToggleShowAll,
  onAck,
}: {
  alarms: AlarmState[]
  alarmError: string | null
  stale: boolean
  ackingId: string | null
  showAll: boolean
  onToggleShowAll: () => void
  onAck: (id: string) => void
}) {
  const standing = standingCount(alarms)
  const hasCritical = alarms.some(
    (a) => alarmStanding(a) && severityTone(a.severity, true) === "alert",
  )

  return (
    <div className="shrink-0 border-b border-border bg-background/40">
      <div className="flex min-h-9 items-center justify-between gap-3 px-4 text-xs text-muted-foreground">
        <span className="flex items-center gap-3">
          <span className="font-medium">Alarms</span>
          {stale ? (
            <span>{alarms.length ? "Last known states" : "Status unavailable"}</span>
          ) : standing === 0 ? (
            <span>No standing alarms</span>
          ) : (
            <span
              className={cn(
                "rounded px-1.5 py-0.5 font-mono normal-case tracking-normal",
                hasCritical ? "bg-destructive/15 text-destructive" : "bg-warn/15 text-warn",
              )}
            >
              {standing} standing
            </span>
          )}
        </span>
        {alarms.length > standing && (
          <Button variant="ghost" size="sm" aria-expanded={showAll} onClick={onToggleShowAll}>
            {showAll ? "Standing only" : `Show all ${alarms.length}`}
          </Button>
        )}
      </div>
      {alarmError && (
        <div role="alert" className="px-4 py-2 text-xs text-destructive">
          {alarmError}
        </div>
      )}
      {(showAll || standing > 0) && (
        <ul className="max-h-40 divide-y divide-border/50 overflow-auto pb-1">
          {(showAll ? alarms : alarms.filter(alarmStanding)).map((a) => (
            <AlarmRow key={a.id} a={a} onAck={onAck} disabled={stale || ackingId !== null} />
          ))}
        </ul>
      )}
    </div>
  )
}

function AlarmRow({
  a,
  onAck,
  disabled,
}: {
  a: AlarmState
  onAck: (id: string) => void
  disabled: boolean
}) {
  const messageId = useId()
  const phaseId = useId()
  const standing = alarmStanding(a)
  const tone = ALARM_TONE_CLS[severityTone(a.severity, standing)]
  return (
    <li
      className={cn(
        "flex min-h-9 items-center gap-x-3 gap-y-1 px-4 py-1 text-xs",
        "@max-[38rem]/monitor:flex-wrap @max-[38rem]/monitor:py-2",
        !standing && "opacity-60",
      )}
    >
      <span className={cn("shrink-0 rounded px-1 py-px font-mono text-xs", tone.chip)}>
        {a.severity}
      </span>
      <span className="min-w-0 flex-1 wrap-anywhere @max-[38rem]/monitor:order-last @max-[38rem]/monitor:basis-full">
        <span id={phaseId} className="block font-medium" title={a.acked && a.count ? "acknowledged" : undefined}>
          {alarmPhase(a)}
        </span>
        <span id={messageId} className={cn("block", tone.text)} title={`${a.variable} — ${a.message}`}>
          {a.message}
        </span>
      </span>
      <span className="shrink-0 font-mono text-xs tabular-nums text-muted-foreground @max-[38rem]/monitor:ml-auto" title="raised at">
        {a.count === 0 ? "Never raised" : fmtAlarmClock(a.raised_at_us)}
      </span>
      <span
        className="hidden shrink-0 font-mono text-xs tabular-nums text-muted-foreground sm:inline"
        title="value at raise"
      >
        {a.count === 0 ? "—" : fmtAlarmValue(a.value_at_raise)}
      </span>
      {a.count > 1 && (
        <span className="shrink-0 font-mono text-xs tabular-nums text-muted-foreground/70" title="times raised">
          ×{a.count}
        </span>
      )}
      {!a.acked && (
        <button
          type="button"
          onClick={() => onAck(a.id)}
          aria-describedby={`${phaseId} ${messageId}`}
          disabled={disabled}
          className="min-h-6 shrink-0 rounded border border-border bg-card px-2 py-px font-mono text-xs text-muted-foreground hover:text-foreground"
          title="Acknowledge"
        >
          ack
        </button>
      )}
    </li>
  )
}
