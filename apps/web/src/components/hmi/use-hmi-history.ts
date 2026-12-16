import { useEffect, useMemo, useState } from "react"
import { bindingNumber, bindingVariable, lookupVar } from "@/lib/hmi-binding"
import { backfillTrends, pushTimedHistory, type TimedSample } from "@/lib/var-history"
import type { HmiDoc } from "@/types/generated/HmiDoc"
import type { HmiNode } from "@/types/generated/HmiNode"
import type { VarSnapshot } from "@/types/generated/VarSnapshot"
import type { HmiHost } from "./host"

/** One timed buffer per variable, retained for the widest requested window. */
export function useHmiHistory(host: HmiHost, doc: HmiDoc | null, snapshot: VarSnapshot | null) {
  const runId = snapshot?.run_id
  // Replace the buffers before rendering the first frame of a new run.
  // Its timestamp can be greater than the last one seen before reconnect.
  const history = useMemo(() => ({
    samples: new Map<string, TimedSample[]>(),
    last: null as VarSnapshot | null,
  }), [host, runId])
  const [, bumpSeed] = useState(0)
  // Memoize the trend/sparkline variable window map per doc instead of
  // re-walking the whole HMI tree on every 10 Hz snapshot tick.
  const windows = useMemo(() => (doc ? trendWindows(doc) : null), [doc])

  // Prune variables no longer referenced by the active HMI screen.
  useEffect(() => {
    if (!windows || windows.size === 0) {
      history.samples.clear()
      history.last = null
      return
    }
    for (const key of history.samples.keys()) {
      if (!windows.has(key)) history.samples.delete(key)
    }
  }, [history, windows])

  useEffect(() => {
    if (!snapshot || !windows || windows.size === 0) return
    if (snapshot.timestamp_us <= 0n) return
    if (history.last !== null && snapshot.timestamp_us < history.last.timestamp_us) {
      history.samples.clear()
    }
    history.last = snapshot
    const t = Number(snapshot.timestamp_us) / 1e6
    for (const [name, windowS] of windows) {
      const found = lookupVar(snapshot, name)
      const parsed = found ? bindingNumber(found.raw, found.type_name, found.numeric) : NaN
      const n = Number.isFinite(parsed) ? parsed : null
      let buf = history.samples.get(name)
      if (!buf) {
        buf = []
        history.samples.set(name, buf)
      }
      pushTimedHistory(buf, t, n, windowS)
    }
  }, [snapshot, windows, history])

  useEffect(() => {
    if (!history.last || !windows?.size) return
    const request = new AbortController()
    void backfillTrends(host.history, history.last, windows, history.samples, request.signal)
      .then(changed => { if (changed) bumpSeed(n => n + 1) })
    return () => request.abort()
  }, [windows, host, history])

  return history.samples
}

/** Retention window a sparkline keeps for its bound variable. */
export const SPARKLINE_WINDOW_S = 120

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
