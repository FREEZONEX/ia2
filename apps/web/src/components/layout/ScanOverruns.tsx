import { useCallback, useRef, useState } from "react"

type Status = {
  scan_overruns?: bigint | number | null
  scan_count: bigint | number
  mode?: { kind: string } | null
}
type Sample = { at: number; total: number; scan: number }
type Observation = { total: number; delta?: number; seconds?: number }

/** Observe the runtime counter using existing status polls. A gap, a new run
 * or a paused scan loop ends the window; old runtimes may omit the counter. */
export function useScanOverruns() {
  const history = useRef<{ source: string; samples: Sample[] }>({ source: "", samples: [] })
  const [observation, setObservation] = useState<Observation | null>(null)

  const observe = useCallback((status: Status | null, source = "") => {
    const at = performance.now()
    const samples = history.current.samples
    const last = samples.at(-1)
    const total = Number(status?.scan_overruns)
    const scan = Number(status?.scan_count)
    const available = status?.scan_overruns != null && Number.isSafeInteger(total) && total >= 0
    const running = available && status?.mode?.kind === "running"
    if (!running || source !== history.current.source || (last &&
      (total < last.total || scan < last.scan || at - last.at > 5000))) {
      samples.length = 0
    }
    history.current.source = source
    if (!running) {
      setObservation(available ? { total } : null)
      return
    }
    while (samples.length && at - samples[0].at > 60_000) samples.shift()
    samples.push({ at, total, scan })
    const first = samples[0]
    const seconds = (at - first.at) / 1000
    setObservation(seconds >= 0.5 ? { total, delta: total - first.total, seconds } : { total })
  }, [])
  return { observation, observe }
}

export function ScanOverruns({ observation }: { observation: Observation | null }) {
  // Silence = healthy: only surface overruns when deadlines are actually missed.
  if (!observation || (observation.total === 0 && !observation.delta)) return null
  const detail =
    observation.delta != null && observation.seconds != null
      ? `${observation.delta} in ${observation.seconds.toFixed(1)} s · ${observation.total.toLocaleString()} total`
      : `${observation.total.toLocaleString()} total`
  return (
    <span
      className="font-mono text-xs text-warn"
      aria-label="Scan overruns"
      title={`Scan overruns: ${detail}`}
    >
      {observation.total.toLocaleString()} {observation.total === 1 ? "overrun" : "overruns"}
    </span>
  )
}
