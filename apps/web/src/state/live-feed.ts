/**
 * High-frequency runtime feed — the last VarSnapshot and the SSE link
 * state — kept OUTSIDE the RuntimeProvider context on purpose.
 *
 * Snapshots arrive at up to tens of Hz while a program runs. Anything
 * carried in the runtime context re-renders all of its consumers on
 * every change, and only four components actually read the snapshot
 * (Monitor + the three graphical editors' live overlays). A plain
 * singleton with `useSyncExternalStore` gives those four a cheap,
 * precise subscription and leaves every dialog, tree and toolbar
 * untouched by the firehose — same pattern as `agentActivityStore`.
 *
 * RuntimeProvider owns the SSE plumbing and WRITES here; components
 * READ via the hooks. Nothing else should import the store
 * directly for writes.
 */

import { useSyncExternalStore } from "react"

import type { VarSnapshot } from "@/types/generated/VarSnapshot"

type Listener = () => void

/** Floor of the operator-write freshness budget — UI policy, not a PLC
 *  or safety timeout. Fast projects never leave this floor: snapshots fan
 *  out at a fixed 10 Hz regardless of task period, so their observed
 *  advance gap is ~100 ms. */
export const ACTION_SNAPSHOT_BASE_BUDGET_MS = 2000

/** Hard ceiling on the widened budget. The window follows the runtime's
 *  own cadence, which means a DEGRADING scan would otherwise keep buying
 *  itself more tolerance — the failure this check exists to catch. Cap it
 *  so the self-reference stays bounded. */
export const ACTION_SNAPSHOT_MAX_BUDGET_MS = 30_000

/** How many observed scan gaps the budget covers. One would refuse on
 *  ordinary jitter; two tolerates a single late scan and no more. */
export const ACTION_BUDGET_SCAN_MULTIPLE = 2

/** Observed gaps kept for the median. Five lets the lower median outvote
 *  a dropped frame without smearing a real cadence change. */
const CADENCE_SAMPLES = 5

class LiveFeedStore {
  private snapshot: VarSnapshot | null = null
  private connected = false
  private progressedAt: number | null = null
  private scanGaps: number[] = []
  private reportedScanPeriodMs: number | null = null
  private generation = 0
  // One connection/run can contain several uninterrupted periods of fresh data.
  private freshnessGeneration = 0
  private snapshotListeners = new Set<Listener>()
  private connectedListeners = new Set<Listener>()
  private freshnessListeners = new Set<Listener>()
  private freshnessTimer: ReturnType<typeof setTimeout> | undefined

  // Keep the subscriptions separate so consumers can opt in to each signal.

  getSnapshot = (): VarSnapshot | null => this.snapshot
  getConnected = (): boolean => this.connected
  getGeneration = (): number => this.generation
  getFreshnessGeneration = (): number => this.freshnessGeneration

  /** The freshness window in force right now. A fixed window asks the
   *  wrong question: `scan_count` advances once per PLC scan, `interval_ms`
   *  has no upper bound, and on a 5 s-cycle project a 4 s-old value IS the
   *  current picture — there is nothing newer to have. So the floor widens
   *  to cover this runtime's own observed cadence, bounded by the cap.
   *
   *  Surface this wherever a widened window could surprise an operator: a
   *  tolerance that grows silently is a silent downgrade. */
  getActionBudgetMs = (): number => {
    const cadence = this.reportedScanPeriodMs ?? this.observedCadenceMs()
    if (cadence == null) return ACTION_SNAPSHOT_BASE_BUDGET_MS
    return Math.min(
      ACTION_SNAPSHOT_MAX_BUDGET_MS,
      Math.max(ACTION_SNAPSHOT_BASE_BUDGET_MS, cadence * ACTION_BUDGET_SCAN_MULTIPLE),
    )
  }

  /** Observed gaps are the FALLBACK, used only until the runtime states its
   *  own period. They are what a stalled stream inflates and what a
   *  degrading scan quietly widens; the reported number is neither, because
   *  it is configuration rather than measurement. */
  private observedCadenceMs(): number | null {
    if (this.scanGaps.length === 0) return null
    const sorted = [...this.scanGaps].sort((a, b) => a - b)
    // LOWER median: with two samples the smaller one wins, so a single
    // dropped frame or SSE hiccup cannot widen the window by itself.
    return sorted[Math.floor((sorted.length - 1) / 2)]
  }

  /** The runtime's own fastest task interval, from `/status`. Authoritative
   *  where it is available; older runtimes send nothing and keep the
   *  observed-cadence fallback. Pass `null` when unknown — never 0, which
   *  would pin the budget to the floor and reintroduce the bug. */
  // Async callers capture the generation BEFORE requesting status. A delayed
  // response from a previous connection/run must not widen the current budget.
  setScanPeriodMs = (ms: number | null | undefined, generation = this.generation): void => {
    if (generation !== this.generation) return
    const at = performance.now()
    const wasFresh = this.freshForMs(at) > 0
    this.reportedScanPeriodMs =
      typeof ms === "number" && Number.isFinite(ms) && ms > 0 ? ms : null
    // A wider budget can make a retained scan fresh again.
    if (!wasFresh && this.freshForMs(at) > 0) this.freshnessGeneration++
    this.notifyFreshness()
  }

  private freshForMs(at = performance.now()): number {
    if (!this.connected || this.progressedAt == null) return 0
    const age = at - this.progressedAt
    return age >= 0 ? Math.max(0, this.getActionBudgetMs() - age) : 0
  }

