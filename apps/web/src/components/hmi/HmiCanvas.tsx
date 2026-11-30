/**
 * The HMI canvas — renders one screen document live against the running
 * program, and renders it INCREMENTALLY: every `hmi` SSE mutation reloads
 * the document, and the node ids the mutation touched get a brief spawn
 * animation, so a watching human sees an agent assemble the screen
 * element by element (the Pencil workflow, pointed at a plant).
 *
 * Two explicit modes keep gestures unambiguous:
 *   - Operate: actions are live (tap a valve, commit a setpoint); nothing
 *     moves. The default — this is an operator surface first.
 *   - Arrange: drag-to-move with grid snap (saved on release); actions
 *     are inert so a mis-tap can't write to the plant while laying out.
 */

import { useCallback, useEffect, useId, useLayoutEffect, useRef, useState, type ReactNode } from "react"
import { ChevronRight, Clock } from "lucide-react"
import { Button } from "@/components/ui/button"
import { Dialog, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog"
import { EmptyState } from "@/components/ui/empty-state"
import { fitCanvasScale } from "./canvas-viewport"

import {
  clampNotice,
  confirmSummary,
  parseCommitText,
  resolveActionWrite,
  type ResolvedWrite,
} from "@/lib/hmi-action"
import { canHostAction } from "@/lib/hmi-actions"
import {
  bindingNumber,
  bindingVariable,
  colorBinding,
  cssColor,
  displayBinding,
  lookupVar,
  snapshotVariable,
  resolveBinding,
  resolveOn,
  resolveStateFeedback,
  type StateFeedback,
} from "@/lib/hmi-binding"
import {
  historyToSamples,
  pushTimedHistory,
  seedTimedBuffer,
  windowSlice,
  type TimedSample,
} from "@/lib/var-history"
import {
  alarmStanding,
  fmtAlarmClock,
  severityTone,
  standingCount,
  type AlarmTone,
} from "@/lib/alarms"
import { cn } from "@/lib/utils"
import { useHmiMutation } from "@/state/hmi-live"
import { liveFeedStore, useConnected, useLastSnapshot, useSnapshotFresh } from "@/state/live-feed"
import { TrendChart, type TrendSeries } from "@/components/charts/TrendChart"
import type { AlarmState } from "@/types/generated/AlarmState"
import type { HmiAction } from "@/types/generated/HmiAction"
import type { HmiDoc } from "@/types/generated/HmiDoc"
import type { HmiNode } from "@/types/generated/HmiNode"

import { useHmiHost, type HmiHost, type HmiRuntimeState } from "./host"
import { derivePanelHealth, type PanelTone } from "./panel-health"
import { HmiSymbol, symbolStateBindKey, type SymbolLive } from "./symbols"

export type CanvasMode = "operate" | "arrange"

/** Per-element delay inside one spawn batch (the "wave"). */
const SPAWN_STAGGER_MS = 80

/** `derivePanelHealth`'s failed-poll count for a one-shot read that just
 *  returned. The comms-lost verdict belongs to the alarm bar's repeated poll;
 *  a status we are holding in our hand cannot be unreachable. */
const STATUS_READ_JUST_SUCCEEDED = 0

/** Does any of this node's actions reach the plant? `nav` does not — it stays
 *  usable when writes are blocked, the same way it stays usable offline. */
function nodeWrites(node: HmiNode): boolean {
  return Object.values(node.action).some((a) => a != null && a.kind !== "nav")
}

/** Refusal text for stale live data, naming the budget actually in force.
 *  That budget widens to cover a slow-cycle project's own scan cadence, so
 *  stating a bare "2 seconds" would be a lie on exactly the projects where
 *  the number matters. */
const staleFeedReason = (): string =>
  `No advancing live data within ${
    Math.round(liveFeedStore.getActionBudgetMs() / 100) / 10
  }s — action not sent`

type PendingConfirm = {
  nodeId: string
  action: HmiAction
  /** Resolved at request time — Confirm sends exactly this. */
  write: ResolvedWrite
  document: HmiDoc
  path: string
  host: HmiHost
  feedGeneration: number
  documentVersion: number
}

export function HmiCanvas({
  path,
  mode,
  selected,
  onSelect,
  onDocLoaded,
}: {
  path: string
  mode: CanvasMode
  selected: string | null
  onSelect: (id: string | null) => void
  onDocLoaded?: (doc: HmiDoc) => void
}) {
  const host = useHmiHost()
  const [doc, setDoc] = useState<HmiDoc | null>(null)
  const [loadError, setLoadError] = useState<string | null>(null)
  const snapshot = useLastSnapshot()
  const connected = useConnected()
  const snapshotFresh = useSnapshotFresh()
  const mutation = useHmiMutation()
  const loadRevision = useRef(0)

  // ---- document load + live reload --------------------------------
  const documentVersion = useRef(0)
  const load = useCallback(async () => {
    const revision = ++loadRevision.current
    try {
      const d = await host.fetchDoc(path)
      if (revision !== loadRevision.current) return
      documentVersion.current = revision
      setDoc(d)
      setLoadError(null)
      onDocLoaded?.(d)
    } catch (e) {
      if (revision !== loadRevision.current) return
      setLoadError(String(e))
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [path, host])

  useEffect(() => {
    setDoc(null)
    setLoadError(null)
    void load()
    return () => { loadRevision.current++ }
  }, [load])

  // Spawn animation bookkeeping: ids touched by the latest mutation get
  // the class until their timer expires. A ref map keeps timers out of
  // render; the `anim` state just triggers the re-render.
  const spawnRef = useRef<Map<string, { until: number; order: number }>>(new Map())
  const [, bumpAnim] = useState(0)
  useEffect(() => {
    if (!mutation || mutation.path !== path) return
    if (mutation.deleted) {
      loadRevision.current++
      setDoc(null)
      setLoadError("screen was deleted")
      return
    }
    void load()
    if (mutation.touched.length > 0) {
      // Per-batch stagger: each touched element's frame/pop/glow chain
      // starts SPAWN_STAGGER_MS after the previous one, so a batch
      // reads as a wave of drawing. The expiry covers the last
      // element's full chain.
      const life = 1400 + mutation.touched.length * SPAWN_STAGGER_MS
      const until = Date.now() + life
      mutation.touched.forEach((id, order) => {
        spawnRef.current.set(id, { until, order })
      })
      bumpAnim((n) => n + 1)
      const t = setTimeout(() => {
        const now = Date.now()
        for (const [id, s] of spawnRef.current) {
          if (s.until <= now) spawnRef.current.delete(id)
        }
        bumpAnim((n) => n + 1)
      }, life + 50)
      return () => clearTimeout(t)
    }
  }, [mutation, path, load])

  // The scaled footprint owns scrolling; the transformed document is
  // positioned inside it so its unscaled box cannot create phantom overflow.
  const wrapRef = useRef<HTMLDivElement | null>(null)
  const [zoom, setZoom] = useState<"fit" | "controls" | number>("fit")
  const [viewport, setViewport] = useState({ width: 0, height: 0 })
  useEffect(() => {
    const element = wrapRef.current
    if (!element || !doc) return
    const measure = () => setViewport({ width: Math.max(0, element.clientWidth - 24), height: Math.max(0, element.clientHeight - 24) })
    measure()
    const observer = new ResizeObserver(measure)
    observer.observe(element)
    return () => observer.disconnect()
  }, [doc?.grid.w, doc?.grid.h])
  useEffect(() => { setZoom("fit") }, [path])
  const controlsView = mode === "operate" && zoom === "controls"
  const fitSelected = !controlsView && typeof zoom !== "number"
  const fit = doc ? fitCanvasScale(viewport.width, viewport.height, doc.grid.w, doc.grid.h) : 1
  const scale = typeof zoom === "number" ? zoom : fit

  // ---- trend history (one timed ring buffer per referenced variable,
  // retained for the widest window_s among the nodes referencing it;
  // each node slices its own window at render) ----
  const historyRef = useRef<Map<string, TimedSample[]>>(new Map())
  const [, bumpSeed] = useState(0)
  useEffect(() => {
    if (!snapshot || !doc) return
    // Samples ride the snapshot's own time base (scan-relative micros →
    // seconds) so backfilled history lands on the same axis and merges.
    if (snapshot.timestamp_us <= 0n) return
    const t = Number(snapshot.timestamp_us) / 1e6
    for (const [name, windowS] of trendWindows(doc)) {
      const found = lookupVar(snapshot, name)
      const parsed = found ? bindingNumber(found.raw, found.type_name) : NaN
      const n = Number.isFinite(parsed) ? parsed : null
      let buf = historyRef.current.get(name)
      if (!buf) {
        buf = []
        historyRef.current.set(name, buf)
      }
      pushTimedHistory(buf, t, n, windowS)
    }
  }, [snapshot, doc])

  // Backfill: when the screen's trend/sparkline variables change, seed
  // their ring buffers from stored history so a reload keeps the trace
  // instead of starting empty. Best-effort — the live feed fills forward
  // regardless. Re-runs on every doc reload; already-buffered live
  // samples are preserved by the merge.
  useEffect(() => {
    if (!doc) return
    const windows = trendWindows(doc)
    const vars = [...windows.keys()]
    if (vars.length === 0) return
    let cancelled = false
    void host
      .history(vars, 1000)
      .then((resp) => {
        if (cancelled) return
        for (const s of resp.series) {
          const windowS = windows.get(s.name) ?? SPARKLINE_WINDOW_S
          const existing = historyRef.current.get(s.name) ?? []
          historyRef.current.set(
            s.name,
            seedTimedBuffer(existing, historyToSamples(s.points), windowS),
          )
        }
        bumpSeed((n) => n + 1)
      })
      .catch(() => {})
    return () => {
      cancelled = true
    }
  }, [doc, host])

  // ---- drag-to-move (Arrange mode) --------------------------------
  // Gesture data lives in the ref (single source of truth — pointerup may
  // fire in the same task as the last move, before any re-render); the
  // state mirror only drives the visual position during the drag.
  const dragRef = useRef<{
    id: string
    startX: number
    startY: number
    origX: number
    origY: number
    curX: number
    curY: number
    moved: boolean
  } | null>(null)
  const [dragPos, setDragPos] = useState<{ id: string; x: number; y: number } | null>(null)

  const onNodePointerDown = (n: HmiNode, e: React.PointerEvent) => {
    // Selection is an Arrange-mode concept. In Operate a tap is an
    // ACTION — selecting here used to pop the inspector, reflow the
    // canvas mid-click, and swallow the click's tap under the moved
    // layout (real mice lost actions to it, not just automation).
    if (mode !== "arrange") return
    onSelect(n.id)
    e.preventDefault()
    try {
      ;(e.target as Element).setPointerCapture?.(e.pointerId)
    } catch {
      /* synthetic events (tests) have no active pointer — capture is
       * an optimisation, not a requirement */
    }
    dragRef.current = {
      id: n.id,
      startX: e.clientX,
      startY: e.clientY,
      origX: n.x,
      origY: n.y,
      curX: n.x,
      curY: n.y,
      moved: false,
    }
  }
  const onPointerMove = (e: React.PointerEvent) => {
    const d = dragRef.current
    if (mode !== "arrange" || !d || !doc) return
    const snap = Math.max(1, doc.grid.snap)
    const nx =
      Math.round((d.origX + (e.clientX - d.startX) / scale) / snap) * snap
    const ny =
      Math.round((d.origY + (e.clientY - d.startY) / scale) / snap) * snap
    if (nx !== d.origX || ny !== d.origY) d.moved = true
    d.curX = nx
    d.curY = ny
    setDragPos({ id: d.id, x: nx, y: ny })
  }
  const onPointerUp = async () => {
    const d = dragRef.current
    dragRef.current = null
    setDragPos(null)
    if (mode !== "arrange" || !d || !doc || !d.moved || !host.moveNode) return
    const next = structuredClone(doc)
    const target = findNode(next.root, d.id)
    if (target) {
      // Optimistic local position; the server applies only this move, and
      // its mutation event reloads the real document either way.
      target.x = d.curX
      target.y = d.curY
      setDoc(next)
      try {
        await host.moveNode(path, d.id, d.curX, d.curY)
      } catch (error) {
        setActionError(`Layout was not saved: ${String(error)}`)
        void load() // server rejected — resync to truth
      }
    }
  }

  // ---- actions (Operate mode) -------------------------------------
  const [pending, setPending] = useState<PendingConfirm | null>(null)
  const [actionError, setActionError] = useState<string | null>(null)
  useEffect(() => {
    setPending(null)
    dragRef.current = null
    setDragPos(null)
  }, [mode, path])

  // Refs cover changes that happen while a fresh status request is in flight.
  const actionContext = useRef({ host, path, mode, doc, loadError })
  // Published after commit, not during render: a render React throws away
  // (StrictMode's double pass, an interrupted concurrent render) would
  // otherwise leave this pointing at state that was never on screen.
  //
  // LAYOUT effect, not a passive one. A passive effect runs after paint, so a
  // control is clickable for a beat while this still holds the previous
  // render's doc — and `checkWrite` reads it, sees a doc mismatch, and refuses
  // a perfectly good action as "Screen changed". Caught by the post-await
  // recheck tests, which stopped being able to open the confirm card at all.
  useLayoutEffect(() => {
    actionContext.current = { host, path, mode, doc, loadError }
  })
  const mounted = useRef(false)
  const writing = useRef(false)
  useEffect(() => {
    mounted.current = true
    return () => { mounted.current = false }
  }, [])

  const checkWrite = useCallback((request: PendingConfirm) => {
    // First: a host that cannot deliver a write at all. Checked ahead of the
    // live-state gates so the operator gets the real reason rather than a
    // freshness message about a runtime this write would never reach.
    if (request.host.writesBlocked) throw new Error(request.host.writesBlocked)
    const current = actionContext.current
    if (!mounted.current || current.mode !== "operate" || current.host !== request.host ||
        current.path !== request.path || current.doc !== request.document || current.loadError ||
        request.documentVersion !== documentVersion.current ||
        request.documentVersion !== loadRevision.current) {
      throw new Error("Screen changed — request the action again")
    }
    if (request.feedGeneration !== liveFeedStore.getGeneration()) {
      throw new Error("Live connection or run changed — request the action again")
    }
    const fresh = liveFeedStore.getFreshSnapshot()
    if (!fresh) throw new Error(staleFeedReason())
    const node = findNode(request.document.root, request.nodeId)
    if (!node || !canHostAction(node.type)) throw new Error("Control unavailable — action not sent")
    const enabled = node.bind["enable"]
    if (enabled !== undefined && !resolveOn(fresh, enabled)) {
      throw new Error("Control is no longer enabled — action not sent")
    }
    const variable = lookupVar(fresh, request.write.variable)
    if (!variable || variable.type_name !== request.write.typeName) {
      throw new Error("Live variable or type changed — request the action again")
    }
  }, [])

  // Keep the value/type shown in the card; recheck permission to dispatch it.
  // Pulse reset remains one runtime-side request, never a browser timer.
  const performWrite = useCallback(async (request: PendingConfirm) => {
    if (writing.current) {
      setActionError("Another action is awaiting a response — action not sent")
      return
    }
    writing.current = true
    let timer: ReturnType<typeof setTimeout> | undefined
    let status: HmiRuntimeState | undefined
    try {
      checkWrite(request)
      status = await Promise.race([
        request.host.runtimeState(),
        new Promise<never>((_, reject) => {
          timer = setTimeout(() => reject(new Error("Runtime status timed out — action not sent")), 2000)
        }),
      ])
      // Device health is deliberately NOT part of this gate. It is not a
      // property of the runtime, it is a property of ONE device, and the
      // panel cannot tell which device carries this variable — the edge
      // panel has no iomap at all. Blanket-refusing on any unhealthy device
      // took away every control, Stop included, because some unrelated
      // island dropped. The runtime scopes it to the mapping and reports
      // the caveat below; everything else here is genuinely runtime-wide.
      const state = status
      // Alarm blindness is a banner, not a gate, for the same reason: it
      // would take away every control, Stop included, at the moment an
      // operator most needs one. A feed that has really stopped is already
      // refused by the snapshot-freshness check below.
      const health = derivePanelHealth(
        { ...state, unhealthyDevices: [], alarmsBlind: null },
        STATUS_READ_JUST_SUCCEEDED,
      )
      if (health.kind !== "running") throw new Error(`${health.text} — action not sent`)
      checkWrite(request)
      const undelivered = await request.host.write(
        request.write.variable,
        request.write.value,
        request.write.typeName,
        request.action.kind === "pulse" ? request.action.ms : undefined,
      )
      // A write that landed in the program but not on the bus is not a
      // failure and not a success — say exactly that, and never retry.
      if (undelivered && mounted.current) setActionError(undelivered)
    } catch (e) {
      if (mounted.current) setActionError(String(e))
    } finally {
      clearTimeout(timer)
      writing.current = false
      // Learn the cadence from this read — an IDE screen without an alarmbar
      // has no other poll — but only AFTER the decision. Moving the budget
      // between the two checkWrite calls would judge one action on two
      // different windows.
      if (status && mounted.current && actionContext.current.host === request.host) {
        liveFeedStore.setScanPeriodMs(status.scanPeriodMs, request.feedGeneration)
      }
    }
  }, [checkWrite])

  const requestAction = useCallback(
    (nodeId: string, action: HmiAction, value?: number) => {
      if (mode !== "operate") return
      setActionError(null)
      if (action.kind === "nav") {
        try {
          host.nav(action.target)
        } catch (e) {
          setActionError(String(e))
        }
        return
      }
      if (host.writesBlocked) {
        setActionError(host.writesBlocked)
        return
      }
      const fresh = liveFeedStore.getFreshSnapshot()
      if (!fresh) {
        setActionError(staleFeedReason())
        return
      }
      const res = resolveActionWrite(fresh, action, value)
      if (!res.ok) {
        setActionError(res.reason)
        return
      }
      if (!doc) return
      const request: PendingConfirm = {
        nodeId, action, write: res.write, document: doc, path, host,
        feedGeneration: liveFeedStore.getGeneration(), documentVersion: documentVersion.current,
      }
      try {
        checkWrite(request)
      } catch (e) {
        setActionError(String(e))
        return
      }
      const needsConfirm =
        "confirm" in action ? action.confirm : true
      if (needsConfirm) {
        setPending(request)
      } else {
        // A clamped no-confirm entry still writes — but never silently.
        setActionError(clampNotice(res.write))
        void performWrite(request)
      }
    },
    [mode, host, doc, path, checkWrite, performWrite],
  )

  // ---- render ------------------------------------------------------
  if (loadError) {
    return (
      <EmptyState title="Screen unavailable" description={loadError} actions={<Button variant="outline" onClick={() => void load()}>Retry</Button>} />
    )
  }
  if (!doc) {
    return (
      <EmptyState title="Loading screen…" />
    )
  }

  const rootChildren =
    doc.root.type === "group" ? doc.root.children : []

  // Numeric readings may still show the last frame. Mark the whole
  // surface when the scan expires, even while its SSE link stays open.
  const stale = snapshot != null && !snapshotFresh

  return (
    <div className="relative flex h-full min-h-0 min-w-0 flex-col bg-muted">
      <div className="flex min-h-10 shrink-0 flex-wrap items-center justify-between gap-2 border-b border-border bg-background px-3 py-1" role="group" aria-label="Canvas view controls">
        <span className="text-xs text-muted-foreground">
          {mode === "operate" ? "Live controls · layout locked" : "Edit layout · controls disabled"}
          {stale && <span className="ml-2 text-warn">
            {connected ? "Live feedback stale · waiting for a fresh scan" : "Live connection lost · values frozen"}
          </span>}
        </span>
        <div className="flex flex-wrap items-center gap-1 [&_button]:min-h-11 [&_button]:min-w-11 [&_button[aria-pressed=true]]:bg-accent [&_button[aria-pressed=true]]:ring-1 [&_button[aria-pressed=true]]:ring-inset [&_button[aria-pressed=true]]:ring-input">
          {mode === "operate" && (
            <Button size="sm" variant="ghost" aria-pressed={controlsView} onClick={() => setZoom("controls")}
              title="Show controls and readings at touch size">Controls</Button>
          )}
          <Button size="sm" variant="ghost" aria-pressed={fitSelected} onClick={() => setZoom("fit")}
            title="Fit the whole screen">Fit</Button>
          <Button size="sm" variant="ghost" aria-pressed={zoom === 1} onClick={() => setZoom(1)}
            title="Actual size · scroll to pan">100%</Button>
          {!controlsView && (
            <>
              <Button size="icon-sm" variant="ghost" aria-label="Zoom out" disabled={scale <= 0.1}
                onClick={() => setZoom(Math.max(0.1, Math.round((scale - 0.1) * 10) / 10))}>−</Button>
              <span className="min-w-10 text-center font-mono text-xs" aria-label="Canvas zoom">{Math.round(scale * 100)}%</span>
              <Button size="icon-sm" variant="ghost" aria-label="Zoom in" disabled={scale >= 2}
                onClick={() => setZoom(Math.min(2, Math.round((scale + 0.1) * 10) / 10))}>+</Button>
            </>
          )}
        </div>
      </div>
      <div ref={wrapRef} data-testid="hmi-viewport" className="relative min-h-0 min-w-0 flex-1 overflow-auto p-3" onPointerMove={onPointerMove} onPointerUp={onPointerUp}
        onClick={event => { if (event.target === event.currentTarget) onSelect(null) }}>
        <div data-testid="hmi-footprint" className="relative mx-auto" style={controlsView ? undefined : { width: doc.grid.w * scale, height: doc.grid.h * scale, overflow: "hidden" }}>
          <div data-testid="hmi-screen" className={cn(controlsView ? "hmi-controls-view" : "absolute left-0 top-0 origin-top-left bg-hmi-canvas", stale && "opacity-60")}
            style={controlsView ? undefined : { width: doc.grid.w, height: doc.grid.h, transform: `scale(${scale})` }}
            onClick={event => { if (event.target === event.currentTarget) onSelect(null) }}>
        {controlsView && <p className="hmi-controls-empty text-sm text-muted-foreground">This screen has no controls or readings. Choose Fit to see the diagram.</p>}
        {rootChildren.map((n) => (
          <CanvasNode
            key={n.id}
            node={n}
            doc={doc}
            snapshot={snapshot}
            snapshotFresh={snapshotFresh}
            spawn={spawnRef.current}
            selected={selected}
            mode={mode}
            controlsView={controlsView}
            dragPos={dragPos}
            historyRef={historyRef}
            onPointerDown={onNodePointerDown}
            onAction={requestAction}
          />
        ))}
        {/* Spawn overlays — the dashed sketch frame + glow live outside
            the element so they're visible while it is still fading in.
            Coordinates are accumulated to canvas space: a node inside a
            nested group carries group-relative x/y. */}
        {!controlsView && [...spawnRef.current.entries()].map(([id, sp]) => {
          const hit = findNodeAbs(doc.root, id, 0, 0)
          if (!hit) return null
          const { node: n, x, y } = hit
          return (
            <div
              key={`spawn-${id}`}
              className="hmi-spawn-overlay"
              style={{
                left: x,
                top: y,
                width: n.w > 0 ? n.w : 120,
                height: n.h > 0 ? n.h : 32,
                ...({ "--spawn-delay": `${sp.order * SPAWN_STAGGER_MS}ms` } as React.CSSProperties),
              }}
            />
          )
        })}
          </div>
        </div>
      </div>

      {pending && mode === "operate" && (
        <ConfirmCard
          pending={pending}
          onCancel={() => setPending(null)}
          onConfirm={() => {
            if (mode !== "operate") return
            const p = pending
            setPending(null)
            void performWrite(p)
          }}
        />
      )}
      {actionError && (
        <div role="alert" className="shrink-0 border-t border-destructive/30 bg-background px-4 py-2 text-xs text-destructive">
          {actionError}
        </div>
      )}
    </div>
  )
}

// One node. Split out so a snapshot tick re-renders the tree cheaply —
// the components are small and the tree is tens of nodes, so plain
// rendering is fine at 10 Hz; memoization can come with evidence.
function CanvasNode({
  node,
  doc,
  snapshot,
  snapshotFresh,
  spawn,
  selected,
  mode,
  controlsView,
  dragPos,
  historyRef,
  onPointerDown,
  onAction,
}: {
  node: HmiNode
  doc: HmiDoc
  snapshot: ReturnType<typeof useLastSnapshot>
  snapshotFresh: boolean
  spawn: Map<string, { until: number; order: number }>
  selected: string | null
  mode: CanvasMode
  controlsView: boolean
  dragPos: { id: string; x: number; y: number } | null
  historyRef: React.MutableRefObject<Map<string, TimedSample[]>>
  onPointerDown: (n: HmiNode, e: React.PointerEvent) => void
  onAction: (nodeId: string, action: HmiAction, value?: number) => void
}) {
  const host = useHmiHost()
  const feedbackId = useId()
  const pos =
    dragPos && dragPos.id === node.id
      ? { x: dragPos.x, y: dragPos.y }
      : { x: node.x, y: node.y }
  const spawning = spawn.get(node.id)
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

  const feedbackKey = node.type === "symbol"
    ? symbolStateBindKey(node.symbol, node.bind)
    : node.type === "button" && node.bind["on"] !== undefined ? "on" : undefined
  const feedback = feedbackKey === undefined
    ? undefined
    : resolveStateFeedback(snapshot, node.bind[feedbackKey], snapshotFresh)
  const feedbackNotice = feedback === "unknown" ? "Unknown" : feedback === "stale" ? "Stale" : null
  const feedbackDescription = feedbackNotice ? feedbackId : undefined
  const compactFeedback = !controlsView && (node.w || 48) < 80
  const inlineFeedback =
    !controlsView && node.type === "symbol" && (node.symbol === "indicator" || node.symbol === "switch")
  const feedbackBadge = feedbackNotice ? (
    <span id={feedbackId} data-hmi-feedback-notice={feedback} title={`Feedback ${feedbackNotice.toLowerCase()}`}
      className={cn(
        "pointer-events-none z-10 inline-flex shrink-0 items-center rounded-[3px] border px-1 font-mono text-[10px] leading-[14px]",
        !inlineFeedback && (!controlsView || node.type === "button") && "absolute left-0 top-0",
        feedback === "stale"
          ? "border-hmi-warn/50 bg-hmi-warn-soft text-foreground"
          : "border-hmi-line bg-hmi-surface text-foreground",
      )}>
      {compactFeedback && (
        feedback === "stale" ? <Clock aria-hidden="true" className="size-[11px]" /> : <span aria-hidden="true">?</span>
      )}
      <span className={compactFeedback ? "sr-only" : undefined}>{feedbackNotice}</span>
    </span>
  ) : null
  const body = renderKind(
    node,
    snapshot,
    historyRef,
    onAction,
    host,
    mode,
    feedback,
    feedbackDescription,
    inlineFeedback ? feedbackBadge : undefined,
  )
  const boundNames = Object.values(node.bind).flatMap(b => b === undefined ? [] : [bindingVariable(b)])
  if (node.type === "trend") boundNames.push(...node.series.map(s => s.variable))
  const staleInputs = [...new Set(boundNames.flatMap(name => {
    const input = snapshotVariable(snapshot, name)?.input
    return input?.stale ? [`${input.device}/${input.channel}`] : []
  }))]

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
      data-hmi-geometry={node.type === "shape" || (node.type === "symbol" && !tapAction) || undefined}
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
        !controlsView && spawning !== undefined && "hmi-spawn",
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
        ...(spawning !== undefined
          ? ({ "--spawn-delay": `${spawning.order * SPAWN_STAGGER_MS}ms` } as React.CSSProperties)
          : {}),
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
      {controlsView && node.type === "symbol" && tapAction && <span className="text-sm">{String(node.props.label ?? node.id)}</span>}
      {!inlineFeedback && feedbackBadge}
      {staleInputs.length > 0 && <span className="pointer-events-none absolute left-0 top-full z-10 max-w-full truncate rounded-[3px] border border-hmi-warn/50 bg-hmi-warn-soft px-1 text-[10px] text-foreground"
        title={`Last-known input, not live feedback: ${staleInputs.join(", ")}`}>Stale · {staleInputs.join(", ")}</span>}
      {node.type === "group" &&
        node.children.map((c) => (
          <CanvasNode
            key={c.id}
            node={c}
            doc={doc}
            snapshot={snapshot}
            snapshotFresh={snapshotFresh}
            spawn={spawn}
            selected={selected}
            mode={mode}
            controlsView={controlsView}
            dragPos={dragPos}
            historyRef={historyRef}
            onPointerDown={onPointerDown}
            onAction={onAction}
          />
        ))}
    </div>
  )
}

function renderKind(
  node: HmiNode,
  snapshot: ReturnType<typeof useLastSnapshot>,
  historyRef: React.MutableRefObject<Map<string, TimedSample[]>>,
  onAction: (nodeId: string, action: HmiAction, value?: number) => void,
  host: HmiHost,
  mode: CanvasMode,
  feedback: StateFeedback | undefined,
  feedbackDescription: string | undefined,
  feedbackBadge: ReactNode,
) {
  switch (node.type) {
    case "group":
      return null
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
            className="ml-auto whitespace-nowrap font-mono text-[13px] font-medium tabular-nums text-foreground"
            style={liveColor ? { color: cssColor(liveColor) } : undefined}
          >
            {display ?? "—"}
            {node.unit && (
              <span className="ml-1 text-[10px] font-normal text-hmi-text-muted">
                {node.unit}
              </span>
            )}
          </span>
        </div>
      )
    }
    case "symbol": {
      const live: SymbolLive = {}
      for (const [k, b] of Object.entries(node.bind)) {
        live[k] = b === undefined ? null : resolveBinding(snapshot, b)
      }
      const colorB = node.bind["color"]
      const liveColor =
        colorB !== undefined ? colorBinding(snapshot, colorB) : null
      const valueBind = node.bind["value"]
      const history =
        node.symbol === "sparkline" && valueBind !== undefined
          ? windowSlice(
              historyRef.current.get(bindingVariable(valueBind)) ?? [],
              SPARKLINE_WINDOW_S,
            ).map((p) => p.v)
          : undefined
      return (
        <HmiSymbol
          symbol={node.symbol}
          w={node.w || 48}
          h={node.h || 48}
          live={live}
          props={node.props}
          feedback={feedback}
          feedbackBadge={feedbackBadge}
          liveColor={liveColor}
          history={history}
        />
      )
    }
    case "trend": {
      const series: TrendSeries[] = node.series.map((s, i) => {
        const buf = windowSlice(
          historyRef.current.get(s.variable) ?? [],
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
      return (
        <AlarmList host={host} maxRows={node.max_rows} operate={mode === "operate"} />
      )
    case "button": {
      // Optional state feedback: with `bind.on` the button lights while
      // the bound value is truthy (the indicator's lit treatment), so a
      // toggle shows the state it controls. `bind.enable` gates the
      // control: 0 (or no live data — same refusal posture as the write
      // resolver) renders it disabled, the context-dependent-controls
      // lever from RFC #33-C4.
      const lit = feedback === "on"
      const enBind = node.bind["enable"]
      const disabled =
        (enBind !== undefined && !resolveOn(snapshot, enBind)) ||
        (host.writesBlocked != null && nodeWrites(node))
      return (
        <button
          type="button"
          disabled={disabled}
          aria-describedby={feedbackDescription}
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
      return <InputNode node={node} snapshot={snapshot} onAction={onAction} />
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
      // line / polyline: draw through the points within the node box.
      const pts =
        node.points.length >= 2
          ? node.points
          : ([[0, 0], [node.w || 100, node.h || 0]] as [number, number][])
      const path = pts.map(([x, y], i) => `${i === 0 ? "M" : "L"}${x} ${y}`).join(" ")
      return (
        <svg
          width={node.w || 100}
          height={Math.max(node.h, 8)}
          className="overflow-visible"
        >
          <path
            d={path}
            className={cn("fill-none", !stroke && "stroke-hmi-line")}
            style={stroke ? { stroke: cssColor(stroke) } : undefined}
            strokeWidth={strokeW ?? 3}
            strokeDasharray={dash ?? undefined}
            strokeLinecap="round"
          />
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
}: {
  node: Extract<HmiNode, { type: "input" }>
  snapshot: ReturnType<typeof useLastSnapshot>
  onAction: (nodeId: string, action: HmiAction, value?: number) => void
}) {
  const host = useHmiHost()
  const [text, setText] = useState("")
  const commit = node.action["commit"]
  const b = node.bind["value"]
  // Display resolution (not resolveBinding): the placeholder echoes the
  // current value, which may legitimately be text (STRING var).
  const current = b !== undefined ? displayBinding(snapshot, b) : null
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
        aria-label={node.label || (b === undefined ? node.id : bindingVariable(b))}
        disabled={disabled}
        onChange={(e) => setText(e.target.value)}
        onClick={(e) => e.stopPropagation()}
        onPointerDown={(e) => e.stopPropagation()}
        onKeyDown={(e) => {
          if (e.key === "Enter" && commit && !disabled) {
            // Number("") is 0, not NaN — an empty field must not commit.
            e.preventDefault()
            const v = parseCommitText(text)
            if (v !== null) onAction(node.id, commit, v)
            setText("")
          }
        }}
        placeholder={current == null ? "—" : String(current)}
        className={cn(
          "h-full min-w-0 flex-1 rounded-[4px] border border-hmi-line/60 bg-hmi-surface px-2 text-right font-mono text-[12px] tabular-nums text-foreground outline-none transition-colors placeholder:text-hmi-text-muted hover:border-hmi-line-strong focus:border-ring focus:ring-2 focus:ring-ring/25",
          disabled && "cursor-not-allowed opacity-40",
        )}
      />
      {node.unit && (
        <span className="font-mono text-[10px] text-hmi-text-muted">
          {node.unit}
        </span>
      )}
    </div>
  )
}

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

function AlarmBar({ host }: { host: HmiHost }) {
  const [state, setState] = useState<HmiRuntimeState | null>(null)
  const [failedPolls, setFailedPolls] = useState(0)
  useEffect(() => {
    let cancelled = false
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
    }
    void tick()
    const id = setInterval(tick, 2000)
    return () => {
      cancelled = true
      clearInterval(id)
    }
  }, [host])
  const health = derivePanelHealth(state, failedPolls)
  const tone = ALARM_TONES[health.tone]
  return (
    <div
      className={cn(
        "flex h-full w-full items-center gap-2.5 rounded-[4px] border px-3 font-mono tracking-[0.01em]",
        tone.bar,
      )}
    >
      <PriorityMark shape={tone.mark} />
      <span className="truncate">{health.text}</span>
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

function AlarmList({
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
    }
    void tick()
    const id = setInterval(tick, 2000)
    return () => {
      cancelled = true
      clearInterval(id)
    }
  }, [host])

  const ack = async (id: string) => {
    if (!operate || acking) return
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
                {operate && !a.acked && (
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

function ConfirmCard({
  pending,
  onCancel,
  onConfirm,
}: {
  pending: PendingConfirm
  onCancel: () => void
  onConfirm: () => void
}) {
  const summary = confirmSummary(pending.action, pending.write)
  // The card interrupts the operator's flow, so their keyboard must
  // land IN it: focus starts on Cancel (the safe answer — Enter never
  // fires a plant write by accident) and Escape dismisses.
  const cancelRef = useRef<HTMLButtonElement | null>(null)
  const triggerRef = useRef(document.activeElement)
  return (
    <Dialog open onOpenChange={open => { if (!open) onCancel() }}>
      <DialogContent showCloseButton={false} className="sm:max-w-sm"
        onOpenAutoFocus={event => { event.preventDefault(); cancelRef.current?.focus() }}
        onCloseAutoFocus={event => {
          event.preventDefault()
          const trigger = triggerRef.current
          if (trigger instanceof HTMLElement && trigger.isConnected) trigger.focus()
        }}>
        <DialogTitle>Confirm action</DialogTitle>
        <DialogDescription className="break-words font-mono text-sm text-foreground">{summary}</DialogDescription>
        <div className="flex justify-end gap-2">
          <Button ref={cancelRef} variant="outline" className="min-h-11" onClick={onCancel}>Cancel</Button>
          <Button className="min-h-11" onClick={onConfirm}>Confirm</Button>
        </div>
      </DialogContent>
    </Dialog>
  )
}

// ---- small pure helpers -------------------------------------------

export function findNode(root: HmiNode, id: string): HmiNode | null {
  if (root.id === id) return root
  if (root.type === "group") {
    for (const c of root.children) {
      const hit = findNode(c, id)
      if (hit) return hit
    }
  }
  return null
}

/** Same lookup as findNode, but accumulating group offsets into canvas
 *  coordinates (spawn overlays render at the root layer). */
function findNodeAbs(
  n: HmiNode,
  id: string,
  baseX: number,
  baseY: number,
): { node: HmiNode; x: number; y: number } | null {
  const ax = baseX + n.x
  const ay = baseY + n.y
  if (n.id === id) return { node: n, x: ax, y: ay }
  if (n.type === "group") {
    for (const c of n.children) {
      const hit = findNodeAbs(c, id, ax, ay)
      if (hit) return hit
    }
  }
  return null
}

/** Retention window a sparkline keeps for its bound variable. */
const SPARKLINE_WINDOW_S = 120

/** Per-variable retention window: the max `window_s` among the trend
 *  nodes referencing it, plus SPARKLINE_WINDOW_S for every sparkline's
 *  `value` bind (one shared buffer serves them all). */
function trendWindows(doc: HmiDoc): Map<string, number> {
  const out = new Map<string, number>()
  const bump = (v: string, w: number) =>
    out.set(v, Math.max(out.get(v) ?? 0, w))
  const walk = (n: HmiNode) => {
    if (n.type === "trend") {
      for (const s of n.series) bump(s.variable, n.window_s)
    }
    if (n.type === "symbol" && n.symbol === "sparkline") {
      const b = n.bind["value"]
      if (b !== undefined) bump(bindingVariable(b), SPARKLINE_WINDOW_S)
    }
    if (n.type === "group") n.children.forEach(walk)
  }
  walk(doc.root)
  return out
}
