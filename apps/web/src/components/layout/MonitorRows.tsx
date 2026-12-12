import { useLayoutEffect, useRef, useState, type ReactNode } from "react"

import "./monitor-rows.css"
import type { VarValue } from "@/types/generated/VarValue"

export const WINDOW_THRESHOLD = 100
const OVERSCAN = 10
const ROW_HEIGHT = 40 // .ia2-readings tr

/** Keep the native table, sticky header and normal scrolling. Never unmount
 * an active editor when the operator scrolls away to compare another value. */
export function MonitorRows({ variables, renderRow }: {
  variables: VarValue[]
  renderRow: (value: VarValue, key: string, rowIndex: number, top?: number) => ReactNode
}) {
  const body = useRef<HTMLTableSectionElement>(null)
  const [range, setRange] = useState({ start: 0, end: 40 })
  const [focused, setFocused] = useState<number | null>(null)
  const count = variables.length
  const windowed = count > WINDOW_THRESHOLD

  useLayoutEffect(() => {
    const tbody = body.current
    const table = tbody?.closest("table")
    const scroller = table?.parentElement
    if (!windowed || !tbody || !scroller) return

    const measure = () => {
      const offset = scroller.getBoundingClientRect().top - tbody.getBoundingClientRect().top
      const start = Math.min(count - 1, Math.max(0, Math.floor(offset / ROW_HEIGHT) - OVERSCAN))
      const end = Math.min(count, Math.max(start + 1,
        Math.ceil((offset + scroller.clientHeight) / ROW_HEIGHT) + OVERSCAN))
      setRange(old => old.start === start && old.end === end
        ? old : { start, end })
    }
    measure()
    scroller.addEventListener("scroll", measure, { passive: true })
    const resize = new ResizeObserver(measure)
    resize.observe(scroller)
    // Alarms and the pinned trend above the table can move it independently.
    for (const child of scroller.children) resize.observe(child)
    const changes = new MutationObserver(() => {
      for (const child of scroller.children) resize.observe(child)
      measure()
    })
    changes.observe(scroller, { childList: true })
    return () => {
      changes.disconnect()
      resize.disconnect()
      scroller.removeEventListener("scroll", measure)
    }
  }, [windowed, count])

  const start = windowed ? Math.min(range.start, count - 1) : 0
  const end = windowed ? Math.min(range.end, count) : count
  const rows: ReactNode[] = []
  const seen = new Map<string, number>()
  const add = (i: number) => {
    const variable = variables[i]
    const occurrence = seen.get(variable.name) ?? 0
    seen.set(variable.name, occurrence + 1)
    rows.push(renderRow(variable, `${variable.name}#${occurrence}`, i + 2, windowed ? i * ROW_HEIGHT : undefined))
  }
  if (focused != null && focused < start) add(focused)
  for (let i = start; i < end; i++) add(i)
  if (focused != null && focused >= end && focused < count) add(focused)

  return (
    <tbody ref={body}
      style={windowed ? { height: count * ROW_HEIGHT, position: "relative" } : undefined}
      onFocusCapture={event => {
        if (windowed) setFocused(Number(event.target.closest("tr")?.getAttribute("aria-rowindex")) - 2)
      }}
      onBlurCapture={() => setFocused(null)}
    >
      {rows}
    </tbody>
  )
}
