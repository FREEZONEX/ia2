import type { ReactNode } from "react"
import { Square } from "@/components/ui/icons"
import { Button } from "@/components/ui/button"
import { useRuntime } from "@/state/runtime"

/** /api/stop always targets the single local controller, regardless of
 *  the open project. An attached edge stream has no local controls. */
export function LocalRunAction({ placement, disabled, stopping, onStop, children }: {
  placement: "program" | "tasks" | "footer"
  disabled?: boolean
  stopping: boolean
  onStop: () => void
  children?: ReactNode
}) {
  const { attached, isRunning, runningProject, project } = useRuntime()
  const footer = placement === "footer"
  if (attached) {
    return footer ? null : (
      <span className="text-xs text-muted-foreground" title={`Monitoring edge ${attached.name}. Local Run and Stop are unavailable while attached.`}>
        Detach edge for local controls
      </span>
    )
  }
  if (!isRunning) return children ?? null

  const other = runningProject && runningProject !== project?.name
  const label = other ? `Stop ${runningProject}`
    : !runningProject && project ? "Stop local"
      : placement === "tasks" ? "Stop project" : "Stop"
  const owner = runningProject ? `Running project: ${runningProject}.` : "Running project unknown."
  const description = `${owner} Stop affects the active local controller across all projects. Device output states require separate verification.`
  return (
    <Button
      variant={footer ? "ghost" : "outline"} size={footer ? "xs" : "sm"}
      disabled={disabled || stopping} onClick={onStop}
      aria-busy={stopping}
      aria-label={footer ? (label === "Stop" ? "Stop controller" : `${label} controller`) : undefined}
      title={description}
      className="min-w-0 max-w-full text-destructive hover:bg-destructive/10 hover:text-destructive"
    >
      <Square className={footer ? "size-3.5" : "size-4"} />
      <span className="max-w-48 truncate">{stopping ? "Stopping…" : label}</span>
    </Button>
  )
}
