import { memo, useEffect, useMemo, useRef, useState } from "react"
import { sampleSegments } from "@/lib/var-history"

/** One plotted sample. `t` (seconds, snapshot time base) places the
 *  point on the time axis; without it the series falls back to uniform
 *  index spacing. `lo`/`hi` draw a min/max band under the line (history
 *  buckets carry them; live single samples leave them undefined). */
export type TrendPoint = { t?: number; v: number | null; lo?: number; hi?: number }

export type TrendSeries = {
  name: string
  points: TrendPoint[]
  color: string
  binary: boolean
}

type Props = {
  series: TrendSeries[]
  height?: number
  /** Fill an authored HMI node without allowing legend/axes to escape. */
  fit?: boolean
  /** X-axis span in seconds; the newest sample anywhere pins the right
   *  edge, `windowS` earlier pins the left. Only affects timed series. */
  windowS?: number
  initiallyShared?: boolean
}

const W = 1000
const PAD_L = 52
const PAD_TOP = 8
const PAD_BOTTOM = 22
const Y_INSET = 2

/**
 * Hand-rolled multi-line trend for pinned / bound variables.
 *
 * Plot geometry is memoized independently from the hover scrubber so pointer
 * movement across the chart never rebuilds SVG polylines, and hover lookup
 * uses O(log N) binary search over monotonic timestamps.
 */
