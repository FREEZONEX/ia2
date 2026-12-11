import {
  ArrowLeftRight,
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
import { snapshotVariable } from "@/lib/hmi-binding"
import { cn } from "@/lib/utils"
import type { Device } from "@/types/generated/Device"
import type { Direction } from "@/types/generated/Direction"
import type { Mapping } from "@/types/generated/Mapping"
import type { VarSnapshot } from "@/types/generated/VarSnapshot"
import type { VariableInfo } from "@/types/generated/VariableInfo"

export interface ChannelDescriptor {
  device: string
  name: string
  tag: string
  readOnly: boolean
  virtual?: boolean
  missing?: boolean
}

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

function chPortKey(device: string, channel: string): string {
  return `${device}::${channel}`
}

/** Build normalized channel descriptors for every device in the project, plus
 *  Modbus built-in virtual health channels and any dangling mapping targets. */
function buildDeviceGroups(
  devices: Device[],
  mappings: Mapping[],
): Array<{ name: string; protocol: string; channels: ChannelDescriptor[] }> {
  const groups: Array<{ name: string; protocol: string; channels: ChannelDescriptor[] }> =
    devices.map((dev) => {
    const channels: ChannelDescriptor[] = []
    if (dev.protocol === "modbus") {
      for (const ch of dev.channels) {
        const kindTag =
          ch.kind === "coil"
            ? "COIL"
            : ch.kind === "discrete_input"
              ? "DI"
              : ch.kind === "input_register"
                ? "IR"
                : "HR"
        const ro =
          ch.kind === "discrete_input" ||
          ch.kind === "input_register" ||
          ch.access === "read"
        const typeSuffix =
          ch.kind === "holding_register" || ch.kind === "input_register"
            ? ch.bit != null
              ? ` .${ch.bit}`
              : ` ${ch.data_type ?? "u16"}`
            : ""
        channels.push({
          device: dev.name,
          name: ch.name,
          tag: `${kindTag} ${ch.address}${typeSuffix}${ro ? " · RO" : ""}`,
          readOnly: ro,
        })
      }
      channels.push(
        {
          device: dev.name,
          name: "_healthy",
          tag: "SYS · BOOL · RO",
          readOnly: true,
          virtual: true,
        },
        {
          device: dev.name,
          name: "_poll_age_ms",
          tag: "SYS · DINT · RO",
          readOnly: true,
          virtual: true,
        },
      )
    } else if (dev.protocol === "ethercat") {
      for (const ch of dev.channels) {
        const ro = ch.direction === "tx_pdo"
        channels.push({
          device: dev.name,
          name: ch.name,
          tag: `${ro ? "TxPDO" : "RxPDO"} · ${ch.data_type}`,
          readOnly: ro,
        })
      }
    } else if (dev.protocol === "opcua") {
      for (const ch of dev.channels) {
        const ro = ch.access === "read"
        channels.push({
          device: dev.name,
          name: ch.name,
          tag: `${ch.data_type}${ro ? " · RO" : " · RW"}`,
          readOnly: ro,
        })
      }
    } else if (dev.protocol === "canopen") {
      for (const ch of dev.channels) {
        const ro = ch.access === "read"
        const hex = `0x${ch.index.toString(16).toUpperCase().padStart(4, "0")}`
        const txKind = ch.transport.kind.toUpperCase()
        channels.push({
          device: dev.name,
          name: ch.name,
          tag: `${txKind} ${hex} · ${ch.data_type}${ro ? " · RO" : ""}`,
          readOnly: ro,
        })
      }
    }
    return { name: dev.name, protocol: dev.protocol, channels }
  })

  // Surface any mapped channel that isn't declared yet so existing wires never disappear.
  const byDev = new Map(groups.map((g) => [g.name, g]))
  for (const m of mappings) {
    if (!m.device || !m.channel) continue
    let group = byDev.get(m.device)
    if (!group) {
      group = { name: m.device, protocol: "unknown", channels: [] }
      groups.push(group)
      byDev.set(m.device, group)
    }
    if (!group.channels.some((c) => c.name === m.channel)) {
      group.channels.push({
        device: m.device,
        name: m.channel,
        tag: "unconfigured",
        readOnly: m.direction === "input",
        missing: true,
      })
    }
  }
  return groups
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
  lastSnapshot: VarSnapshot | null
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
  const [varFilter, setVarFilter] = useState<"all" | "mapped" | "unmapped">("all")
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
  const [armed, setArmed] = useState<
    | { side: "var"; application: string; variable: string; varDirection: string }
    | { side: "ch"; device: string; channel: string; readOnly: boolean }
    | null
  >(null)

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
        const existingNames = new Set(declared.map((v) => v.name))
        const extras: VariableInfo[] = mappings
          .filter((m) => m.application === app && m.variable && !existingNames.has(m.variable))
          .map((m) => ({
            name: m.variable,
            type_name: "?",
            direction: m.direction,
          }))
        const all = [...declared, ...extras]
        const filtered = all.filter((v) => {
          const k = varPortKey(app, v.name)
          if (varFilter === "mapped" && !mappedVarKeys.has(k)) return false
          if (varFilter === "unmapped" && mappedVarKeys.has(k)) return false
          if (!q) return true
          return `${app} ${v.name} ${v.type_name}`.toLowerCase().includes(q)
        })
        return { app, total: all.length, vars: filtered }
      })
      .filter((g) => g.total > 0)
  }, [applications, varsByApp, mappings, varQuery, varFilter, mappedVarKeys])

  const deviceGroups = useMemo(() => {
    const q = chQuery.trim().toLowerCase()
    return buildDeviceGroups(devices, mappings).map((g) => ({
      ...g,
      channels: g.channels.filter((ch) =>
        !q ? true : `${g.name} ${ch.name} ${ch.tag}`.toLowerCase().includes(q),
      ),
    }))
  }, [devices, mappings, chQuery])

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
      const direction = inferDirection(varDirection, chReadOnly)
      onAddMapping({ application, variable, direction, device, channel })
      setSelectedIdx(mappings.length)
    },
    [mappings, onAddMapping],
  )

  const dragRef = useRef(drag)
  dragRef.current = drag
  const armedRef = useRef(armed)
  armedRef.current = armed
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

      // Short click without drag -> click-to-wire arming / completing!
      if (!moved) {
        const curArmed = armedRef.current
        if (origin.side === "var") {
          if (curArmed?.side === "ch") {
            commitRef.current(
              origin.application,
              origin.variable,
              origin.varDirection,
              curArmed.device,
              curArmed.channel,
              curArmed.readOnly,
            )
            setArmed(null)
          } else if (
            curArmed?.side === "var" &&
            curArmed.application === origin.application &&
            curArmed.variable === origin.variable
          ) {
            setArmed(null)
          } else {
            setArmed({
              side: "var",
              application: origin.application,
              variable: origin.variable,
              varDirection: origin.varDirection,
            })
          }
        } else {
          if (curArmed?.side === "var") {
            commitRef.current(
              curArmed.application,
              curArmed.variable,
              curArmed.varDirection,
              origin.device,
              origin.channel,
              origin.readOnly,
            )
            setArmed(null)
          } else if (
            curArmed?.side === "ch" &&
            curArmed.device === origin.device &&
            curArmed.channel === origin.channel
          ) {
            setArmed(null)
          } else {
            setArmed({
              side: "ch",
              device: origin.device,
              channel: origin.channel,
              readOnly: origin.readOnly,
            })
          }
        }
      }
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
  const anyHighlight =
    hoveredIdx != null || hoveredVarKey != null || hoveredChKey != null || selectedIdx != null

  return (
    <div className="flex min-h-0 flex-1 flex-col overflow-hidden">
      <div
        ref={stageRef}
        className={cn(
          "ia2-diagram-grid relative flex min-h-0 flex-1 select-none items-stretch justify-between gap-4 overflow-hidden px-4 py-3 md:px-6",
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
          className="z-10 flex w-[36%] min-w-[230px] max-w-[380px] flex-col overflow-hidden rounded-md border border-border bg-card/95 shadow-xs backdrop-blur-xs"
        >
          <div className="flex shrink-0 items-center justify-between gap-2 border-b border-border px-3 py-2">
            <span className="text-xs font-semibold tracking-wide text-foreground">
              Program variables
            </span>
            <div className="inline-flex rounded border border-border bg-secondary/40 p-0.5 text-[11px]">
              {(["all", "mapped", "unmapped"] as const).map((f) => (
                <button
                  key={f}
                  type="button"
                  onClick={() => setVarFilter(f)}
                  className={cn(
                    "rounded px-1.5 py-0.5 capitalize transition-colors",
                    varFilter === f
                      ? "bg-background font-medium text-foreground shadow-xs"
                      : "text-muted-foreground hover:text-foreground",
                  )}
                >
                  {f}
                </button>
              ))}
            </div>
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
            {appGroups.length === 0 ? (
              <div className="px-3 py-6 text-center text-xs text-muted-foreground">
                No variables declared yet.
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
                      className="flex w-full items-center gap-1.5 px-2.5 py-1.5 text-left text-xs font-medium text-muted-foreground hover:bg-accent/40 hover:text-foreground"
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
                        const liveVal = isRunning
                          ? liveVarReading(g.app, v.name, lastSnapshot)
                          : null
                        const wireDir = wireDirByVar.get(key)
                        return (
                          <div
                            key={key}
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
                              "group flex h-9 cursor-grab items-center gap-2 pl-5 pr-2.5 text-xs transition-colors active:cursor-grabbing",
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
                            {liveVal && (
                              <span
                                className={cn(
                                  "shrink-0 rounded bg-secondary px-1.5 py-0.5 font-mono text-[11px] tabular-nums",
                                  liveVal.stale ? "text-warn" : "text-foreground",
                                )}
                              >
                                {liveVal.value}
                              </span>
                            )}
                            <span className="shrink-0 font-mono text-[11px] text-muted-foreground">
                              {v.type_name}
                            </span>
                            <span
                              data-var-port={key}
                              aria-label={`Wire ${g.app}.${v.name}`}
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
                          </div>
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
          className="z-10 flex w-[36%] min-w-[230px] max-w-[380px] flex-col overflow-hidden rounded-md border border-border bg-card/95 shadow-xs backdrop-blur-xs"
        >
          <div className="flex shrink-0 items-center justify-between gap-2 border-b border-border px-3 py-2">
            <span className="text-xs font-semibold tracking-wide text-foreground">
              Device channels
            </span>
            <span className="font-mono text-[11px] text-muted-foreground">
              {devices.length} {devices.length === 1 ? "device" : "devices"}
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
                    <div className="flex items-center gap-1 pr-2">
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
                            <div
                              key={key}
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
                                "group flex h-9 cursor-grab items-center gap-2 pl-2.5 pr-3 text-xs transition-colors active:cursor-grabbing",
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
                                aria-label={`Wire ${g.name}/${ch.name}`}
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
                              <span className="shrink-0 font-mono text-[11px] text-muted-foreground">
                                {ch.tag}
                              </span>
                            </div>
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

              const d = bezierCable(p1.x, p1.y, p2.x, p2.y)
              const isSelected = selectedIdx === idx
              const isHovered =
                hoveredIdx === idx || hoveredVarKey === vk || hoveredChKey === ck
              const emphasized = isSelected || isHovered
              const dimmed = anyHighlight && !emphasized
              const isInput = m.direction === "input"
              const strokeCls = isInput ? "stroke-trend" : "stroke-highlight"
              const fillCls = isInput ? "fill-trend" : "fill-highlight"

              const midX = (p1.x + p2.x) / 2
              const midY = (p1.y + p2.y) / 2
              // Arrowhead near receiving end
              const arrowX = isInput ? p1.x + 12 : p2.x - 12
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
                  {/* Live animated signal flow */}
                  {isRunning && (
                    <path
                      d={d}
                      fill="none"
                      className="stroke-background/70 ia2-flow-dash"
                      strokeWidth={1.5}
                    />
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
                          isInput ? "stroke-trend" : "stroke-highlight",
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

      {/* SELECTED WIRE INLINE INSPECTOR (appears only when a cable is selected) */}
      {selectedMapping && selectedIdx != null && (
        <div className="flex shrink-0 flex-wrap items-center gap-3 border-t border-border bg-card px-4 py-2.5 text-xs md:px-6">
          <div className="flex items-center gap-2 font-mono">
            <span className="font-medium text-foreground">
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
              title="Flip direction"
              className="gap-1 font-mono"
            >
              <ArrowLeftRight className="size-3" />
              {selectedMapping.direction === "input" ? "← input" : "→ output"}
            </Button>
            <span className="font-medium text-foreground">
              {selectedMapping.device}/{selectedMapping.channel}
            </span>
          </div>

          <div className="h-4 w-px bg-border" />

          <div className="flex flex-wrap items-center gap-2">
            <Input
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
              value={selectedMapping.unit ?? ""}
              onChange={(e) =>
                onUpdateMapping(selectedIdx, { unit: e.target.value || undefined })
              }
              placeholder="Unit"
              className="h-7 w-20 font-mono text-xs"
            />
            <NumberCell
              value={selectedMapping.min ?? 0}
              onChange={(n) => onUpdateMapping(selectedIdx, { min: n })}
              placeholder="Min"
              className="h-7 w-20 font-mono text-xs"
            />
            <span className="text-muted-foreground">..</span>
            <NumberCell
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

function liveVarReading(
  application: string,
  variable: string,
  snapshot: VarSnapshot | null,
): { value: string; stale: boolean } | null {
  if (!snapshot || !variable) return null
  const found =
    snapshotVariable(snapshot, `${application}.${variable}`) ??
    snapshotVariable(snapshot, variable)
  if (!found) return null
  return { value: found.value, stale: found.input?.stale === true }
}
