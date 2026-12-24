import { useCallback, useEffect, useMemo, useRef, useState, type PointerEvent, type ReactNode } from "react"
import { Button } from "@/components/ui/button"
import type { TimedSample } from "@/lib/var-history"
import { cn } from "@/lib/utils"
import type { HmiDoc } from "@/types/generated/HmiDoc"
import type { HmiNode } from "@/types/generated/HmiNode"
import type { VarSnapshot } from "@/types/generated/VarSnapshot"
import { ProcessDiagram } from "./ProcessDiagram"
import { processPlan } from "./process-layout"
import { OperatorBlock } from "./OperatorBlock"
import { operatorLayout, type OperatorView } from "./operator-layout"
import { HmiCanvasNode } from "./HmiCanvasNode"
import type { HmiActionError, RequestHmiAction } from "./HmiCanvasActions"
import { fitCanvasScale, type CanvasMode } from "./canvas-viewport"
import type { SpawnAnimations } from "./use-hmi-document"

export type BeginHmiMove = (doc: HmiDoc, node: HmiNode) => (x: number, y: number) => void
export type BeginHmiResize = (doc: HmiDoc, node: HmiNode) => (w: number, h: number) => void

export function HmiCanvasLayout({
  doc, path, mode, selected, onSelect, beginMove, beginResize, snapshot, snapshotFresh,
  connected, spawn, history, requestAction, fallback, actionError,
}: {
  doc: HmiDoc | null
  path: string
  mode: CanvasMode
  selected: string | null
  onSelect: (id: string | null) => void
  beginMove?: BeginHmiMove
  beginResize?: BeginHmiResize
  snapshot: VarSnapshot | null
  snapshotFresh: boolean
  connected: boolean
  spawn: SpawnAnimations
  history: Map<string, TimedSample[]>
  requestAction: RequestHmiAction
  actionError?: HmiActionError | null
  fallback: ReactNode
}) {
  // The scaled footprint owns scrolling; the transformed document is
  // positioned inside it so its unscaled box cannot create phantom overflow.
  const wrapRef = useRef<HTMLDivElement | null>(null)
  const layout = useMemo(() => operatorLayout(doc?.root.type === "group" ? doc.root.children : []), [doc])
  const [viewport, setViewport] = useState({ width: 0, height: 0 })
  const compact = mode === "operate" && viewport.width > 0 &&
    (viewport.width <= 720 || (viewport.width <= 936 && viewport.height >= viewport.width))
  const plans = useMemo(() => compact ? layout.blocks.map(block => processPlan(block, layout.blocks)) : [], [compact, layout])
  const initial = layout.framedOnly && compact && plans.every(Boolean) ? "overview" : layout.initial
  type Zoom = OperatorView | "fit-width" | number
  const [operatorZoom, setOperatorZoom] = useState<Zoom | null>(null)
  const [editorZoom, setEditorZoom] = useState<Zoom>("fit")
  const zoom = mode === "arrange" ? editorZoom
    : operatorZoom === "overview" || operatorZoom === null ? initial : operatorZoom
  const setZoom = mode === "arrange" ? setEditorZoom : setOperatorZoom
  const hasScreen = doc !== null && fallback === null
  useEffect(() => {
    const element = wrapRef.current
    if (!element || !hasScreen) return
    const measure = () => setViewport({
      width: Math.max(0, element.clientWidth - 24),
      height: Math.max(0, element.clientHeight - 24),
    })
    measure()
    const observer = typeof ResizeObserver !== "undefined" ? new ResizeObserver(measure) : null
    observer?.observe(element)
    return () => observer?.disconnect()
  }, [hasScreen])
  useEffect(() => {
    setOperatorZoom(null)
    setEditorZoom("fit")
  }, [path])
  const flow = zoom === "controls" || zoom === "overview"
  const gridW = doc && Number.isFinite(doc.grid.w) && doc.grid.w > 0 ? doc.grid.w : 1280
  const gridH = doc && Number.isFinite(doc.grid.h) && doc.grid.h > 0 ? doc.grid.h : 720
  const fit = doc ? fitCanvasScale(viewport.width, viewport.height, gridW, gridH) : 1
  const fitWidth =
    doc && viewport.width > 0
      ? Math.min(1, viewport.width / gridW)
      : 1
  const rawScale =
    typeof zoom === "number" ? zoom : zoom === "fit-width" ? fitWidth : fit
  const scale = Number.isFinite(rawScale) && rawScale > 0 ? rawScale : 1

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
  const resizeRef = useRef<{
    id: string
    edge: "e" | "s" | "se"
    startX: number
    startY: number
    origW: number
    origH: number
    curW: number
    curH: number
    scale: number
    snap: number
    commit: (w: number, h: number) => void
  } | null>(null)
  const [resizeSize, setResizeSize] = useState<{ id: string; w: number; h: number } | null>(null)

  const onNodePointerDown = useCallback((n: HmiNode, e: PointerEvent) => {
    if (mode !== "arrange") return
    onSelect(n.id)
    if (!doc || !beginMove) return
    e.preventDefault()
    try {
      e.currentTarget.setPointerCapture?.(e.pointerId)
    } catch {
      /* synthetic events (tests) have no active pointer */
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
  }, [mode, onSelect, doc, beginMove, scale])
  const onResizeHandleDown = (n: HmiNode, edge: "e" | "s" | "se", e: PointerEvent) => {
    if (mode !== "arrange" || !doc || !beginResize) return
    e.stopPropagation()
    e.preventDefault()
    try {
      e.currentTarget.setPointerCapture?.(e.pointerId)
    } catch {
      /* synthetic events */
    }
    const origW = Math.max(24, n.w || 120)
    const origH = Math.max(16, n.h || 32)
    resizeRef.current = {
      id: n.id,
      edge,
      startX: e.clientX,
      startY: e.clientY,
      origW,
      origH,
      curW: origW,
      curH: origH,
      scale,
      snap: Math.max(1, doc.grid.snap),
      commit: beginResize(doc, n),
    }
  }
  const onPointerMove = (e: PointerEvent) => {
    const r = resizeRef.current
    if (mode === "arrange" && r) {
      const dw = r.edge === "s" ? 0 : (e.clientX - r.startX) / r.scale
      const dh = r.edge === "e" ? 0 : (e.clientY - r.startY) / r.scale
      const nw = Math.max(24, Math.round((r.origW + dw) / r.snap) * r.snap)
      const nh = Math.max(16, Math.round((r.origH + dh) / r.snap) * r.snap)
      r.curW = nw
      r.curH = nh
      setResizeSize({ id: r.id, w: nw, h: nh })
      return
    }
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
    resizeRef.current = null
    setDragPos(null)
    setResizeSize(null)
  }, [])
  const onPointerUp = () => {
    const r = resizeRef.current
    const d = dragRef.current
    cancelDrag()
    if (mode === "arrange" && r && (r.curW !== r.origW || r.curH !== r.origH)) {
      r.commit(r.curW, r.curH)
      return
    }
    if (mode === "arrange" && d && (d.curX !== d.origX || d.curY !== d.origY)) d.commit(d.curX, d.curY)
  }

  useEffect(() => { cancelDrag() }, [mode, path, cancelDrag])
  useEffect(() => {
    window.addEventListener("blur", cancelDrag)
    return () => window.removeEventListener("blur", cancelDrag)
  }, [cancelDrag])

  if (fallback || !doc) return fallback
  // Readings may retain their last frame while the scan expires.
  const stale = snapshot != null && !snapshotFresh

  return (
    <>
      <div className="hmi-view-bar" role="group" aria-label="Screen view">
        {mode === "operate" && initial === "overview" && (
          <Button variant="ghost" aria-pressed={zoom === "overview"} onClick={() => setZoom("overview")}
            title="Show the process diagram alongside controls and readings">Overview</Button>
        )}
        {mode === "operate" && (
          <Button variant="ghost" aria-pressed={zoom === "controls"} onClick={() => setZoom("controls")}
            title="Show controls and readings at touch size">Controls</Button>
        )}
        <Button variant="ghost" aria-pressed={zoom === "fit"} onClick={() => setZoom("fit")}
          title="Fit the whole authored screen">Fit</Button>
        {!flow && (
          <>
            <Button variant="ghost" aria-pressed={zoom === "fit-width"} onClick={() => setZoom("fit-width")}
              title="Fit screen width · scroll vertically">Width</Button>
            <Button variant="ghost" aria-pressed={zoom === 1} onClick={() => setZoom(1)}
              title="Actual size · scroll to pan">100%</Button>
            <div className="flex items-center">
              <Button size="icon-sm" variant="ghost" aria-label="Zoom out" disabled={scale <= 0.1}
                onClick={() => setZoom(Math.max(0.1, Math.round((scale - 0.1) * 10) / 10))}>−</Button>
              <span className="min-w-10 text-center font-mono text-xs" aria-label="Canvas zoom">{Math.round(scale * 100)}%</span>
              <Button size="icon-sm" variant="ghost" aria-label="Zoom in" disabled={scale >= 2}
                onClick={() => setZoom(Math.min(2, Math.round((scale + 0.1) * 10) / 10))}>+</Button>
            </div>
          </>
        )}
        {stale && <span role="status" className="ml-auto text-xs text-warn">
          {connected ? "Live feedback stale · waiting for a fresh scan" : "Live connection lost · values frozen"}
        </span>}
      </div>
      <div ref={wrapRef} data-testid="hmi-viewport" className={cn("relative min-h-0 min-w-0 flex-1 overflow-auto p-3", flow && "hmi-operator")} onPointerMove={onPointerMove} onPointerUp={onPointerUp}
        onPointerCancel={cancelDrag}
        onLostPointerCapture={cancelDrag}
        onClick={event => { if (event.target === event.currentTarget) onSelect(null) }}>
        <div data-testid="hmi-footprint" className="relative mx-auto" style={flow ? undefined : { width: gridW * scale, height: gridH * scale, overflow: "hidden" }}>
          <div data-testid="hmi-screen" className={cn(flow ? "hmi-sections" : "absolute left-0 top-0 origin-top-left bg-hmi-canvas", mode === "arrange" && "ia2-diagram-grid", stale && "opacity-60")}
            style={flow ? undefined : { width: gridW, height: gridH, transform: `scale(${scale})` }}
            onClick={event => { if (event.target === event.currentTarget) onSelect(null) }}>
            {flow && <p className="hmi-controls-empty text-sm text-muted-foreground">This screen has no controls or readings. Choose Fit to see the diagram.</p>}
            {layout.blocks.map((block, index) => {
              const diagram = zoom === "overview" && block.kind === "diagram"
              const frame = block.nodes[0]
              const plan = diagram ? plans[index] : null
              if (plan) return <div key={frame.id} className="hmi-block" data-block="diagram">
                <ProcessDiagram plan={plan} snapshot={snapshot} fresh={snapshotFresh} actionError={actionError}
                  renderNode={(node, sheet) => <HmiCanvasNode key={node.id} node={node} snapshot={snapshot}
                    snapshotFresh={snapshotFresh} spawn={spawn} selected={null} mode={mode}
                    controlsView dragPos={null} history={history} onPointerDown={onNodePointerDown}
                    onAction={sheet ? (id, action, value, done) => requestAction(id, action, value, done, sheet) : requestAction} />} />
              </div>
              return <OperatorBlock key={block.nodes[0].id} block={block} flow={flow} diagram={diagram}>
                {block.nodes.map((n) => {
                  const effNode = resizeSize ? applyResizeOverride(n, resizeSize) : n
                  // Static decoration needs no live bindings or history. Keep
                  // these memoized while data-bearing nodes follow the scan.
                  const staticArt = (n.type === "shape" || n.type === "text") && Object.keys(n.bind).length === 0
                  return (
                    <HmiCanvasNode
                      key={n.id}
                      node={effNode}
                      snapshot={staticArt ? null : snapshot}
                      snapshotFresh={staticArt || snapshotFresh}
                      spawn={spawn}
                      selected={selected}
                      mode={mode}
                      controlsView={flow && !diagram}
                      dragPos={dragPos}
                      history={history}
                      onPointerDown={onNodePointerDown}
                      onAction={requestAction}
                    />
                  )
                })}
              </OperatorBlock>
            })}
            {/* Direct resize grips on the selected node in Arrange mode */}
            {mode === "arrange" && selected && beginResize && (() => {
              const hit = findNodeAbs(doc.root, selected, 0, 0)
              if (!hit) return null
              const { node: selNode, x: ax, y: ay } = hit
              const bx = dragPos?.id === selNode.id ? dragPos.x : ax
              const by = dragPos?.id === selNode.id ? dragPos.y : ay
              const bw = resizeSize?.id === selNode.id ? resizeSize.w : (selNode.w || 120)
              const bh = resizeSize?.id === selNode.id ? resizeSize.h : (selNode.h || 32)
              return (
                <>
                  <div
                    role="presentation"
                    title="Resize width"
                    onPointerDown={(e) => onResizeHandleDown(selNode, "e", e)}
                    className="absolute z-20 size-2.5 cursor-ew-resize rounded-[2px] border border-ring bg-background"
                    style={{ left: bx + bw - 5, top: by + bh / 2 - 5 }}
                  />
                  <div
                    role="presentation"
                    title="Resize height"
                    onPointerDown={(e) => onResizeHandleDown(selNode, "s", e)}
                    className="absolute z-20 size-2.5 cursor-ns-resize rounded-[2px] border border-ring bg-background"
                    style={{ left: bx + bw / 2 - 5, top: by + bh - 5 }}
                  />
                  <div
                    role="presentation"
                    title="Resize element"
                    onPointerDown={(e) => onResizeHandleDown(selNode, "se", e)}
                    className="absolute z-20 size-3 cursor-nwse-resize rounded-[2px] border-2 border-ring bg-background"
                    style={{ left: bx + bw - 6, top: by + bh - 6 }}
                  />
                </>
              )
            })()}
          </div>
        </div>
      </div>
    </>
  )
}

