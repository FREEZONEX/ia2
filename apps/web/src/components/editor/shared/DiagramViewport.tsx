/**
 * Shared architectural stage for graphical PLC diagrams (SFC, FBD).
 *
 * Gives the SVG canvas a subtle dot-grid surface and compact zoom controls
 * (`-`, `100%`, `+`, `Fit`) plus Ctrl/Cmd + wheel zoom. At the default `100%`
 * scale no CSS transform is applied, preserving exact 1:1 SVG/client pointer
 * coordinates for dragging and wiring.
 */
import { useCallback, useEffect, useRef, useState } from "react"
import { cn } from "@/lib/utils"

const MIN_ZOOM = 0.35
const MAX_ZOOM = 2.0
const ZOOM_STEP = 0.15

export function DiagramViewport({
  contentWidth,
  contentHeight,
  className,
  children,
}: {
  contentWidth: number
  contentHeight: number
  className?: string
  children: React.ReactNode
}) {
  const scrollerRef = useRef<HTMLDivElement | null>(null)
  const [zoom, setZoom] = useState(1)

  const clampZoom = (z: number) =>
    Math.round(Math.min(MAX_ZOOM, Math.max(MIN_ZOOM, z)) * 100) / 100

  const handleFit = useCallback(() => {
    const el = scrollerRef.current
    if (!el || contentWidth <= 0 || contentHeight <= 0) {
      setZoom(1)
      return
    }
    const availW = Math.max(120, el.clientWidth - 48)
    const availH = Math.max(120, el.clientHeight - 48)
    const fit = Math.min(availW / contentWidth, availH / contentHeight, 1.25)
    setZoom(clampZoom(fit))
  }, [contentWidth, contentHeight])

  // Attach a non-passive wheel listener so Ctrl/Cmd+wheel zoom actually blocks
  // browser page zoom without triggering passive-event warnings.
  useEffect(() => {
    const el = scrollerRef.current
    if (!el) return
    const onWheel = (e: WheelEvent) => {
      if (!e.ctrlKey && !e.metaKey) return
      e.preventDefault()
      const delta = e.deltaY < 0 ? ZOOM_STEP : -ZOOM_STEP
      setZoom((z) => clampZoom(z + delta))
    }
    el.addEventListener("wheel", onWheel, { passive: false })
    return () => el.removeEventListener("wheel", onWheel)
  }, [])

  const isScaled = Math.abs(zoom - 1) > 0.001

  return (
    <div className={cn("relative flex min-h-[280px] flex-1 flex-col", className)}>
      {/* Floating compact zoom HUD — stays pinned in the upper-right corner. */}
      <div
        className="pointer-events-auto absolute right-3 top-3 z-10 flex items-center gap-0.5 rounded border border-border bg-card/90 p-0.5 font-mono text-[11px] text-muted-foreground backdrop-blur-xs"
        aria-label="Diagram zoom controls"
      >
        <button
          type="button"
          onClick={() => setZoom((z) => clampZoom(z - ZOOM_STEP))}
          disabled={zoom <= MIN_ZOOM}
          title="Zoom out"
          className="h-6 w-6 rounded-xs hover:bg-accent hover:text-foreground disabled:opacity-40"
        >
          −
        </button>
        <button
          type="button"
          onClick={() => setZoom(1)}
          title="Reset zoom to 100%"
          className="h-6 min-w-[42px] rounded-xs px-1.5 tabular-nums hover:bg-accent hover:text-foreground"
        >
          {Math.round(zoom * 100)}%
        </button>
        <button
          type="button"
          onClick={() => setZoom((z) => clampZoom(z + ZOOM_STEP))}
          disabled={zoom >= MAX_ZOOM}
          title="Zoom in"
          className="h-6 w-6 rounded-xs hover:bg-accent hover:text-foreground disabled:opacity-40"
        >
          +
        </button>
        <span className="mx-0.5 h-3.5 w-px bg-border" />
        <button
          type="button"
          onClick={handleFit}
          title="Fit diagram to viewport"
          className="h-6 rounded-xs px-1.5 font-sans text-[11px] hover:bg-accent hover:text-foreground"
        >
          Fit
        </button>
      </div>

      <div
        ref={scrollerRef}
        className="ia2-diagram-grid flex-1 overflow-auto p-6"
      >
        {isScaled ? (
          <div
            style={{
              width: Math.ceil(contentWidth * zoom),
              height: Math.ceil(contentHeight * zoom),
            }}
          >
            <div
              style={{
                width: contentWidth,
                height: contentHeight,
                transform: `scale(${zoom})`,
                transformOrigin: "0 0",
              }}
            >
              {children}
            </div>
          </div>
        ) : (
          children
        )}
      </div>
    </div>
  )
}
