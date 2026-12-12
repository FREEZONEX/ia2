import {
  ArrowLeftRight,
  Lock,
  ChevronDown,
  ChevronRight,
  Cpu,
  FileCode2,
  Search,
  Trash2,
  X,
} from "@/components/ui/icons"
import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react"

import { Button } from "@/components/ui/button"
import { Input } from "@/components/ui/input"
import { NumberCell } from "@/components/ui/number-cell"
import { buildDeviceGroups, chPortKey, type WiringProblem } from "./ioWiring"
import { DeviceLink, InputSignal, PlcReading } from "./IoFeedback"
import { cn } from "@/lib/utils"
import type { Device } from "@/types/generated/Device"
import type { Direction } from "@/types/generated/Direction"
import type { Mapping } from "@/types/generated/Mapping"
import type { VarSnapshot } from "@/types/generated/VarSnapshot"
import type { VariableInfo } from "@/types/generated/VariableInfo"

interface PortCoord {
  x: number
  y: number
  visible: boolean
}

type DragOrigin =
  | { side: "var"; application: string; variable: string; varDirection: string; x: number; y: number }
  | { side: "ch"; device: string; channel: string; readOnly: boolean; x: number; y: number }

type HoverTarget =
  | { side: "var"; application: string; variable: string; varDirection: string }
  | { side: "ch"; device: string; channel: string; readOnly: boolean }

function varPortKey(application: string, variable: string): string {
  return `${application}::${variable}`
}

function inferDirection(varDirection: string, chReadOnly: boolean): Direction {
  if (chReadOnly) return "input"
  if (varDirection === "input") return "input"
  return "output"
}

function bezierCable(x1: number, y1: number, x2: number, y2: number): string {
  const dx = Math.abs(x2 - x1)
  const c = Math.max(44, Math.min(180, dx * 0.48))
  return `M ${x1} ${y1} C ${x1 + c} ${y1}, ${x2 - c} ${y2}, ${x2} ${y2}`
}

