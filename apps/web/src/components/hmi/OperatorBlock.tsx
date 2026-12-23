import { useLayoutEffect, useRef, useState, type ReactNode } from "react"
import { ChevronLeft, ChevronRight } from "lucide-react"
import { Button } from "@/components/ui/button"
import { hasControls, type OperatorSection } from "./operator-layout"

// The same widgets stay mounted across views. With display: contents these
// wrappers do not change the containing block for Fit or Arrange.
export function OperatorBlock({ block, flow, diagram, children }: {
  block: OperatorSection
  flow: boolean
  diagram: boolean
  children: ReactNode
}) {
  const frame = block.nodes[0]
  const kind = block.kind === "diagram" && !diagram
    ? (hasControls(block.nodes) ? "panel" : "empty")
    : block.kind
  const viewport = useRef<HTMLDivElement>(null)
  const [edges, setEdges] = useState({ left: false, right: false })

  useLayoutEffect(() => {
    const el = viewport.current
    if (!el || !diagram) return
    function measure() {
      if (!el) return
      const left = el.scrollLeft > 1
      const right = el.scrollLeft + el.clientWidth < el.scrollWidth - 1
      setEdges(prev => prev.left === left && prev.right === right ? prev : { left, right })
    }
    measure()
    const observer = typeof ResizeObserver === "undefined" ? null : new ResizeObserver(measure)
    observer?.observe(el)
    el.addEventListener("scroll", measure)
    return () => {
      observer?.disconnect()
      el.removeEventListener("scroll", measure)
    }
  }, [diagram, frame.w])

  function pan(direction: number) {
    const el = viewport.current
    if (el) el.scrollBy({ left: direction * el.clientWidth * 0.8 })
  }

  return (
    <div className={flow ? "hmi-block" : "contents"} data-block={kind} data-content={frame.type}>
      {diagram && (edges.left || edges.right) && (
        <div className="flex items-center gap-2 text-sm font-medium">
          <span className="mr-auto">Process diagram</span>
          <Button size="icon-lg" variant="ghost" aria-label="Pan diagram left" disabled={!edges.left} onClick={() => pan(-1)}><ChevronLeft /></Button>
          <Button size="icon-lg" variant="ghost" aria-label="Pan diagram right" disabled={!edges.right} onClick={() => pan(1)}><ChevronRight /></Button>
        </div>
      )}
      <div ref={viewport} className={diagram ? "overflow-auto" : "contents"}>
        <div className={diagram ? "hmi-drawing" : flow ? "hmi-controls-view" : "contents"}
          style={diagram ? { width: frame.w, height: frame.h } : undefined}>
          <div className={diagram ? "absolute" : "contents"}
            style={diagram ? { left: -frame.x, top: -frame.y } : undefined}>
            {children}
          </div>
        </div>
      </div>
    </div>
  )
}
