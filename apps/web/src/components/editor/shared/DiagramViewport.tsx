import { useCallback, useLayoutEffect, useRef, useState, type ReactNode } from "react"
import { cn } from "@/lib/utils"

const MIN_ZOOM = 0.25
const MAX_ZOOM = 2.5
const ZOOM_STEP = 0.15

type Zoom = number | "fit" | "auto"

/** The scaled box owns the scroll extent. The same child stays mounted
 * across 100% so zoom changes can't drop selection or pointer capture. */
export function DiagramViewport({ contentWidth, contentHeight, fixedOrigin, className, children }: {
  contentWidth: number
  contentHeight: number
  fixedOrigin?: boolean
  className?: string
  children: ReactNode
}) {
  const scroller = useRef<HTMLDivElement>(null)
  const canvas = useRef<HTMLDivElement>(null)
  const anchor = useRef<{ x: number; y: number; left: number; top: number } | null>(null)
  const [mode, setMode] = useState<Zoom>("auto")
  const [fit, setFit] = useState(1)
  const zoom = mode === "auto" ? Math.max(0.8, Math.min(1, fit)) : mode === "fit" ? fit : mode

  useLayoutEffect(() => {
    const el = scroller.current
    if (!el) return
    const measure = () => {
      if (!el.clientWidth || !el.clientHeight) return
      const w = Math.max(1, el.clientWidth - 24)
      const h = Math.max(1, el.clientHeight - 52)
      setFit(Math.min(w / contentWidth, h / contentHeight, 1.25))
    }
    measure()
    if (typeof ResizeObserver === "undefined") return
    const resize = new ResizeObserver(measure)
    resize.observe(el)
    return () => resize.disconnect()
  }, [contentWidth, contentHeight])

  const changeZoom = useCallback((next: number, point?: { clientX: number; clientY: number }) => {
    const el = scroller.current
    const rect = canvas.current?.getBoundingClientRect()
    if (!el || !rect) return
    const view = el.getBoundingClientRect()
    const x = point?.clientX ?? view.left + view.width / 2
    const y = point?.clientY ?? view.top + view.height / 2
    anchor.current = { x, y, left: (x - rect.left) / zoom, top: (y - rect.top) / zoom }
    setMode(Math.round(Math.min(MAX_ZOOM, Math.max(MIN_ZOOM, next)) * 100) / 100)
  }, [zoom])

  useLayoutEffect(() => {
    const el = scroller.current
    const rect = canvas.current?.getBoundingClientRect()
    const point = anchor.current
    anchor.current = null
    if (!el || !rect || !point) return
    el.scrollLeft += rect.left + point.left * zoom - point.x
    el.scrollTop += rect.top + point.top * zoom - point.y
  }, [mode, zoom])

  useLayoutEffect(() => {
    const el = scroller.current
    if (!el) return
    const wheel = (event: WheelEvent) => {
      if ((!event.ctrlKey && !event.metaKey) || !event.deltaY) return
      event.preventDefault()
      // Trackpads emit many small deltas, a mouse usually emits whole lines.
      const pixels = event.deltaY * (event.deltaMode === 0 ? 1 : 16)
      changeZoom(zoom * Math.exp(-Math.max(-100, Math.min(100, pixels)) / 350), event)
    }
    el.addEventListener("wheel", wheel, { passive: false })
    return () => el.removeEventListener("wheel", wheel)
  }, [zoom, changeZoom])

  const control = "h-7 min-w-7 rounded-sm hover:bg-accent hover:text-foreground disabled:opacity-40"
  return (
    <div className={cn("relative flex min-h-0 min-w-0 flex-1 flex-col", className)}>
      <div role="group" aria-label="Diagram zoom controls"
        className="absolute right-3 top-2 z-10 flex items-center gap-0.5 rounded border border-border bg-card p-0.5 font-mono text-xs text-muted-foreground shadow-xs">
        <button type="button" onClick={() => changeZoom(zoom - ZOOM_STEP)}
          disabled={zoom <= MIN_ZOOM} aria-label="Zoom out" title="Zoom out" className={control}>−</button>
        <button type="button" onClick={() => changeZoom(1)}
          title="Reset zoom to 100%" className={cn(control, "w-12 tabular-nums")}>{Math.round(zoom * 100)}%</button>
        <button type="button" onClick={() => changeZoom(zoom + ZOOM_STEP)}
          disabled={zoom >= MAX_ZOOM} aria-label="Zoom in" title="Zoom in" className={control}>+</button>
        <span className="mx-0.5 h-4 w-px bg-border" />
        <button type="button" onClick={() => { anchor.current = null; setMode("fit") }}
          aria-pressed={mode === "fit"} title="Fit diagram to viewport"
          className={cn(control, "px-2 font-sans", mode === "fit" && "bg-selection font-medium text-foreground")}>Fit</button>
      </div>
      <div ref={scroller} className="ia2-diagram-grid min-h-0 flex-1 overflow-auto [overflow-anchor:none]">
        <div className="flex min-h-full min-w-full w-max px-3 pb-2 pt-11">
          <div ref={canvas} className={cn("shrink-0 overflow-clip", !fixedOrigin && "m-auto")}
            onPointerMoveCapture={event => {
              // Manual block placement needs a stable scale while the
              // rightmost/bottommost block changes the drawing bounds.
              if (fixedOrigin && event.buttons === 1 && typeof mode !== "number") setMode(zoom)
            }}
            style={{ width: Math.ceil(contentWidth * zoom), height: Math.ceil(contentHeight * zoom) }}>
            <div style={{ width: contentWidth, height: contentHeight, transform: `scale(${zoom})`, transformOrigin: "0 0" }}>
              {children}
            </div>
          </div>
        </div>
      </div>
    </div>
  )
}