export function IoPatchbay({
  applications,
  varsByApp,
  devices,
  mappings,
  lastSnapshot,
  fresh = true,
  problems,
  isRunning,
  onAddMapping,
  onUpdateMapping,
  onRemoveMapping,
  onSelectDevice,
}: {
  applications: string[]
  varsByApp: Record<string, VariableInfo[]>
  devices: Device[]
  mappings: Mapping[]
  lastSnapshot?: VarSnapshot | null
  fresh?: boolean
  problems?: Map<number, WiringProblem>
  isRunning: boolean
  onAddMapping: (mapping: Mapping) => void
  onUpdateMapping: (idx: number, patch: Partial<Mapping>) => void
  onRemoveMapping: (idx: number) => void
  onSelectDevice?: (name: string) => void
}) {
  const stageRef = useRef<HTMLDivElement | null>(null)
  const leftScrollRef = useRef<HTMLDivElement | null>(null)
  const rightScrollRef = useRef<HTMLDivElement | null>(null)

  const [varQuery, setVarQuery] = useState("")
  const [chQuery, setChQuery] = useState("")
  const [portFilter, setPortFilter] = useState<"all" | "mapped" | "unmapped">("all")
  const [collapsedApps, setCollapsedApps] = useState<Record<string, boolean>>({})
  const [collapsedDevs, setCollapsedDevs] = useState<Record<string, boolean>>({})

  const [selectedIdx, setSelectedIdx] = useState<number | null>(null)
  const [hoveredIdx, setHoveredIdx] = useState<number | null>(null)
  const [hoveredVarKey, setHoveredVarKey] = useState<string | null>(null)
  const [hoveredChKey, setHoveredChKey] = useState<string | null>(null)

  // Drag-to-wire & click-to-wire state
  const [drag, setDrag] = useState<{
    origin: DragOrigin
    startX: number
    startY: number
    cursorX: number
    cursorY: number
    moved: boolean
    hover: HoverTarget | null
  } | null>(null)
  const [armed, setArmed] = useState<HoverTarget | null>(null)

  const removeAt = useCallback(
    (idx: number) => {
      onRemoveMapping(idx)
      setSelectedIdx((cur) => {
        if (cur == null) return null
        if (cur === idx) return null
        return idx < cur ? cur - 1 : cur
      })
    },
    [onRemoveMapping],
  )

  // Measured port coordinates relative to `stageRef`
  const [varPorts, setVarPorts] = useState<Record<string, PortCoord>>({})
  const [chPorts, setChPorts] = useState<Record<string, PortCoord>>({})
  const [stageBox, setStageBox] = useState<{ w: number; h: number; bodyTop: number; bodyBottom: number }>({
    w: 0,
    h: 0,
    bodyTop: 0,
    bodyBottom: 0,
  })

  // Keep selectedIdx valid when mappings change
  useEffect(() => {
    if (selectedIdx != null && selectedIdx >= mappings.length) {
      setSelectedIdx(null)
    }
  }, [mappings.length, selectedIdx])

  // Escape cancels armed/drag/selection; Delete/Backspace disconnects selected cable
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      const target = e.target as HTMLElement | null
      if (e.defaultPrevented || document.querySelector('[role="dialog"], [role="alertdialog"]')) return
      if (target && target !== document.body && !stageRef.current?.parentElement?.contains(target)) return
      const inInput =
        target &&
        (target.tagName === "INPUT" ||
          target.tagName === "TEXTAREA" ||
          target.tagName === "SELECT" ||
          target.isContentEditable)
      if (e.key === "Escape") {
        setArmed(null)
        setDrag(null)
        setSelectedIdx(null)
      } else if ((e.key === "Delete" || e.key === "Backspace") && !inInput && selectedIdx != null) {
        e.preventDefault()
        removeAt(selectedIdx)
      }
    }
    window.addEventListener("keydown", onKey)
    return () => window.removeEventListener("keydown", onKey)
  }, [selectedIdx, removeAt])

  const { mappedVarKeys, wireDirByVar, mappedChKeys, wireDirByCh } = useMemo(() => {
    const varKeys = new Set<string>()
    const varDirs = new Map<string, Direction>()
    const chKeys = new Set<string>()
    const chDirs = new Map<string, Direction>()
    for (const m of mappings) {
      if (m.application && m.variable) {
        const vk = varPortKey(m.application, m.variable)
        varKeys.add(vk)
        if (!varDirs.has(vk)) varDirs.set(vk, m.direction)
      }
      if (m.device && m.channel) {
        const ck = chPortKey(m.device, m.channel)
        chKeys.add(ck)
        if (!chDirs.has(ck)) chDirs.set(ck, m.direction)
      }
    }
    return {
      mappedVarKeys: varKeys,
      wireDirByVar: varDirs,
      mappedChKeys: chKeys,
      wireDirByCh: chDirs,
    }
  }, [mappings])

  const appGroups = useMemo(() => {
    const q = varQuery.trim().toLowerCase()
    const allApps = Array.from(
      new Set([
        ...applications,
        ...mappings.map((m) => m.application).filter(Boolean),
      ]),
    )
    return allApps
      .map((app) => {
        const declared = (varsByApp[app] ?? []).filter(
          (v) => v.direction !== "fb_instance",
        )
        const names = new Map(declared.map((v) => [v.name, v]))
        for (const m of mappings) {
          if (m.application === app && m.variable && !names.has(m.variable)) {
            names.set(m.variable, { name: m.variable, type_name: "?", direction: m.direction })
          }
        }
        const all = Array.from(names.values())
        const filtered = all.filter((v) => {
          const k = varPortKey(app, v.name)
          if (portFilter === "mapped" && !mappedVarKeys.has(k)) return false
          if (portFilter === "unmapped" && mappedVarKeys.has(k)) return false
          if (!q) return true
          return `${app} ${v.name} ${v.type_name}`.toLowerCase().includes(q)
        })
        return { app, total: all.length, vars: filtered }
      })
      .filter((g) => g.total > 0)
  }, [applications, varsByApp, mappings, varQuery, portFilter, mappedVarKeys])

  const allDevices = useMemo(() => buildDeviceGroups(devices, mappings), [devices, mappings])
  const channelIndex = useMemo(() => new Map(allDevices.flatMap((g) =>
    g.channels.map((c) => [chPortKey(g.name, c.name), c] as const),
  )), [allDevices])
  const deviceGroups = useMemo(() => {
    const q = chQuery.trim().toLowerCase()
    return allDevices.map((g) => ({
      ...g,
      channels: g.channels.filter((ch) => {
        const key = chPortKey(g.name, ch.name)
        if (portFilter === "mapped" && !mappedChKeys.has(key)) return false
        if (portFilter === "unmapped" && mappedChKeys.has(key)) return false
        return !q || `${g.name} ${ch.name} ${ch.tag}`.toLowerCase().includes(q)
      }),
    }))
  }, [allDevices, chQuery, mappedChKeys, portFilter])

  const measurePorts = useCallback(() => {
    const stage = stageRef.current
    if (!stage) return
    const sr = stage.getBoundingClientRect()
    const leftRect = leftScrollRef.current?.getBoundingClientRect()
    const rightRect = rightScrollRef.current?.getBoundingClientRect()

    const nextVars: Record<string, PortCoord> = {}
    stage.querySelectorAll<HTMLElement>("[data-var-port]").forEach((el) => {
      const key = el.dataset.varPort
      if (!key) return
      const r = el.getBoundingClientRect()
      const cy = r.top + r.height / 2
      const visible = !leftRect || (cy >= leftRect.top + 4 && cy <= leftRect.bottom - 4)
      nextVars[key] = {
        x: r.left + r.width / 2 - sr.left,
        y: cy - sr.top,
        visible,
      }
    })

    const nextChs: Record<string, PortCoord> = {}
    stage.querySelectorAll<HTMLElement>("[data-ch-port]").forEach((el) => {
      const key = el.dataset.chPort
      if (!key) return
      const r = el.getBoundingClientRect()
      const cy = r.top + r.height / 2
      const visible = !rightRect || (cy >= rightRect.top + 4 && cy <= rightRect.bottom - 4)
      nextChs[key] = {
        x: r.left + r.width / 2 - sr.left,
        y: cy - sr.top,
        visible,
      }
    })

    const bodyTop = Math.max(
      leftRect ? leftRect.top - sr.top : 0,
      rightRect ? rightRect.top - sr.top : 0,
    )
    const bodyBottom = Math.min(
      leftRect ? leftRect.bottom - sr.top : sr.height,
      rightRect ? rightRect.bottom - sr.top : sr.height,
    )

    setVarPorts(nextVars)
    setChPorts(nextChs)
    setStageBox({ w: sr.width, h: sr.height, bodyTop, bodyBottom })
  }, [])

  // Measure on layout changes, filter changes, collapse toggles, and resize.
  useLayoutEffect(() => {
    measurePorts()
  }, [measurePorts, appGroups, deviceGroups, collapsedApps, collapsedDevs, mappings.length, selectedIdx])

  useEffect(() => {
    const stage = stageRef.current
    if (!stage) return
    let raf: number | null = null
    const schedule = () => {
      if (raf != null) return
      raf = requestAnimationFrame(() => {
        raf = null
        measurePorts()
      })
    }
    const ro = typeof ResizeObserver !== "undefined" ? new ResizeObserver(schedule) : null
    ro?.observe(stage)
    const l = leftScrollRef.current
    const r = rightScrollRef.current
    l?.addEventListener("scroll", schedule, { passive: true })
    r?.addEventListener("scroll", schedule, { passive: true })
    window.addEventListener("resize", schedule, { passive: true })
    return () => {
      if (raf != null) cancelAnimationFrame(raf)
      ro?.disconnect()
      l?.removeEventListener("scroll", schedule)
      r?.removeEventListener("scroll", schedule)
      window.removeEventListener("resize", schedule)
    }
  }, [measurePorts])

  const commitConnection = useCallback(
    (
      application: string,
      variable: string,
      varDirection: string,
      device: string,
      channel: string,
      chReadOnly: boolean,
    ) => {
      const existingIdx = mappings.findIndex(
        (m) =>
          m.application === application &&
          m.variable === variable &&
          m.device === device &&
          m.channel === channel,
      )
      if (existingIdx >= 0) {
        setSelectedIdx(existingIdx)
        return
      }
      const target = channelIndex.get(chPortKey(device, channel))
      const direction = target?.outputOnly ? "output" : inferDirection(varDirection, target?.readOnly ?? chReadOnly)
      onAddMapping({ application, variable, direction, device, channel })
      setSelectedIdx(mappings.length)
    },
    [mappings, onAddMapping, channelIndex],
  )

  // Preserve the same pairing rules for mouse, touch, keyboard and assistive technology.
  const choosePort = (port: HoverTarget) => {
    if (armed && armed.side !== port.side) {
      const v = port.side === "var" ? port : armed
      const ch = port.side === "ch" ? port : armed
      if (v.side === "var" && ch.side === "ch") {
        commitConnection(v.application, v.variable, v.varDirection, ch.device, ch.channel, ch.readOnly)
      }
      setArmed(null)
      return
    }
    const same = port.side === "var"
      ? armed?.side === "var" && armed.application === port.application && armed.variable === port.variable
      : armed?.side === "ch" && armed.device === port.device && armed.channel === port.channel
    setArmed(same ? null : port)
    setSelectedIdx(null)
  }

  const dragRef = useRef(drag)
  dragRef.current = drag
  const chooseRef = useRef(choosePort)
  chooseRef.current = choosePort
  const commitRef = useRef(commitConnection)
  commitRef.current = commitConnection
  const isDragging = drag !== null

  // Mount global pointer listeners ONCE per drag gesture (never per mousemove pixel).
  useEffect(() => {
    if (!isDragging) return

    const resolveHover = (
      side: DragOrigin["side"],
      clientX: number,
      clientY: number,
      fallbackTarget: EventTarget | null,
    ): HoverTarget | null => {
      const els: Element[] =
        typeof document.elementsFromPoint === "function"
          ? document.elementsFromPoint(clientX, clientY)
          : fallbackTarget instanceof Element
            ? [fallbackTarget]
            : []
      const candidates =
        els.length > 0
          ? els
          : fallbackTarget instanceof Element
            ? [fallbackTarget]
            : []
      for (const el of candidates) {
        if (!(el instanceof HTMLElement)) continue
        if (side === "var") {
          const row = el.closest<HTMLElement>("[data-ch-row]")
          if (row) {
            return {
              side: "ch",
              device: row.dataset.chDevice ?? "",
              channel: row.dataset.chName ?? "",
              readOnly: row.dataset.chRo === "true",
            }
          }
        } else {
          const row = el.closest<HTMLElement>("[data-var-row]")
          if (row) {
            return {
              side: "var",
              application: row.dataset.varApp ?? "",
              variable: row.dataset.varName ?? "",
              varDirection: row.dataset.varDir ?? "local",
            }
          }
        }
      }
      return null
    }

    const onMove = (e: PointerEvent) => {
      const cur = dragRef.current
      if (!cur) return
      const sr = stageRef.current?.getBoundingClientRect()
      const cx = sr ? e.clientX - sr.left : e.clientX
      const cy = sr ? e.clientY - sr.top : e.clientY
      const moved = cur.moved || Math.hypot(cx - cur.startX, cy - cur.startY) > 5
      const hover = resolveHover(cur.origin.side, e.clientX, e.clientY, e.target)
      const next = { ...cur, cursorX: cx, cursorY: cy, moved, hover }
      dragRef.current = next
      setDrag(next)
    }

    const onUp = (e: PointerEvent) => {
      const cur = dragRef.current
      if (!cur) return
      const origin = cur.origin
      const sr = stageRef.current?.getBoundingClientRect()
      const cx = sr ? e.clientX - sr.left : cur.cursorX
      const cy = sr ? e.clientY - sr.top : cur.cursorY
      const moved = cur.moved || Math.hypot(cx - cur.startX, cy - cur.startY) > 5
      const hover = resolveHover(origin.side, e.clientX, e.clientY, e.target)
      dragRef.current = null
      setDrag(null)

      if (moved && hover) {
        setArmed(null)
        if (origin.side === "var" && hover.side === "ch") {
          commitRef.current(
            origin.application,
            origin.variable,
            origin.varDirection,
            hover.device,
            hover.channel,
            hover.readOnly,
          )
        } else if (origin.side === "ch" && hover.side === "var") {
          commitRef.current(
            hover.application,
            hover.variable,
            hover.varDirection,
            origin.device,
            origin.channel,
            origin.readOnly,
          )
        }
        return
      }

      if (!moved) chooseRef.current(origin)
    }

    const onCancel = () => {
      dragRef.current = null
      setDrag(null)
    }
    window.addEventListener("pointermove", onMove)
    window.addEventListener("pointerup", onUp)
    window.addEventListener("pointercancel", onCancel)
    window.addEventListener("blur", onCancel)
    return () => {
      window.removeEventListener("pointermove", onMove)
      window.removeEventListener("pointerup", onUp)
      window.removeEventListener("pointercancel", onCancel)
      window.removeEventListener("blur", onCancel)
    }
  }, [isDragging])

  const startVarDrag = (
    e: React.PointerEvent,
    application: string,
    variable: string,
    varDirection: string,
  ) => {
    if (e.button !== 0) return
    e.preventDefault()
    const key = varPortKey(application, variable)
    const sr = stageRef.current?.getBoundingClientRect()
    const port = varPorts[key]
    const startX = sr ? e.clientX - sr.left : e.clientX
    const startY = sr ? e.clientY - sr.top : e.clientY
    const x = port ? port.x : startX
    const y = port ? port.y : startY
    const next = {
      origin: { side: "var" as const, application, variable, varDirection, x, y },
      startX,
      startY,
      cursorX: startX,
      cursorY: startY,
      moved: false,
      hover: null,
    }
    dragRef.current = next
    setDrag(next)
  }

  const startChDrag = (
    e: React.PointerEvent,
    device: string,
    channel: string,
    readOnly: boolean,
  ) => {
    if (e.button !== 0) return
    e.preventDefault()
    const key = chPortKey(device, channel)
    const sr = stageRef.current?.getBoundingClientRect()
    const port = chPorts[key]
    const startX = sr ? e.clientX - sr.left : e.clientX
    const startY = sr ? e.clientY - sr.top : e.clientY
    const x = port ? port.x : startX
    const y = port ? port.y : startY
    const next = {
      origin: { side: "ch" as const, device, channel, readOnly, x, y },
      startX,
      startY,
      cursorX: startX,
      cursorY: startY,
      moved: false,
      hover: null,
    }
    dragRef.current = next
    setDrag(next)
  }

  // Compute live preview path (magnetically snaps when hovering opposite target)
  const previewPath = useMemo(() => {
    if (!drag || !drag.moved) return null
    const { origin, cursorX, cursorY, hover } = drag
    let tx = cursorX
    let ty = cursorY
    let snapped = false
    let dir: Direction = "output"
    if (origin.side === "var") {
      if (hover?.side === "ch") {
        const p = chPorts[chPortKey(hover.device, hover.channel)]
        if (p) {
          tx = p.x
          ty = p.y
          snapped = true
        }
        dir = inferDirection(origin.varDirection, hover.readOnly)
      } else {
        dir = origin.varDirection === "input" ? "input" : "output"
      }
      return { d: bezierCable(origin.x, origin.y, tx, ty), tx, ty, snapped, dir }
    } else {
      if (hover?.side === "var") {
        const p = varPorts[varPortKey(hover.application, hover.variable)]
        if (p) {
          tx = p.x
          ty = p.y
          snapped = true
        }
        dir = inferDirection(hover.varDirection, origin.readOnly)
      } else {
        dir = origin.readOnly ? "input" : "output"
      }
      return { d: bezierCable(tx, ty, origin.x, origin.y), tx, ty, snapped, dir }
    }
  }, [drag, varPorts, chPorts])

  const selectedMapping = selectedIdx != null ? mappings[selectedIdx] ?? null : null
  const selectedChannel = selectedMapping
    ? channelIndex.get(chPortKey(selectedMapping.device, selectedMapping.channel))
    : undefined
  const directionLocked = selectedMapping?.direction === "input"
    ? selectedChannel?.readOnly
    : selectedChannel?.outputOnly
  const inputCount = useMemo(() => mappings.filter((m) => m.direction === "input").length, [mappings])
  const anyHighlight =
    hoveredIdx != null || hoveredVarKey != null || hoveredChKey != null || selectedIdx != null

  return (
    <div className="flex min-h-0 flex-1 flex-col overflow-hidden">
      <div className="flex min-h-9 shrink-0 flex-wrap items-center gap-x-4 gap-y-1 border-b border-border bg-card px-4 py-1 text-xs md:px-6">
        <div className="inline-flex rounded border border-border bg-secondary/40 p-0.5 text-xs" role="group" aria-label="Show ports">
          {(["all", "mapped", "unmapped"] as const).map((f) => (
            <button
              key={f}
              type="button"
              aria-pressed={portFilter === f}
              onClick={() => setPortFilter(f)}
              className={cn(
                "rounded px-2 py-1 capitalize transition-colors",
                portFilter === f
                  ? "bg-background font-medium text-foreground shadow-xs"
                  : "text-muted-foreground hover:text-foreground",
              )}
            >
              {f}
            </button>
          ))}
        </div>
        <span className="font-mono text-trend">← {inputCount} in</span>
        <span className="font-mono text-highlight">{mappings.length - inputCount} out →</span>
        <span role="status" className="min-w-32 flex-1 truncate text-muted-foreground">
          {armed ? (
            <>
              <strong className="font-mono text-foreground">
                {armed.side === "var" ? `${armed.application}.${armed.variable}` : `${armed.device}/${armed.channel}`}
              </strong>
              {armed.side === "var" ? " · Select a channel" : " · Select a variable"}
            </>
          ) : isRunning && !fresh ? (
            <span className="text-warn">Stale snapshot · Showing last PLC values</span>
          ) : isRunning ? (
            "PLC values · Moving lines show fresh inputs"
          ) : (
            "Drag or select two ports to connect"
          )}
        </span>
        {armed && <Button size="xs" variant="ghost" onClick={() => setArmed(null)}>Cancel</Button>}
      </div>
      <div className="flex min-h-0 flex-1 overflow-x-auto">
      <div
        ref={stageRef}
        className={cn(
          "ia2-diagram-grid relative flex min-h-0 min-w-[640px] flex-1 select-none items-stretch justify-between gap-4 overflow-hidden px-4 py-3 md:px-6",
          drag?.moved && "cursor-crosshair",
        )}
        onClick={(e) => {
          if (e.target === e.currentTarget) {
            setSelectedIdx(null)
            setArmed(null)
          }
        }}
      >
        {/* LEFT COLUMN — PLC Program Variables */}
        <section
          aria-label="Program variables"
          className="z-10 flex w-[37%] min-w-[263px] max-w-[408px] flex-col overflow-hidden rounded-md border border-border bg-card/95 shadow-xs backdrop-blur-xs"
        >
          <div className="flex min-h-11 shrink-0 items-center justify-between gap-2 border-b border-border px-3 py-2">
            <span className="text-xs font-semibold tracking-wide text-foreground">
              Program variables
            </span>
            <span className="font-mono text-[11px] text-muted-foreground">
              {appGroups.reduce((total, group) => total + group.vars.length, 0)}
            </span>
          </div>
          <div className="shrink-0 border-b border-border px-2.5 py-1.5">
            <label className="flex h-7 items-center gap-1.5 rounded border border-input bg-background px-2">
              <Search className="size-3.5 shrink-0 text-muted-foreground" />
              <input
                value={varQuery}
                onChange={(e) => setVarQuery(e.target.value)}
                placeholder="Filter variables"
                className="min-w-0 flex-1 bg-transparent text-xs outline-none"
              />
              {varQuery && (
                <button
                  type="button"
                  onClick={() => setVarQuery("")}
                  aria-label="Clear variable filter"
                  className="text-muted-foreground hover:text-foreground"
                >
                  <X className="size-3" />
                </button>
              )}
            </label>
          </div>
          <div ref={leftScrollRef} className="min-h-0 flex-1 overflow-y-auto py-1">
            {appGroups.every((g) => !g.vars.length) ? (
              <div className="px-3 py-6 text-center text-xs text-muted-foreground">
                {appGroups.length ? "No matching variables." : "No variables declared yet."}
              </div>
            ) : (
              appGroups.map((g) => {
                const collapsed = collapsedApps[g.app] ?? false
                return (
                  <div key={g.app} className="mb-1">
                    <button
                      type="button"
                      onClick={() =>
                        setCollapsedApps((prev) => ({ ...prev, [g.app]: !collapsed }))
                      }
                      className="flex h-8 w-full items-center gap-1.5 px-2.5 py-1.5 text-left text-xs font-medium text-muted-foreground hover:bg-accent/40 hover:text-foreground"
                    >
                      {collapsed ? (
                        <ChevronRight className="size-3 shrink-0" />
                      ) : (
                        <ChevronDown className="size-3 shrink-0" />
                      )}
                      <FileCode2 className="size-3 shrink-0" />
                      <span className="min-w-0 flex-1 truncate font-mono text-foreground">
                        {g.app}
                      </span>
                      <span className="font-mono text-[11px]">{g.vars.length}</span>
                    </button>
                    {!collapsed &&
                      g.vars.map((v) => {
                        const key = varPortKey(g.app, v.name)
                        const isWired = mappedVarKeys.has(key)
                        const isArmed =
                          armed?.side === "var" &&
                          armed.application === g.app &&
                          armed.variable === v.name
                        const isDropHover =
                          drag?.moved &&
                          drag.hover?.side === "var" &&
                          drag.hover.application === g.app &&
                          drag.hover.variable === v.name
                        const wireDir = wireDirByVar.get(key)
                        return (
                          <button
                            type="button"
                            key={key}
                            aria-label={`Wire ${g.app}.${v.name}`}
                            aria-pressed={isArmed}
                            onClick={(e) => {
                              if (e.detail === 0) choosePort({ side: "var", application: g.app, variable: v.name, varDirection: v.direction })
                            }}
                            data-var-row=""
                            data-var-app={g.app}
                            data-var-name={v.name}
                            data-var-dir={v.direction}
                            onPointerDown={(e) => startVarDrag(e, g.app, v.name, v.direction)}
                            onMouseEnter={() => setHoveredVarKey(key)}
                            onMouseLeave={() =>
                              setHoveredVarKey((cur) => (cur === key ? null : cur))
                            }
                            className={cn(
                              "group flex h-10 w-full cursor-grab text-left focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-ring items-center gap-2 pl-5 pr-2.5 text-xs transition-colors active:cursor-grabbing",
                              isDropHover
                                ? "bg-highlight/15 ring-1 ring-inset ring-highlight"
                                : isArmed
                                  ? "bg-accent ring-1 ring-inset ring-ring"
                                  : hoveredVarKey === key
                                    ? "bg-accent/60"
                                    : "hover:bg-accent/40",
                            )}
                          >
                            <span
                              className="min-w-0 flex-1 truncate font-mono text-[13px] text-foreground"
                              title={`${g.app}.${v.name}`}
                            >
                              {v.name}
                            </span>
                            {isRunning && (
                              <PlcReading application={g.app} variable={v.name} fresh={fresh} snapshot={lastSnapshot} />
                            )}
                            <span className="shrink-0 font-mono text-[11px] text-muted-foreground">
                              {v.type_name}
                            </span>
                            <span
                              data-var-port={key}
                              className={cn(
                                "ml-1 size-3.5 shrink-0 rounded-full border-2 transition-transform",
                                isDropHover || isArmed
                                  ? "scale-125 border-highlight bg-highlight"
                                  : isWired
                                    ? wireDir === "input"
                                      ? "border-trend bg-trend"
                                      : "border-highlight bg-highlight"
                                    : "border-muted-foreground/50 bg-background group-hover:scale-110 group-hover:border-foreground",
                              )}
                            />
                          </button>
                        )
                      })}
                  </div>
                )
              })
            )}
          </div>
        </section>

        {/* RIGHT COLUMN — Field Device Channels */}
        <section
          aria-label="Device channels"
          className="z-10 flex w-[37%] min-w-[263px] max-w-[408px] flex-col overflow-hidden rounded-md border border-border bg-card/95 shadow-xs backdrop-blur-xs"
        >
          <div className="flex min-h-11 shrink-0 items-center justify-between gap-2 border-b border-border px-3 py-2">
            <span className="text-xs font-semibold tracking-wide text-foreground">
              Device channels
            </span>
            <span className="font-mono text-[11px] text-muted-foreground">
              {deviceGroups.reduce((total, group) => total + group.channels.length, 0)}
            </span>
          </div>
          <div className="shrink-0 border-b border-border px-2.5 py-1.5">
            <label className="flex h-7 items-center gap-1.5 rounded border border-input bg-background px-2">
              <Search className="size-3.5 shrink-0 text-muted-foreground" />
              <input
                value={chQuery}
                onChange={(e) => setChQuery(e.target.value)}
                placeholder="Filter channels"
                className="min-w-0 flex-1 bg-transparent text-xs outline-none"
              />
              {chQuery && (
                <button
                  type="button"
                  onClick={() => setChQuery("")}
                  aria-label="Clear channel filter"
                  className="text-muted-foreground hover:text-foreground"
                >
                  <X className="size-3" />
                </button>
              )}
            </label>
          </div>
          <div ref={rightScrollRef} className="min-h-0 flex-1 overflow-y-auto py-1">
            {deviceGroups.length === 0 ? (
              <div className="px-3 py-6 text-center text-xs text-muted-foreground">
                No devices configured yet.
              </div>
            ) : (
              deviceGroups.map((g) => {
                const collapsed = collapsedDevs[g.name] ?? false
                return (
                  <div key={g.name} className="mb-1">
                    <div className="flex h-8 items-center gap-1 pr-2">
                      <button
                        type="button"
                        onClick={() =>
                          setCollapsedDevs((prev) => ({ ...prev, [g.name]: !collapsed }))
                        }
                        className="flex min-w-0 flex-1 items-center gap-1.5 px-2.5 py-1.5 text-left text-xs font-medium text-muted-foreground hover:bg-accent/40 hover:text-foreground"
                      >
                        {collapsed ? (
                          <ChevronRight className="size-3 shrink-0" />
                        ) : (
                          <ChevronDown className="size-3 shrink-0" />
                        )}
                        <Cpu className="size-3 shrink-0" />
                        <span className="min-w-0 flex-1 truncate font-mono text-foreground">
                          {g.name}
                        </span>
                        {isRunning && <DeviceLink device={g.name} snapshot={lastSnapshot} fresh={fresh} />}
                        <span className="rounded bg-secondary px-1.5 py-0.5 font-mono text-[10px]">
                          {g.protocol}
                        </span>
                      </button>
                      {onSelectDevice && g.protocol !== "unknown" && (
                        <button
                          type="button"
                          onClick={() => onSelectDevice(g.name)}
                          className="rounded px-1.5 py-0.5 text-[11px] text-muted-foreground hover:bg-accent hover:text-foreground"
                          title={`Open ${g.name}`}
                        >
                          Open
                        </button>
                      )}
                    </div>
                    {!collapsed &&
                      (g.channels.length === 0 ? (
                        <div className="px-7 py-2 text-xs text-muted-foreground">
                          No channels
                        </div>
                      ) : (
                        g.channels.map((ch) => {
                          const key = chPortKey(g.name, ch.name)
                          const isWired = mappedChKeys.has(key)
                          const isArmed =
                            armed?.side === "ch" &&
                            armed.device === g.name &&
                            armed.channel === ch.name
                          const isDropHover =
                            drag?.moved &&
                            drag.hover?.side === "ch" &&
                            drag.hover.device === g.name &&
                            drag.hover.channel === ch.name
                          const wireDir = wireDirByCh.get(key)
                          return (
                            <button
                              type="button"
                              key={key}
                              aria-label={`Wire ${g.name}/${ch.name}`}
                              aria-pressed={isArmed}
                              onClick={(e) => {
                                if (e.detail === 0) choosePort({ side: "ch", device: g.name, channel: ch.name, readOnly: ch.readOnly })
                              }}
                              data-ch-row=""
                              data-ch-device={g.name}
                              data-ch-name={ch.name}
                              data-ch-ro={ch.readOnly ? "true" : "false"}
                              onPointerDown={(e) =>
                                startChDrag(e, g.name, ch.name, ch.readOnly)
                              }
                              onMouseEnter={() => setHoveredChKey(key)}
                              onMouseLeave={() =>
                                setHoveredChKey((cur) => (cur === key ? null : cur))
                              }
                              className={cn(
                                "group flex h-10 w-full cursor-grab text-left focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-ring items-center gap-2 pl-2.5 pr-3 text-xs transition-colors active:cursor-grabbing",
                                isDropHover
                                  ? "bg-highlight/15 ring-1 ring-inset ring-highlight"
                                  : isArmed
                                    ? "bg-accent ring-1 ring-inset ring-ring"
                                    : hoveredChKey === key
                                      ? "bg-accent/60"
                                      : "hover:bg-accent/40",
                              )}
                            >
                              <span
                                data-ch-port={key}
                                className={cn(
                                  "mr-1 size-3.5 shrink-0 rounded-full border-2 transition-transform",
                                  isDropHover || isArmed
                                    ? "scale-125 border-highlight bg-highlight"
                                    : isWired
                                      ? wireDir === "input"
                                        ? "border-trend bg-trend"
                                        : "border-highlight bg-highlight"
                                      : "border-muted-foreground/50 bg-background group-hover:scale-110 group-hover:border-foreground",
                                )}
                              />
                              <span
                                className={cn(
                                  "min-w-0 flex-1 truncate font-mono text-[13px]",
                                  ch.missing
                                    ? "text-warn"
                                    : ch.virtual
                                      ? "text-muted-foreground"
                                      : "text-foreground",
                                )}
                                title={`${g.name}/${ch.name}`}
                              >
                                {ch.name}
                              </span>
                              <span className="max-w-[50%] shrink-0 truncate font-mono text-[11px] text-muted-foreground" title={ch.tag}>
                                {ch.tag}
                              </span>
                            </button>
                          )
                        })
                      ))}
                  </div>
                )
              })
            )}
          </div>
        </section>

        {/* CENTER SVG PATCH CABLES OVERLAY */}
        <svg
          aria-label="IO wiring cables"
          className="pointer-events-none absolute inset-0 z-20 h-full w-full overflow-visible"
        >
          <defs>
            <clipPath id="ia2-patchbay-clip">
              <rect
                x={0}
                y={Math.max(0, stageBox.bodyTop - 2)}
                width={Math.max(0, stageBox.w)}
                height={Math.max(0, stageBox.bodyBottom - stageBox.bodyTop + 4)}
              />
            </clipPath>
          </defs>
          <g clipPath="url(#ia2-patchbay-clip)">
            {mappings.map((m, idx) => {
              const vk = varPortKey(m.application, m.variable)
              const ck = chPortKey(m.device, m.channel)
              const p1 = varPorts[vk]
              const p2 = chPorts[ck]
              if (!p1 || !p2 || (!p1.visible && !p2.visible)) return null

              const d = bezierCable(p1.x + 7, p1.y, p2.x - 7, p2.y)
              const isSelected = selectedIdx === idx
              const isHovered =
                hoveredIdx === idx || hoveredVarKey === vk || hoveredChKey === ck
              const emphasized = isSelected || isHovered
              const dimmed = anyHighlight && !emphasized
              const isInput = m.direction === "input"
              const invalid = problems?.get(idx)?.severity === "error"
              const strokeCls = invalid ? "stroke-destructive" : isInput ? "stroke-trend" : "stroke-highlight"
              const fillCls = invalid ? "fill-destructive" : isInput ? "fill-trend" : "fill-highlight"

              const midX = (p1.x + p2.x) / 2
              const midY = (p1.y + p2.y) / 2
              // Arrowhead near receiving end
              const arrowX = isInput ? p1.x + 15 : p2.x - 15
              const arrowY = isInput ? p1.y : p2.y
              const arrowPts = isInput
                ? `${arrowX - 5},${arrowY} ${arrowX + 3},${arrowY - 4} ${arrowX + 3},${arrowY + 4}`
                : `${arrowX + 5},${arrowY} ${arrowX - 3},${arrowY - 4} ${arrowX - 3},${arrowY + 4}`

              return (
                <g
                  key={`${vk}->${ck}:${idx}`}
                  className={cn(
                    "pointer-events-auto cursor-pointer transition-opacity",
                    dimmed && "opacity-25",
                  )}
                  onMouseEnter={() => setHoveredIdx(idx)}
                  onMouseLeave={() => setHoveredIdx((cur) => (cur === idx ? null : cur))}
                  onClick={(e) => {
                    e.stopPropagation()
                    setArmed(null)
                    setSelectedIdx(isSelected ? null : idx)
                  }}
                >
                  {/* Wide transparent hit strip */}
                  <path d={d} fill="none" stroke="transparent" strokeWidth={14} />
                  {/* Crossing halo */}
                  <path
                    d={d}
                    fill="none"
                    className="stroke-background"
                    strokeWidth={emphasized ? 6 : 4.5}
                  />
                  {/* Main cable */}
                  <path
                    d={d}
                    fill="none"
                    className={strokeCls}
                    strokeWidth={emphasized ? 2.75 : 2}
                    strokeLinecap="round"
                  />
                  {isRunning && fresh && isInput && !invalid && (
                    <InputSignal mapping={m} d={d} snapshot={lastSnapshot} />
                  )}
                  {/* Receiving-end directional chevron */}
                  <polygon points={arrowPts} className={fillCls} />

                  {/* Midpoint badge on hover or selection (direction + quick detach) */}
                  {emphasized && (
                    <g transform={`translate(${midX}, ${midY})`}>
                      <rect
                        x={-26}
                        y={-11}
                        width={52}
                        height={22}
                        rx={11}
                        className={cn(
                          "fill-card",
                          strokeCls,
                        )}
                        strokeWidth={1.25}
                      />
                      <text
                        x={-9}
                        y={4}
                        textAnchor="middle"
                        className={cn("font-mono text-[11px] font-semibold", fillCls)}
                      >
                        {isInput ? "←" : "→"}
                      </text>
                      <g
                        role="button"
                        aria-label={`Disconnect ${m.variable} from ${m.channel}`}
                        onClick={(e) => {
                          e.stopPropagation()
                          removeAt(idx)
                        }}
                      >
                        <circle
                          cx={11}
                          cy={0}
                          r={8}
                          className="fill-transparent hover:fill-destructive/15"
                        />
                        <text
                          x={11}
                          y={4}
                          textAnchor="middle"
                          className="fill-muted-foreground text-[12px] font-medium hover:fill-destructive"
                        >
                          ×
                        </text>
                      </g>
                    </g>
                  )}
                </g>
              )
            })}

            {/* Live rubber-band drag preview */}
            {previewPath && (
              <g pointerEvents="none">
                <path
                  d={previewPath.d}
                  fill="none"
                  className={
                    previewPath.dir === "input" ? "stroke-trend" : "stroke-highlight"
                  }
                  strokeWidth={previewPath.snapped ? 2.75 : 2}
                  strokeDasharray={previewPath.snapped ? undefined : "6 4"}
                  strokeLinecap="round"
                />
                <circle
                  cx={previewPath.tx}
                  cy={previewPath.ty}
                  r={previewPath.snapped ? 7 : 4}
                  className={cn(
                    previewPath.dir === "input"
                      ? "fill-trend/25 stroke-trend"
                      : "fill-highlight/25 stroke-highlight",
                  )}
                  strokeWidth={2}
                />
              </g>
            )}
          </g>
        </svg>
      </div>

      </div>

      {/* SELECTED WIRE INLINE INSPECTOR (appears only when a cable is selected) */}
      {selectedMapping && selectedIdx != null && (
        <div className="flex max-h-[42%] shrink-0 flex-wrap items-center gap-3 overflow-auto border-t border-border bg-card px-4 py-2.5 text-xs md:px-6">
          <div className="flex min-w-0 max-w-full items-center gap-2 font-mono">
            <span className="truncate font-medium text-foreground">
              {selectedMapping.application}.{selectedMapping.variable}
            </span>
            <Button
              type="button"
              size="xs"
              variant="outline"
              onClick={() =>
                onUpdateMapping(selectedIdx, {
                  direction: selectedMapping.direction === "input" ? "output" : "input",
                })
              }
              disabled={directionLocked}
              title={directionLocked ? "Channel direction is fixed" : "Flip direction"}
              className="gap-1 font-mono"
            >
              {directionLocked ? <Lock className="size-3" /> : <ArrowLeftRight className="size-3" />}
              {selectedMapping.direction === "input" ? "← input" : "→ output"}
            </Button>
            <span className="truncate font-medium text-foreground">
              {selectedMapping.device}/{selectedMapping.channel}
            </span>
          </div>

          <div className="h-4 w-px bg-border" />

          <div className="flex flex-wrap items-center gap-2">
            <Input
              aria-label="HMI label"
              value={selectedMapping.description ?? ""}
              onChange={(e) =>
                onUpdateMapping(selectedIdx, {
                  description: e.target.value || undefined,
                })
              }
              placeholder="HMI label"
              className="h-7 w-40 text-xs"
            />
            <Input
              aria-label="Engineering unit"
              value={selectedMapping.unit ?? ""}
              onChange={(e) =>
                onUpdateMapping(selectedIdx, { unit: e.target.value || undefined })
              }
              placeholder="Unit"
              className="h-7 w-20 font-mono text-xs"
            />
            <NumberCell
              aria-label="Minimum"
              value={selectedMapping.min ?? 0}
              onChange={(n) => onUpdateMapping(selectedIdx, { min: n })}
              placeholder="Min"
              className="h-7 w-20 font-mono text-xs"
            />
            <span className="text-muted-foreground">..</span>
            <NumberCell
              aria-label="Maximum"
              value={selectedMapping.max ?? 100}
              onChange={(n) => onUpdateMapping(selectedIdx, { max: n })}
              placeholder="Max"
              className="h-7 w-20 font-mono text-xs"
            />
          </div>

          <div className="ml-auto flex items-center gap-1.5">
            <Button
              type="button"
              size="xs"
              variant="ghost"
              className="text-destructive hover:bg-destructive/10 hover:text-destructive"
              onClick={() => removeAt(selectedIdx)}
            >
              <Trash2 className="size-3.5" />
              Disconnect
            </Button>
            <Button
              type="button"
              size="icon-xs"
              variant="ghost"
              aria-label="Close wire inspector"
              onClick={() => setSelectedIdx(null)}
            >
              <X className="size-3.5" />
            </Button>
          </div>
        </div>
      )}
    </div>
  )
}