export const TrendChart = memo(function TrendChart({
  series,
  height = 130,
  fit = false,
  windowS,
  initiallyShared = false,
}: Props) {
  const [shared, setShared] = useState(initiallyShared)
  const [hoverFrac, setHoverFrac] = useState<number | null>(null)
  const containerRef = useRef<HTMLDivElement | null>(null)
  const legendRef = useRef<HTMLDivElement | null>(null)
  const [fittedHeight, setFittedHeight] = useState(height)
  const rafRef = useRef<number | null>(null)

  useEffect(() => {
    if (!fit || !containerRef.current || !legendRef.current) return
    const container = containerRef.current
    const legend = legendRef.current
    const measure = () => setFittedHeight(Math.max(1, container.clientHeight - legend.offsetHeight))
    measure()
    const observer = new ResizeObserver(measure)
    observer.observe(container)
    observer.observe(legend)
    return () => observer.disconnect()
  }, [fit, series.length])

  useEffect(() => () => {
    if (rafRef.current !== null) cancelAnimationFrame(rafRef.current)
  }, [])

  const chartHeight = fit ? fittedHeight : height
  const plotH = Math.max(10, chartHeight - PAD_TOP - PAD_BOTTOM)

  const model = useMemo(() => {
    let anyTimed = false
    let tEnd = -Infinity
    let tMinData = Infinity
    for (const s of series) {
      for (const p of s.points) {
        if (p.t !== undefined) {
          anyTimed = true
          if (p.t > tEnd) tEnd = p.t
          if (p.t < tMinData) tMinData = p.t
        }
      }
    }
    const timed = anyTimed && Number.isFinite(tEnd)
    const observedSpan = timed ? Math.max(0, tEnd - tMinData) : 0
    // When a brand-new run has only a few seconds of samples inside a 300s
    // window, adaptively expand the visible span from 15s up to `windowS` so
    // fresh data fills the chart legibly instead of bunching on the far right.
    const span =
      windowS != null && windowS > 0
        ? timed && observedSpan > 0.5 && observedSpan < windowS
          ? Math.min(windowS, Math.max(15, observedSpan * 1.12))
          : windowS
        : timed
          ? Math.max(1, observedSpan)
          : null
    const tStart = timed ? (span != null ? tEnd - span : tMinData) : null
    const tRange = timed && tStart != null ? Math.max(1e-9, tEnd - tStart) : 1

    const ranges = series.map(seriesRange)
    const sharedRange = ranges.reduce<[number, number]>(
      (acc, r) => [Math.min(acc[0], r[0]), Math.max(acc[1], r[1])],
      [Infinity, -Infinity],
    )
    if (!Number.isFinite(sharedRange[0])) {
      sharedRange[0] = 0
      sharedRange[1] = 1
    }
    if (sharedRange[0] === sharedRange[1]) sharedRange[1] = sharedRange[0] + 1

    const labeledRange: [number, number] | null = shared
      ? sharedRange
      : series.length === 1
        ? ranges[0]
        : null
    const yTicks = labeledRange ? axisTicks(labeledRange) : []

    return { timed, tEnd, tStart, tRange, ranges, sharedRange, labeledRange, yTicks }
  }, [series, windowS, shared])

  if (series.length === 0) {
    return (
      <div
        className="flex min-h-0 items-center justify-center overflow-hidden text-xs text-muted-foreground"
        style={{ height: fit ? "100%" : height }}
      >
        No variables to trend.
      </div>
    )
  }

  const { timed, tEnd, tStart, tRange, ranges, sharedRange, labeledRange, yTicks } = model

  const toY = ([mn, mx]: [number, number], v: number): number =>
    Y_INSET + (1 - (v - mn) / (mx - mn)) * (plotH - 2 * Y_INSET)

  const xFracOf = (s: TrendSeries, i: number): number => {
    const p = s.points[i]
    if (timed && tStart != null && p.t !== undefined) {
      return clamp((p.t - tStart) / tRange, 0, 1)
    }
    return s.points.length > 1 ? i / (s.points.length - 1) : 1
  }

  // O(log N) binary search over monotonically ordered x-coordinates.
  const nearestIndex = (s: TrendSeries, frac: number): number => {
    const n = s.points.length
    if (n <= 1) return n - 1
    let lo = 0
    let hi = n - 1
    while (lo < hi) {
      const mid = (lo + hi) >> 1
      if (xFracOf(s, mid) < frac) lo = mid + 1
      else hi = mid
    }
    if (lo > 0) {
      const dPrev = Math.abs(xFracOf(s, lo - 1) - frac)
      const dCur = Math.abs(xFracOf(s, lo) - frac)
      if (dPrev < dCur) return lo - 1
    }
    return lo
  }

  const readings = series.map((s) => {
    const index = hoverFrac === null ? s.points.length - 1 : nearestIndex(s, hoverFrac)
    return s.points[index]?.v
  })
  const hoverTimeLabel =
    hoverFrac != null && timed && tStart != null
      ? relTime(tStart + hoverFrac * tRange - tEnd)
      : null

  function inspect(event: React.PointerEvent<HTMLDivElement>) {
    const rect = event.currentTarget.getBoundingClientRect()
    if (rect.width <= 0) return
    const next = clamp((event.clientX - rect.left) / rect.width, 0, 1)
    if (event.type === "pointerup") {
      if (rafRef.current !== null) {
        cancelAnimationFrame(rafRef.current)
        rafRef.current = null
      }
      setHoverFrac(next)
      return
    }
    if (rafRef.current !== null) cancelAnimationFrame(rafRef.current)
    rafRef.current = requestAnimationFrame(() => {
      rafRef.current = null
      setHoverFrac(next)
    })
  }

  return (
    <div ref={containerRef} className={fit ? "h-full min-h-0 min-w-0 select-none overflow-hidden" : "min-w-0 select-none"}>
      {/* Legend + hover readout + scale toggle */}
      <div ref={legendRef} className="flex flex-wrap items-center gap-x-4 gap-y-1 px-1 pb-2 text-xs">
        {series.map((s, i) => {
          const val = readings[i]
          const [mn, mx] = ranges[i]
          return (
            <div key={s.name} className="flex min-w-0 flex-wrap items-center gap-1.5 [overflow-wrap:anywhere]">
              <span
                className="inline-block size-2 rounded-full"
                style={{ background: s.color }}
              />
              <span className="font-mono text-foreground">{s.name}</span>
              <span className="font-mono tabular-nums text-muted-foreground">
                {val == null ? "—" : fmtVal(val)}
              </span>
              {!shared && series.length > 1 && (
                <span className="font-mono tabular-nums text-muted-foreground/50">
                  ({fmtVal(mn)}–{fmtVal(mx)})
                </span>
              )}
            </div>
          )
        })}
        <div className="ml-auto flex items-center gap-2">
          {hoverTimeLabel && (
            <span className="font-mono tabular-nums text-muted-foreground/70">
              @ {hoverTimeLabel}
            </span>
          )}
          <button
            type="button"
            onClick={() => setShared((v) => !v)}
            title={
              shared
                ? "Shared Y scale — click for per-series auto-scaling"
                : "Per-series Y scale — click to share one scale"
            }
            className="rounded border border-border bg-card px-1.5 py-0.5 font-mono text-xs text-muted-foreground hover:text-foreground"
          >
            {shared ? "shared" : "per-series"}
          </button>
        </div>
      </div>

      {/* Chart area: Y gutter + memoized plot + independent hover cursor overlay */}
      <div className="flex" style={{ height: chartHeight }}>
        <div className="relative shrink-0" style={{ width: PAD_L }}>
          {yTicks.map((tick) => (
            <span
              key={tick}
              className="absolute right-1 -translate-y-1/2 font-mono text-xs tabular-nums text-muted-foreground/70"
              style={{ top: PAD_TOP + toY(labeledRange!, tick) }}
            >
              {fmtVal(tick)}
            </span>
          ))}
          {!labeledRange && (
            <span
              className="absolute right-1 font-mono text-xs text-muted-foreground/40"
              style={{ top: PAD_TOP }}
            >
              auto
            </span>
          )}
        </div>

        <div
          role="slider"
          tabIndex={0}
          aria-label="Inspect trend"
          aria-valuemin={0}
          aria-valuemax={100}
          aria-valuenow={Math.round((hoverFrac ?? 1) * 100)}
          aria-valuetext={[hoverTimeLabel ?? (hoverFrac === null ? "Latest sample" : undefined),
            ...series.map((s, i) => `${s.name} ${readings[i] == null ? "unavailable" : fmtVal(readings[i])}`),
          ].filter(Boolean).join(", ")}
          className="relative min-w-0 flex-1 focus-visible:outline-2 focus-visible:outline-ring"
          onPointerMove={(event) => {
            if (event.pointerType === "mouse") inspect(event)
          }}
          onPointerUp={inspect}
          onPointerLeave={(event) => {
            if (event.pointerType === "mouse") {
              if (rafRef.current !== null) {
                cancelAnimationFrame(rafRef.current)
                rafRef.current = null
              }
              setHoverFrac(null)
            }
          }}
          onKeyDown={(event) => {
            const position = hoverFrac ?? 1
            const next = {
              ArrowLeft: position - 0.01,
              ArrowRight: position + 0.01,
              ArrowDown: position - 0.01,
              ArrowUp: position + 0.01,
              Home: 0,
              End: 1,
            }[event.key]
            if (next === undefined) return
            event.preventDefault()
            setHoverFrac(clamp(next, 0, 1))
          }}
        >
          <TrendPlotSvg
            series={series}
            plotH={plotH}
            shared={shared}
            ranges={ranges}
            sharedRange={sharedRange}
            labeledRange={labeledRange}
            yTicks={yTicks}
            timed={timed}
            tStart={tStart}
            tRange={tRange}
          />

          {/* Lightweight hover cursor line isolated from plot SVG geometry */}
          {hoverFrac != null && (
            <div
              className="pointer-events-none absolute w-px bg-foreground/35"
              style={{
                left: `${hoverFrac * 100}%`,
                top: PAD_TOP,
                height: plotH,
              }}
            />
          )}

          {/* X-axis relative-time ticks */}
          {timed && (
            <div
              className="absolute inset-x-0 flex justify-between font-mono text-xs tabular-nums text-muted-foreground/60"
              style={{ bottom: 0, height: PAD_BOTTOM }}
            >
              {[0, 0.5, 1].map((f) => (
                <span key={f}>
                  {f === 1 ? "now" : relTime(tStart! + f * tRange - tEnd)}
                </span>
              ))}
            </div>
          )}
        </div>
      </div>
    </div>
  )
})

