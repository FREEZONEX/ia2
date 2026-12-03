import { useCallback, useEffect, useRef, useState, type PointerEvent, type ReactNode } from "react"
import { Button } from "@/components/ui/button"
import type { TimedSample } from "@/lib/var-history"
import { cn } from "@/lib/utils"
import type { HmiDoc } from "@/types/generated/HmiDoc"
import type { HmiNode } from "@/types/generated/HmiNode"
import type { VarSnapshot } from "@/types/generated/VarSnapshot"
import { HmiCanvasNode } from "./HmiCanvasNode"
import type { RequestHmiAction } from "./HmiCanvasActions"
import { fitCanvasScale, type CanvasMode } from "./canvas-viewport"
import { SPAWN_STAGGER_MS, type SpawnAnimations } from "./use-hmi-document"

export type BeginHmiMove = (doc: HmiDoc, node: HmiNode) => (x: number, y: number) => void

export function HmiCanvasLayout({
  doc, path, mode, selected, onSelect, beginMove, snapshot, snapshotFresh,
  connected, spawn, history, requestAction, fallback,
}: {
  doc: HmiDoc | null
  path: string
  mode: CanvasMode
  selected: string | null
  onSelect: (id: string | null) => void
  beginMove?: BeginHmiMove
  snapshot: VarSnapshot | null
  snapshotFresh: boolean
  connected: boolean
  spawn: SpawnAnimations
  history: Map<string, TimedSample[]>
  requestAction: RequestHmiAction
  fallback: ReactNode
}) {
  // The scaled footprint owns scrolling; the transformed document is
  // positioned inside it so its unscaled box cannot create phantom overflow.
  const wrapRef = useRef<HTMLDivElement | null>(null)
  const [zoom, setZoom] = useState<"fit" | "controls" | number>("fit")
  const [viewport, setViewport] = useState({ width: 0, height: 0 })
  const hasScreen = doc !== null && fallback === null
  useEffect(() => {
    const element = wrapRef.current
    if (!element || !hasScreen) return
    const measure = () => setViewport({
      width: Math.max(0, element.clientWidth - 24),
      height: Math.max(0, element.clientHeight - 24),
    })
    measure()
    const observer = new ResizeObserver(measure)
    observer.observe(element)
    return () => observer.disconnect()
  }, [hasScreen])
  useEffect(() => { setZoom("fit") }, [path])
  const controlsView = mode === "operate" && zoom === "controls"
  const fitSelected = !controlsView && typeof zoom !== "number"
  const fit = doc ? fitCanvasScale(viewport.width, viewport.height, doc.grid.w, doc.grid.h) : 1
  const scale = typeof zoom === "number" ? zoom : fit

  // ---- drag-to-move (Arrange mode) --------------------------------
  // Gesture data lives in the ref (single source of truth — pointerup may
  // fire in the same task as the last move, before any re-render); the
  // state mirror only drives the visual position during the drag.
  const dragRef = useRef<{
    id: string
    startX: number
    startY: number
    origX: number
    origY: number
    curX: number
    curY: number
    scale: number
    snap: number
    commit: (x: number, y: number) => void
  } | null>(null)
  const [dragPos, setDragPos] = useState<{ id: string; x: number; y: number } | null>(null)

  const onNodePointerDown = (n: HmiNode, e: PointerEvent) => {
    // Selection is an Arrange-mode concept. In Operate a tap is an
    // ACTION — selecting here used to pop the inspector, reflow the
    // canvas mid-click, and swallow the click's tap under the moved
    // layout (real mice lost actions to it, not just automation).
    if (mode !== "arrange") return
    onSelect(n.id)
    if (!doc || !beginMove) return
    e.preventDefault()
    try {
      e.currentTarget.setPointerCapture?.(e.pointerId)
    } catch {
      /* synthetic events (tests) have no active pointer — capture is
       * an optimisation, not a requirement */
    }
    dragRef.current = {
      id: n.id,
      startX: e.clientX,
      startY: e.clientY,
      origX: n.x,
      origY: n.y,
      curX: n.x,
      curY: n.y,
      scale,
      snap: Math.max(1, doc.grid.snap),
      commit: beginMove(doc, n),
    }
  }
  const onPointerMove = (e: PointerEvent) => {
    const d = dragRef.current
    if (mode !== "arrange" || !d) return
    const nx =
      Math.round((d.origX + (e.clientX - d.startX) / d.scale) / d.snap) * d.snap
    const ny =
      Math.round((d.origY + (e.clientY - d.startY) / d.scale) / d.snap) * d.snap
    d.curX = nx
    d.curY = ny
    setDragPos({ id: d.id, x: nx, y: ny })
  }
  const cancelDrag = useCallback(() => {
    dragRef.current = null
    setDragPos(null)
  }, [])
  const onPointerUp = () => {
    const d = dragRef.current
    cancelDrag()
    if (mode === "arrange" && d && (d.curX !== d.origX || d.curY !== d.origY)) d.commit(d.curX, d.curY)
  }

  useEffect(() => { cancelDrag() }, [mode, path, cancelDrag])

  if (fallback || !doc) return fallback
  // Readings may retain their last frame while the scan expires.
  const stale = snapshot != null && !snapshotFresh

  const rootChildren =
    doc.root.type === "group" ? doc.root.children : []

  return (
    <>
      <div className="flex min-h-10 shrink-0 flex-wrap items-center justify-between gap-2 border-b border-border bg-background px-3 py-1" role="group" aria-label="Canvas view controls">
        <span className="text-xs text-muted-foreground">
          {mode === "operate" ? "Live controls · layout locked" : "Edit layout · controls disabled"}
          {stale && <span className="ml-2 text-warn">
            {connected ? "Live feedback stale · waiting for a fresh scan" : "Live connection lost · values frozen"}
          </span>}
        </span>
        <div className="flex flex-wrap items-center gap-1 [&_button]:min-h-11 [&_button]:min-w-11 [&_button[aria-pressed=true]]:bg-accent [&_button[aria-pressed=true]]:ring-1 [&_button[aria-pressed=true]]:ring-inset [&_button[aria-pressed=true]]:ring-input">
          {mode === "operate" && (
            <Button size="sm" variant="ghost" aria-pressed={controlsView} onClick={() => setZoom("controls")}
              title="Show controls and readings at touch size">Controls</Button>
          )}
          <Button size="sm" variant="ghost" aria-pressed={fitSelected} onClick={() => setZoom("fit")}
            title="Fit the whole screen">Fit</Button>
          <Button size="sm" variant="ghost" aria-pressed={zoom === 1} onClick={() => setZoom(1)}
            title="Actual size · scroll to pan">100%</Button>
          {!controlsView && (
            <>
              <Button size="icon-sm" variant="ghost" aria-label="Zoom out" disabled={scale <= 0.1}
                onClick={() => setZoom(Math.max(0.1, Math.round((scale - 0.1) * 10) / 10))}>−</Button>
              <span className="min-w-10 text-center font-mono text-xs" aria-label="Canvas zoom">{Math.round(scale * 100)}%</span>
              <Button size="icon-sm" variant="ghost" aria-label="Zoom in" disabled={scale >= 2}
                onClick={() => setZoom(Math.min(2, Math.round((scale + 0.1) * 10) / 10))}>+</Button>
            </>
          )}
        </div>
      </div>
      <div ref={wrapRef} data-testid="hmi-viewport" className="relative min-h-0 min-w-0 flex-1 overflow-auto p-3" onPointerMove={onPointerMove} onPointerUp={onPointerUp}
        onPointerCancel={cancelDrag}
        onClick={event => { if (event.target === event.currentTarget) onSelect(null) }}>
        <div data-testid="hmi-footprint" className="relative mx-auto" style={controlsView ? undefined : { width: doc.grid.w * scale, height: doc.grid.h * scale, overflow: "hidden" }}>
          <div data-testid="hmi-screen" className={cn(controlsView ? "hmi-controls-view" : "absolute left-0 top-0 origin-top-left bg-hmi-canvas", stale && "opacity-60")}
            style={controlsView ? undefined : { width: doc.grid.w, height: doc.grid.h, transform: `scale(${scale})` }}
            onClick={event => { if (event.target === event.currentTarget) onSelect(null) }}>
            {controlsView && <p className="hmi-controls-empty text-sm text-muted-foreground">This screen has no controls or readings. Choose Fit to see the diagram.</p>}
            {rootChildren.map((n) => (
              <HmiCanvasNode
                key={n.id}
                node={n}
                snapshot={snapshot}
                snapshotFresh={snapshotFresh}
                spawn={spawn}
                selected={selected}
                mode={mode}
                controlsView={controlsView}
                dragPos={dragPos}
                history={history}
                onPointerDown={onNodePointerDown}
                onAction={requestAction}
              />
            ))}
            {/* Spawn overlays — the dashed sketch frame + glow live outside
                the element so they're visible while it is still fading in.
                Coordinates are accumulated to canvas space: a node inside a
                nested group carries group-relative x/y. */}
            {!controlsView && [...spawn.entries()].map(([id, sp]) => {
              const hit = findNodeAbs(doc.root, id, 0, 0)
              if (!hit) return null
              const { node: n, x, y } = hit
              return (
                <div
                  key={`spawn-${id}`}
                  className="hmi-spawn-overlay"
                  style={{
                    left: x,
                    top: y,
                    width: n.w > 0 ? n.w : 120,
                    height: n.h > 0 ? n.h : 32,
                    ...({ "--spawn-delay": `${sp.order * SPAWN_STAGGER_MS}ms` } as React.CSSProperties),
                  }}
                />
              )
            })}
          </div>
        </div>
      </div>
    </>
  )
}

/** Same lookup as findNode, but accumulating group offsets into canvas
 *  coordinates (spawn overlays render at the root layer). */
function findNodeAbs(
  n: HmiNode,
  id: string,
  baseX: number,
  baseY: number,
): { node: HmiNode; x: number; y: number } | null {
  const ax = baseX + n.x
  const ay = baseY + n.y
  if (n.id === id) return { node: n, x: ax, y: ay }
  if (n.type === "group") {
    for (const c of n.children) {
      const hit = findNodeAbs(c, id, ax, ay)
      if (hit) return hit
    }
  }
  return null
}
