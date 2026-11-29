import type { ReactNode } from "react"
import { cn } from "@/lib/utils"

export function PaneHeader({ title, description, meta, actions, compact = false }: {
  title: ReactNode
  description?: ReactNode
  meta?: ReactNode
  actions?: ReactNode
  compact?: boolean
}) {
  const Heading = compact ? "h2" : "h1"
  return <header className={cn("ia2-pane-header", compact && "ia2-dock-header")}>
    <div className={cn("min-w-0 flex-1", compact && "flex items-center gap-3")}>
      <Heading className={compact ? "shrink-0 text-sm font-semibold" : "ia2-page-title"}>{title}</Heading>
      {meta && <div className={cn("flex min-w-0 items-center gap-x-3 gap-y-1 text-xs text-muted-foreground", compact ? "overflow-hidden whitespace-nowrap" : "mt-1 flex-wrap")}>{meta}</div>}
      {description && <div className="mt-1 text-sm text-foreground">{description}</div>}
    </div>
    {actions && <div className={cn("flex min-w-0 max-w-full items-center gap-2", !compact && "flex-wrap")}>{actions}</div>}
  </header>
}