const TrendPlotSvg = memo(function TrendPlotSvg({
  series,
  plotH,
  shared,
  ranges,
  sharedRange,
  labeledRange,
  yTicks,
  timed,
  tStart,
  tRange,
}: {
  series: TrendSeries[]
  plotH: number
  shared: boolean
  ranges: [number, number][]
  sharedRange: [number, number]
  labeledRange: [number, number] | null
  yTicks: number[]
  timed: boolean
  tStart: number | null
  tRange: number
}) {
  const scaleOf = (idx: number): [number, number] => (shared ? sharedRange : ranges[idx])
  const toY = ([mn, mx]: [number, number], v: number): number =>
    Y_INSET + (1 - (v - mn) / (mx - mn)) * (plotH - 2 * Y_INSET)
  const xFracOf = (s: TrendSeries, i: number): number => {
    const p = s.points[i]
    if (timed && tStart != null && p.t !== undefined) {
      return clamp((p.t - tStart) / tRange, 0, 1)
    }
    return s.points.length > 1 ? i / (s.points.length - 1) : 1
  }

  return (
    <svg
      viewBox={`0 0 ${W} ${plotH}`}
      preserveAspectRatio="none"
      className="absolute inset-x-0 block w-full"
      style={{ top: PAD_TOP, height: plotH }}
    >
      {/* Baseline + Y gridlines */}
      {(yTicks.length > 0 ? yTicks : [0.5]).map((tick, gi) => {
        const y = labeledRange ? toY(labeledRange, tick) : plotH * (1 - (tick as number))
        return (
          <line
            key={gi}
            x1={0}
            y1={y}
            x2={W}
            y2={y}
            stroke="currentColor"
            strokeOpacity={0.08}
            strokeDasharray="2 4"
          />
        )
      })}

      {/* Subtle area wash under primary series when not binary and without min/max band */}
      {series.length > 0 && !series[0].binary && !hasBand(series[0]) && series[0].points.length >= 2 && (
        <path
          d={areaWashPath(series[0], scaleOf(0), toY, xFracOf, plotH)}
          fill={series[0].color}
          fillOpacity={0.07}
          stroke="none"
        />
      )}

      {/* Min/max bands first, so lines sit on top of them. */}
      {series.map((s, i) => {
        if (!s.binary && hasBand(s)) {
          return (
            <path
              key={`band-${s.name}`}
              d={bandPath(s, scaleOf(i), toY, xFracOf)}
              fill={s.color}
              fillOpacity={0.14}
              stroke="none"
            />
          )
        }
        return null
      })}

      {/* Last-value lines. */}
      {series.map((s, i) => renderLine(s, i, scaleOf(i), toY, xFracOf))}
    </svg>
  )
})

