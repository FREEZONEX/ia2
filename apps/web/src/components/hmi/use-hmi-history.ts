import { useEffect, useRef, useState } from "react"
import { bindingNumber, bindingVariable, lookupVar } from "@/lib/hmi-binding"
import { historyToSamples, pushTimedHistory, seedTimedBuffer, type TimedSample } from "@/lib/var-history"
import type { HmiDoc } from "@/types/generated/HmiDoc"
import type { HmiNode } from "@/types/generated/HmiNode"
import type { VarSnapshot } from "@/types/generated/VarSnapshot"
import type { HmiHost } from "./host"

/** One timed buffer per variable, retained for the widest requested window. */
export function useHmiHistory(host: HmiHost, doc: HmiDoc | null, snapshot: VarSnapshot | null) {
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

  return historyRef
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
