import { useState } from "react"
import { useRuntime } from "@/state/runtime"
import { useConnected } from "@/state/live-feed"
import { cn } from "@/lib/utils"
import { LocalRunAction } from "./LocalRunAction"

/** Connection and stop remain visible when the editor or Monitor is hidden. */
export function SystemIndication({onShowEditor}: {onShowEditor: () => void}) {
  const { isRunning, runningProject, attached, isDirty, currentPou, selectPou, stop } = useRuntime()
  const connected = useConnected()
  const [stopping, setStopping] = useState(false)
  const label = attached ? (connected ? "Edge connected" : "Edge disconnected")
    : !connected ? "Server unreachable" : isRunning ? "Running" : "Controller stopped"
  const detail = attached ? attached.name : !connected ? null
    : isRunning ? runningProject ?? "Project unknown" : "Device outputs unverified"
  const outputHint = "Controller status does not confirm that devices reached their configured safe values."
  return (
    <footer aria-label="Controller status" className="flex h-8 min-h-8 shrink-0 items-center gap-2.5 border-t border-border bg-secondary px-4 text-xs">
      <span className={cn("size-1.5 shrink-0 rounded-full", !connected ? "bg-destructive" : isRunning ? "bg-highlight" : "bg-muted-foreground")} />
      <div role="status" className="flex min-w-0 items-center gap-2">
        <span className={cn("shrink-0", !connected ? "text-destructive" : isRunning ? "text-foreground" : "text-muted-foreground")}>{label}</span>
        {detail && <span className={cn("truncate text-muted-foreground", (isRunning || attached) && "font-mono")} title={isRunning || attached ? detail : outputHint}>{detail}</span>}
      </div>
      <div className="flex-1" />
      {isDirty && currentPou && <button type="button" onClick={() => { onShowEditor(); void selectPou(currentPou.path) }} className="min-w-0 truncate text-warn hover:underline" title={`Unsaved changes in ${currentPou.path}`}>Unsaved changes</button>}
      <LocalRunAction placement="footer" stopping={stopping} onStop={() => {
        setStopping(true)
        void stop().finally(() => setStopping(false))
      }} />
    </footer>
  )
}