// ---- pure drawing helpers -----------------------------------------

function seriesRange(s: TrendSeries): [number, number] {
  if (s.binary) return [0, 1]
  let mn = Infinity
  let mx = -Infinity
  for (const p of s.points) {
    if (p.v === null || !Number.isFinite(p.v)) continue
    const lo = p.lo ?? p.v
    const hi = p.hi ?? p.v
    if (lo < mn) mn = lo
    if (hi > mx) mx = hi
  }
  if (!Number.isFinite(mn) || !Number.isFinite(mx)) return [0, 1]
  // Prevent sub-0.01 steady-state floating-point jitter from magnifying into a
  // full-height step with three identical rounded Y-axis labels (e.g. 67.50 ×3).
  const mid = (mn + mx) / 2
  const minSpan = Math.max(0.1, Math.abs(mid) * 0.01)
  if (mx - mn < minSpan) {
    return [mid - minSpan / 2, mid + minSpan / 2]
  }
  return [mn, mx]
}

function hasBand(s: TrendSeries): boolean {
  return s.points.some(
    (p) => p.v !== null && p.lo !== undefined && p.hi !== undefined && p.hi > p.lo,
  )
}

function areaWashPath(
  s: TrendSeries,
  scale: [number, number],
  toY: (scale: [number, number], v: number) => number,
  xFracOf: (s: TrendSeries, i: number) => number,
  plotH: number,
): string {
  return sampleSegments(s.points.map((p) => p.v))
    .filter((run) => run.length >= 2)
    .map((run) => {
      const pts = run.map(
        ({ index, value }, j) =>
          `${j === 0 ? "M" : "L"}${(xFracOf(s, index) * W).toFixed(1)} ${toY(scale, value).toFixed(1)}`,
      )
      const firstX = (xFracOf(s, run[0].index) * W).toFixed(1)
      const lastX = (xFracOf(s, run[run.length - 1].index) * W).toFixed(1)
      return `${pts.join(" ")} L${lastX} ${plotH.toFixed(1)} L${firstX} ${plotH.toFixed(1)} Z`
    })
    .join(" ")
}