const MAX_HMI_TREE_DEPTH = 32

function applyResizeOverride(
  node: HmiNode,
  resize: { id: string; w: number; h: number },
  depth = 0,
): HmiNode {
  if (depth > MAX_HMI_TREE_DEPTH) return node
  if (node.id === resize.id) {
    return { ...node, w: resize.w, h: resize.h }
  }
  if (node.type === "group") {
    let changed = false
    const nextChildren = node.children.map((child) => {
      const updated = applyResizeOverride(child, resize, depth + 1)
      if (updated !== child) changed = true
      return updated
    })
    return changed ? { ...node, children: nextChildren } : node
  }
  return node
}

/** Same lookup as findNode, but accumulating group offsets into canvas
 *  coordinates for the resize handles at the root layer. */
function findNodeAbs(
  n: HmiNode,
  id: string,
  baseX: number,
  baseY: number,
  depth = 0,
): { node: HmiNode; x: number; y: number } | null {
  if (depth > MAX_HMI_TREE_DEPTH) return null
  const ax = baseX + n.x
  const ay = baseY + n.y
  if (n.id === id) return { node: n, x: ax, y: ay }
  if (n.type === "group") {
    for (const c of n.children) {
      const hit = findNodeAbs(c, id, ax, ay, depth + 1)
      if (hit) return hit
    }
  }
  return null
}
