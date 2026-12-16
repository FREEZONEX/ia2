import { deviceProblem } from "@/lib/device-health"
import { useSyncExternalStore } from "react"

import { snapshotVariable } from "@/lib/hmi-binding"
import { cn } from "@/lib/utils"
import { liveFeedStore } from "@/state/live-feed"
import type { Mapping } from "@/types/generated/Mapping"
import type { VarSnapshot } from "@/types/generated/VarSnapshot"

// Subscribe only the small changing parts of a patchbay. The editor, form
// controls, port measurements and SVG geometry need no work on scan ticks.
function useFeedback<T>(snapshot: VarSnapshot | null | undefined, read: (frame: VarSnapshot | null) => T) {
  return useSyncExternalStore(
    liveFeedStore.subscribeSnapshot,
    () => read(snapshot === undefined ? liveFeedStore.getSnapshot() : snapshot),
  )
}

// A single-program mapping may carry an old application label. The
// runtime ignores it in this one case and selects the sole unit.
function mappedName(frame: VarSnapshot | null, application: string, variable: string) {
  return !application || frame?.instances?.length === 1 ? variable : `${application}.${variable}`
}

type FeedbackProps = { snapshot?: VarSnapshot | null; fresh: boolean }

export function DeviceLink({ device, snapshot, fresh }: FeedbackProps & { device: string }) {
  const problem = useFeedback(snapshot, (frame) => {
    const row = frame?.device_health?.find((entry) => entry.name === device)
    return row && deviceProblem(row)
  })
  return (
    <span className={cn(
      "text-[11px] font-medium",
      !fresh ? "text-warn" : problem === undefined ? "text-muted-foreground" : problem ? "text-destructive" : "text-highlight",
    )}>
      {!fresh ? "Stale" : problem === undefined ? "Unknown" : problem ?? "Healthy"}
    </span>
  )
}

export function PlcReading({
  application, variable, mapping, snapshot, fresh,
}: FeedbackProps & { application: string; variable: string; mapping?: Mapping }) {
  const value = useFeedback(snapshot, (frame) =>
    variable ? snapshotVariable(frame, mappedName(frame, application, variable)) : null,
  )
  if (!value) return mapping ? <span className="text-muted-foreground">—</span> : null

  // The edited map may differ from what the PLC is actually running.
  // Never assign an input reading to another endpoint or treat a computed
  // output variable as proof that the device applied the command.
  const source = value.input
  if (mapping?.direction === "input" && (source?.device !== mapping.device || source?.channel !== mapping.channel)) {
    return <span className="text-muted-foreground" title="No matching input in the running program">—</span>
  }
  const stale = !fresh || source?.stale
  return (
    <span
      className={cn(
        "font-mono tabular-nums",
        !mapping && "max-w-[42%] shrink-0 truncate rounded bg-secondary px-1.5 py-0.5 text-[11px]",
        stale ? "text-warn" : "text-foreground",
      )}
      title={source ? `${source.device}/${source.channel} · ${value.value}` : `PLC variable · ${value.value}`}
    >
      {stale && <span className="mr-1 font-sans text-[11px]">Stale</span>}
      {value.value}{mapping?.unit ? ` ${mapping.unit}` : ""}
    </span>
  )
}

/** Only animate acquired feedback, flowing from the field back to the PLC.
 * Output bindings describe intent. The snapshot cannot confirm delivery. */
export function InputSignal({ mapping, d, snapshot }: {
  mapping: Mapping
  d: string
  snapshot?: VarSnapshot | null
}) {
  const live = useFeedback(snapshot, (frame) => {
    const input = snapshotVariable(frame, mappedName(frame, mapping.application, mapping.variable))?.input
    return input?.device === mapping.device && input.channel === mapping.channel && !input.stale
  })
  return live ? (
    <path
      d={d}
      fill="none"
      className="stroke-background/70 ia2-flow-dash"
      style={{ animationDirection: "reverse" }}
      strokeWidth={1.5}
    />
  ) : null
}