function bandPath(
  s: TrendSeries,
  scale: [number, number],
  toY: (scale: [number, number], v: number) => number,
  xFracOf: (s: TrendSeries, i: number) => number,
): string {
  return sampleSegments(s.points.map((p) => p.v))
    .map((run) => {
      const upper: string[] = []
      const lower: string[] = []
      for (const { index, value } of run) {
        const p = s.points[index]
        const x = (xFracOf(s, index) * W).toFixed(1)
        upper.push(`${x},${toY(scale, p.hi ?? value).toFixed(1)}`)
        lower.push(`${x},${toY(scale, p.lo ?? value).toFixed(1)}`)
      }
      return `M${upper.join(" L")} L${lower.reverse().join(" L")} Z`
    })
    .join(" ")
}

function renderLine(
  s: TrendSeries,
  i: number,
  scale: [number, number],
  toY: (scale: [number, number], v: number) => number,
  xFracOf: (s: TrendSeries, i: number) => number,
) {
  if (s.points.length < 2) return null
  return sampleSegments(s.points.map((p) => p.v)).map((run, segment) => {
    const pts: string[] = []
    run.forEach(({ index, value }, j) => {
      const x = xFracOf(s, index) * W
      if (s.binary && j > 0) pts.push(`${x.toFixed(1)},${toY(scale, run[j - 1].value).toFixed(1)}`)
      pts.push(`${x.toFixed(1)},${toY(scale, value).toFixed(1)}`)
    })
    return (
      <polyline
        key={`line-${s.name}-${i}-${segment}`}
        points={pts.join(" ")}
        fill="none"
        stroke={s.color}
        strokeWidth={1.75}
        vectorEffect="non-scaling-stroke"
        strokeLinejoin={s.binary ? "miter" : "round"}
        strokeLinecap="round"
        opacity={0.95}
      />
    )
  })
}

function clamp(v: number, lo: number, hi: number): number {
  return v < lo ? lo : v > hi ? hi : v
}

function axisTicks([mn, mx]: [number, number]): number[] {
  return [mx, (mn + mx) / 2, mn]
}

function fmtVal(n: number): string {
  if (!Number.isFinite(n)) return "—"
  const a = Math.abs(n)
  if (a !== 0 && (a >= 1e5 || a < 1e-3)) return n.toExponential(1)
  if (Number.isInteger(n)) return String(n)
  return n.toFixed(a < 1 ? 3 : a < 100 ? 2 : 1)
}

function relTime(dtS: number): string {
  const r = Math.round(dtS)
  if (r === 0) return "0s"
  if (Math.abs(r) >= 600) return `${Math.round(r / 60)}m`
  return `${r}s`
}