  /** Read at dispatch time, not from a React render's cached snapshot.
   *  A socket opening is insufficient; an advancing scan must arrive. */
  getFreshSnapshot = (): VarSnapshot | null =>
    this.freshForMs() > 0 ? this.snapshot : null

  getSnapshotFresh = (): boolean => this.getFreshSnapshot() !== null

  // A live socket can fall silent. Wake HMI readers at the same deadline
  // that getFreshSnapshot uses even when no further frames arrive.
  private notifyFreshness = (): void => {
    clearTimeout(this.freshnessTimer)
    this.freshnessTimer = undefined
    if (this.freshnessListeners.size === 0) return
    const remaining = this.freshForMs()
    if (remaining > 0) this.freshnessTimer = setTimeout(this.notifyFreshness, Math.ceil(remaining))
    this.freshnessListeners.forEach(l => l())
  }

  subscribeFreshness = (listener: Listener): (() => void) => {
    this.freshnessListeners.add(listener)
    this.notifyFreshness()
    return () => {
      this.freshnessListeners.delete(listener)
      if (this.freshnessListeners.size === 0) this.notifyFreshness()
    }
  }

  subscribeSnapshot = (l: Listener): (() => void) => {
    this.snapshotListeners.add(l)
    return () => {
      this.snapshotListeners.delete(l)
    }
  }

  subscribeConnected = (l: Listener): (() => void) => {
    this.connectedListeners.add(l)
    return () => {
      this.connectedListeners.delete(l)
    }
  }

  /** A new connection, a cleared feed or a restarted run is a different
   *  cadence. Never carry the old one across a generation bump — that
   *  would let one runtime's slowness widen the window for the next. */
  private resetCadence(): void {
    this.progressedAt = null
    this.scanGaps = []
    // A different runtime has a different period. Carrying the old one over
    // would widen the window for a target that never claimed it.
    this.reportedScanPeriodMs = null
  }

  /** One interval between observed scan advances. Units faster than the
   *  snapshot cadence share a frame, so this is the gap the freshness
   *  check actually measures, not the declared task period. */
  private recordScanGap(gap: number): void {
    if (!Number.isFinite(gap) || gap <= 0) return
    this.scanGaps.push(gap)
    if (this.scanGaps.length > CADENCE_SAMPLES) this.scanGaps.shift()
  }

  setSnapshot(snap: VarSnapshot | null): void {
    // Reject malformed payloads (e.g. truncated SSE frames) rather than letting
    // downstream `.vars` iterations throw during render.
    if (snap !== null && (typeof snap !== "object" || !Array.isArray(snap.vars))) {
      return
    }
    const previous = this.snapshot
    if (!snap) {
      this.resetCadence()
      this.generation++
    } else {
      const scan = Number(snap.scan_count)
      const stamp = Number(snap.timestamp_us)
      const valid = Number.isFinite(scan) && Number.isFinite(stamp) && scan > 0 && stamp > 0
      const restarted = previous != null &&
        (snap.run_id !== previous.run_id || scan < Number(previous.scan_count) || stamp < Number(previous.timestamp_us))
      if (restarted) {
        this.generation++
        this.resetCadence()
      }
      const advanced = previous == null || restarted ||
        (scan > Number(previous.scan_count) && stamp > Number(previous.timestamp_us))
      if (!valid || !this.connected) this.progressedAt = null
      else if (advanced) {
        const at = performance.now()
        // Check the old deadline before this advance renews it or changes
        // the observed cadence. A suspended tab can miss the expiry timer.
        if (this.freshForMs(at) === 0) this.freshnessGeneration++
        // Only measurable against a previous advance in the SAME run; an
        // invalid frame drops one sample rather than the whole cadence.
        if (this.progressedAt != null) this.recordScanGap(at - this.progressedAt)
        this.progressedAt = at
      }
    }
    this.snapshot = snap
    this.snapshotListeners.forEach((l) => l())
    this.notifyFreshness()
  }

  setConnected(up: boolean): void {
    if (this.connected === up) return
    this.connected = up
    this.resetCadence()
    this.generation++
    this.connectedListeners.forEach((l) => l())
    this.notifyFreshness()
  }
}

export const liveFeedStore = new LiveFeedStore()

/** Subscribe to changes of runtime identity without repainting on every frame. */
export function useRunId(): string | null | undefined {
  return useSyncExternalStore(liveFeedStore.subscribeSnapshot, () => {
    const frame = liveFeedStore.getSnapshot()
    return frame ? frame.run_id : null // undefined is an older runtime, null means no frame yet
  })
}

/** Last VarSnapshot from the running program (server or attached edge),
 *  `null` when nothing has run yet or the project was closed. */
export function useLastSnapshot(freshOnly = false): VarSnapshot | null {
  // Freshness listeners also receive each frame and wake on expiry.
  return useSyncExternalStore(
    freshOnly ? liveFeedStore.subscribeFreshness : liveFeedStore.subscribeSnapshot,
    freshOnly ? liveFeedStore.getFreshSnapshot : liveFeedStore.getSnapshot,
  )
}

/** Is the SSE event stream to the server currently up? */
export function useConnected(): boolean {
  return useSyncExternalStore(
    liveFeedStore.subscribeConnected,
    liveFeedStore.getConnected,
  )
}

/** Whether the last snapshot is within the live scan's freshness budget. */
export function useSnapshotFresh(): boolean {
  return useSyncExternalStore(liveFeedStore.subscribeFreshness, liveFeedStore.getSnapshotFresh)
}
