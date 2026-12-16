import { describeFbd, describeLd, describeSfc } from "@/components/editor/shared/locations"
import { useRuntime } from "@/state/runtime"
import type { FaultFrame } from "@/types/generated/FaultFrame"
import type { FaultTrace } from "@/types/generated/FaultTrace"

function location(frame: FaultFrame) {
  if (frame.sfc_location) return describeSfc(frame.sfc_location)
  if (frame.ld_location) return describeLd(frame.ld_location)
  if (frame.fbd_location) return describeFbd(frame.fbd_location)
  if (frame.language !== "st") return frame.language.toUpperCase()
  return `${frame.path}:${frame.line}:${frame.column}`
}

export function FaultStack({ project, trace, onNavigate }: {
  project: string
  trace: FaultTrace
  onNavigate?: () => void
}) {
  const { selectPou } = useRuntime()
  const detail = trace.operation ?? (trace.range &&
    `${trace.range.value} outside ${trace.range.low}..${trace.range.high}`)
  return (
    <div className="mt-1 max-h-24 min-w-0 overflow-y-auto text-foreground [overflow-wrap:anywhere]">
      {detail && <strong className="mr-3 font-mono">{detail}</strong>}
      <span className="mr-3 text-muted-foreground">
        {trace.task} · {trace.instance} #{trace.invocation} · {trace.timestamp_us.toLocaleString()} µs
      </span>
      <ol aria-label="Call stack" className="inline">
        {trace.frames.map((frame, index) => (
          <li key={index} className="mr-2 inline-flex max-w-full items-baseline gap-2">
            {index > 0 && <span className="shrink-0 text-muted-foreground">called by</span>}
            <button
              type="button"
              className="min-w-0 text-left font-mono underline decoration-dotted underline-offset-2 hover:decoration-solid hover:decoration-2 focus-visible:outline focus-visible:outline-2 disabled:no-underline"
              disabled={!frame.version}
              title={frame.version ? `Open ${frame.path} at the saved fault location` : "Source version unavailable"}
              onClick={() => {
                if (!frame.version) return
                onNavigate?.()
                void selectPou(frame.path, { project, version: frame.version, position: { ...frame } })
              }}
            >
              {frame.pou} · {location(frame)}
            </button>
          </li>
        ))}
      </ol>
    </div>
  )
}
