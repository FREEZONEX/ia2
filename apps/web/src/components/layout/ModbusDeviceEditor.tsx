import {
  ChevronDown,
  ChevronLeft,
  ChevronRight,
  Info,
  Plus,
  Settings,
  Trash2,
} from "@/components/ui/icons"
import { Fragment, type RefObject, useEffect, useRef, useState } from "react"

import { Button } from "@/components/ui/button"
import { EnumSelect } from "@/components/ui/enum-select"
import { Field } from "@/components/ui/field"
import { Input } from "@/components/ui/input"
import { NumberCell } from "@/components/ui/number-cell"
import { documentVersion, fetchServerHealth } from "@/lib/api"
import { cn } from "@/lib/utils"
import { useRuntime } from "@/state/runtime"
import { useSnapshotFresh } from "@/state/live-feed"
import type { Device } from "@/types/generated/Device"
import type { ModbusAccess } from "@/types/generated/ModbusAccess"
import type { ModbusChannel } from "@/types/generated/ModbusChannel"
import type { ModbusChannelKind } from "@/types/generated/ModbusChannelKind"
import type { ModbusDataBits } from "@/types/generated/ModbusDataBits"
import type { ModbusDataType } from "@/types/generated/ModbusDataType"
import type { ModbusParity } from "@/types/generated/ModbusParity"
import type { ModbusStopBits } from "@/types/generated/ModbusStopBits"
import type { ModbusTransport } from "@/types/generated/ModbusTransport"
import type { ModbusWordOrder } from "@/types/generated/ModbusWordOrder"

import {
  DeviceSaveBar,
  EmptyBox,
  LinkedToCell,
  SectionHeader,
  useDeviceDraft,
  type DeviceEditorProps,
} from "./deviceEditorShared"
import { createChannelEdits } from "./modbusChannelEdits"
import { modbusProblem, type ChannelField } from "./modbusValidation"
import { ModbusProbe, ModbusTelemetry } from "./ModbusReadout"
import { isRegister, modbusReadOnly, registerWidth } from "./ioWiring"

const PAGE_SIZE = 24

// A full page can put the horizontal scrollbar more than a screen below
// the first channel. Move by whole columns, leaving the name in place.
function ChannelColumns({ viewport }: { viewport: RefObject<HTMLDivElement | null> }) {
  const [left, setLeft] = useState(false)
  const [right, setRight] = useState(false)
  useEffect(() => {
    const box = viewport.current
    if (!box?.firstElementChild) return
    const update = () => {
      setLeft(box.scrollLeft > 1)
      setRight(box.scrollLeft + box.clientWidth < box.scrollWidth - 1)
    }
    const observer = new ResizeObserver(update)
    observer.observe(box)
    observer.observe(box.firstElementChild)
    box.addEventListener("scroll", update)
    update()
    return () => {
      observer.disconnect()
      box.removeEventListener("scroll", update)
    }
  }, [viewport])

  if (!left && !right) return null
  const move = (direction: -1 | 1) => {
    const box = viewport.current
    if (!box) return
    const [name, ...headers] = box.querySelectorAll("thead th")
    if (!name) return
    const pinned = getComputedStyle(name).position === "sticky"
    const { left, right } = box.getBoundingClientRect()
    const start = pinned ? name.getBoundingClientRect().right : left
    if (!pinned) headers.unshift(name)
    const columns = headers.map((th) => th.getBoundingClientRect())
    const next = direction > 0
      ? columns.find((c) => c.right > right + 1)
      : columns.reverse().find((c) => c.left < start - 1)
    const distance = next ? (direction > 0 ? next.left - start : next.right - right) : 0
    // A long link label can be wider than the viewport.
    box.scrollBy(distance * direction > 1 ? distance : direction * (right - start) * 0.8, 0)
  }
  return (
    <div className="flex items-center gap-1">
      <Button type="button" size="icon-sm" variant="outline" disabled={!left} onClick={() => move(-1)}
        aria-label="Scroll channel columns left" title="Scroll channel columns left">
        <ChevronLeft />
      </Button>
      <Button type="button" size="icon-sm" variant="outline" disabled={!right} onClick={() => move(1)}
        aria-label="Scroll channel columns right" title="Scroll channel columns right">
        <ChevronRight />
      </Button>
    </div>
  )
}

export function ModbusDeviceEditor({ device, onSave, link }: DeviceEditorProps) {
  const { isRunning, runningProject, project } = useRuntime()
  const fresh = useSnapshotFresh()
  const localRun = isRunning && !!runningProject && runningProject === project?.name
  const { draft, setDraft, dirty, reload, conflict, save } = useDeviceDraft(device)
  const [edits] = useState(createChannelEdits)
  const [showAdvanced, setShowAdvanced] = useState(false)
  const [expandedRow, setExpandedRow] = useState<number | null>(null)
  const [demoAddr, setDemoAddr] = useState("")
  const [channelQuery, setChannelQuery] = useState("")
  const [pageIndex, setPageIndex] = useState(0)
  const [results, setResults] = useState<{ channels: ModbusChannel[]; indices: number[] }>()
  const channelsRef = useRef<HTMLElement>(null)
  const tableViewport = useRef<HTMLDivElement>(null)

  // Discover the server's built-in demo Modbus TCP slave address once.
  useEffect(() => {
    let cancelled = false
    fetchServerHealth()
      .then((h) => {
        if (!cancelled && h.demo_modbus_addr) setDemoAddr(h.demo_modbus_addr)
      })
      .catch(() => {})
    return () => {
      cancelled = true
    }
  }, [])

  if (draft.protocol !== "modbus") return null

  const update = (patch: Partial<typeof draft>) =>
    setDraft({ ...draft, ...patch } as Device)

  // Keep the current search results together through edits, including Tab and
  // pointer transitions. A reload supplies a new channel array.
  const query = channelQuery.trim().toLowerCase()
  const filtered = results?.channels === draft.channels
    ? results.indices
    : draft.channels.reduce<number[]>((indices, ch, i) => {
        if (!query || `${ch.name} ${ch.kind} ${ch.address} ${ch.data_type}`.toLowerCase().includes(query)) {
          indices.push(i)
        }
        return indices
      }, [])

  const setChannel = (idx: number, patch: Partial<ModbusChannel>) => {
    const next = [...draft.channels]
    next[idx] = edits.change(next[idx], patch)
    if (query) setResults({ channels: next, indices: filtered })
    update({ channels: next })
  }

  const showChannel = (index: number, field: ChannelField = "name") => {
    setChannelQuery("")
    setResults(undefined)
    setPageIndex(Math.floor(index / PAGE_SIZE))
    if (field !== "name" && field !== "offset") setExpandedRow(index)
    requestAnimationFrame(() => {
      const section = channelsRef.current
      const target = `[data-channel-row="${index}"] input[data-channel-field="${field}"]`
      const input = section?.querySelector<HTMLInputElement>(`${target}[aria-invalid="true"]`)
        ?? section?.querySelector<HTMLInputElement>(target)
        ?? section?.querySelector<HTMLInputElement>(`[data-channel-index="${index}"]`)
      input?.focus({ preventScroll: true })
      input?.select()
      input?.scrollIntoView({ block: "nearest", inline: "nearest" })
    })
  }

  const toggleTuning = (index: number) => {
    if (expandedRow === index) {
      setExpandedRow(null)
      return
    }
    setExpandedRow(index)
    requestAnimationFrame(() => {
      channelsRef.current?.querySelector(".ia2-channel-tuning")?.scrollIntoView({ block: "nearest", inline: "nearest" })
    })
  }

  const appendChannels = (added: ModbusChannel[]) => {
    update({ channels: [...draft.channels, ...added] })
    showChannel(draft.channels.length)
  }

  const addChannel = () => {
    const usedNames = new Set(draft.channels.map((c) => c.name))
    let suffix = draft.channels.length
    while (usedNames.has(`ch_${suffix}`)) suffix++
    const prev = draft.channels.at(-1)
    const width = prev ? registerWidth(prev) : 1
    appendChannels([{
      name: `ch_${suffix}`,
      kind: prev?.kind ?? "holding_register",
      address: prev ? prev.address + width : 0,
      data_type: prev?.data_type ?? "u16",
      word_order: prev?.word_order ?? "hi_lo",
      access: "read",
    }])
  }

  const removeChannel = (idx: number) => {
    if (expandedRow === idx) setExpandedRow(null)
    else if (expandedRow != null && expandedRow > idx) setExpandedRow(expandedRow - 1)
    const channels = draft.channels.filter((_, i) => i !== idx)
    if (query) {
      const indices = filtered.filter((i) => i !== idx).map((i) => i > idx ? i - 1 : i)
      setResults({ channels, indices })
    }
    update({ channels })
  }

  const applyDemoPreset = () => {
    const trimmed = demoAddr.trim()
    const sep = trimmed.lastIndexOf(":")
    const rawHost = sep > 0 ? trimmed.slice(0, sep) : trimmed
    const host = rawHost.replace(/^\[(.*)\]$/, "$1") || "127.0.0.1"
    const portNum = sep > 0 ? Number(trimmed.slice(sep + 1)) : 5502
    const port = Number.isInteger(portNum) && portNum >= 1 && portNum <= 65535 ? portNum : 5502
    update({
      transport: { kind: "tcp", host, port },
      slave_id: 1,
      poll_interval_ms: 50,
    })
  }

  const lastPage = Math.max(0, Math.ceil(filtered.length / PAGE_SIZE) - 1)
  const page = Math.min(lastPage, pageIndex)
  const start = page * PAGE_SIZE
  // Bound the number of simultaneously mounted Radix selects on dense maps.
  const visibleChannels = filtered.slice(start, start + PAGE_SIZE)
  const declared = new Map(draft.channels.map((ch) => [ch.name, ch]))
  const brokenBinding = link.iomap.mappings.find((m) => {
    if (m.device !== device.name || m.channel === "_healthy" || m.channel === "_poll_age_ms") return false
    const ch = declared.get(m.channel)
    return !ch || (m.direction === "output" && modbusReadOnly(ch))
  })
  const validation = modbusProblem(draft)
  const saveChanges = async () => {
    if (brokenBinding) {
      const { application, variable, channel } = brokenBinding
      if (!window.confirm(`This change will leave ${application}.${variable} without a usable link to ${channel}. Save anyway?`)) return
    }
    await save(onSave)
    edits.saved(draft.channels)
    // A newer keystroke while saving owns its own set of matches.
    setResults((current) => current?.channels === draft.channels ? undefined : current)
  }
  const minPoll = draft.transport.kind === "rtu" ? 10 : 5
  const modiconSuspect = draft.channels.some(
    (c) => c.address >= 30001 && c.address <= 49999,
  )

  return (
    <>
      <DeviceSaveBar
        name={device.name}
        protocol="Modbus"
        dirty={dirty}
        onSave={saveChanges}
        reload={reload}
        conflict={conflict}
        validation={validation?.message}
        validationActions={validation?.channels?.map((index) => (
          <Button key={index} size="xs" variant="outline" aria-label={`Show channel ${index + 1}`}
            onClick={() => showChannel(index, validation.field)}>
            Channel {index + 1}
          </Button>
        ))}
      />

      <div className="min-h-0 flex-1 space-y-6 overflow-auto p-4">
        {localRun && <ModbusTelemetry name={device.name} />}
        <section>
          <ModbusProbe
            key={documentVersion(draft)}
            device={draft}
            dirty={dirty}
            serialBusy={isRunning && draft.transport.kind === "rtu"}
            onAdd={appendChannels}
            preset={demoAddr && (
              <Button size="sm" variant="ghost" onClick={applyDemoPreset}>
                Use demo slave ({demoAddr})
              </Button>
            )}
          />
          <ModbusTransportEditor
            key={documentVersion(device)}
            transport={draft.transport}
            onTransport={(t) => update({ transport: t })}
          />
          <div className="mt-3 ia2-field-grid">
            <Field label={draft.transport.kind === "rtu" ? "Slave ID (1–247)" : "Unit ID (0–247, 255)"}
              hint={draft.transport.kind === "tcp" ? "Use 0 or 255 only for direct TCP." : undefined}>
              <NumberCell strict
                min={draft.transport.kind === "rtu" ? 1 : 0}
                max={draft.transport.kind === "rtu" ? 247 : 255}
                value={draft.slave_id}
                onChange={(n) => update({ slave_id: n })}
              />
            </Field>
            <Field label="Poll interval (ms)">
              <NumberCell strict
                min={1}
                value={draft.poll_interval_ms}
                onChange={(n) => update({ poll_interval_ms: n })}
              />
            </Field>
            <Field label="Request timeout (ms)">
              <NumberCell strict
                min={1}
                value={draft.timeout_ms ?? 1000}
                onChange={(n) => update({ timeout_ms: n })}
              />
            </Field>
          </div>

          {draft.poll_interval_ms < minPoll && (
            <div className="mt-2 text-xs text-warn">The adapter applies a minimum poll interval of {minPoll} ms.</div>
          )}
          {/* Collapsible closed-loop tuning & bus resilience knobs */}
          <div className="mt-3">
            <button
              type="button"
              onClick={() => setShowAdvanced((v) => !v)}
              className="inline-flex items-center gap-1.5 text-xs font-medium text-muted-foreground hover:text-foreground"
            >
              {showAdvanced ? (
                <ChevronDown className="size-3.5" />
              ) : (
                <ChevronRight className="size-3.5" />
              )}
              Closed-loop timing &amp; resilience
            </button>
            {showAdvanced && (
              <div className="mt-3 rounded-md border border-border bg-secondary/30 p-3">
                <div className="ia2-field-grid">
                  <Field
                    label="Reconnect backoff (ms)"
                    title="Initial retry delay after link loss (limited to 10–10000 ms, doubles after each failure)"
                  >
                    <NumberCell strict
                      min={0}
                      value={draft.reconnect_backoff_ms ?? 1000}
                      onChange={(n) => update({ reconnect_backoff_ms: n })}
                    />
                  </Field>
                  <Field
                    label="Inter-frame delay (ms)"
                    title="Minimum time between requests. Zero uses automatic RTU timing or no extra delay on TCP."
                  >
                    <NumberCell strict
                      min={0}
                      value={draft.inter_frame_delay_ms ?? 0}
                      onChange={(n) =>
                        update({ inter_frame_delay_ms: n === 0 ? undefined : n })
                      }
                    />
                  </Field>
                  <Field
                    label="Max span gap (offsets)"
                    title="Gap bridged into one bulk read (0 = never bridge gaps)"
                  >
                    <NumberCell strict
                      min={0}
                      max={65535}
                      value={draft.max_span_gap ?? 8}
                      onChange={(n) => update({ max_span_gap: n })}
                    />
                  </Field>
                  <Field
                    label="Unhealthy after failures"
                    title="Consecutive failed polls before marking the device unhealthy. Disconnects and write errors are immediate."
                  >
                    <NumberCell strict
                      min={1}
                      value={draft.unhealthy_after_failures ?? 3}
                      onChange={(n) => update({ unhealthy_after_failures: n })}
                    />
                  </Field>
                  <Field
                    label="Output refresh (ms)"
                    title="Re-send unchanged outputs on the next scan after this interval (0 = off)"
                  >
                    <NumberCell strict
                      min={0}
                      value={draft.output_refresh_ms ?? 0}
                      onChange={(n) =>
                        update({ output_refresh_ms: n === 0 ? undefined : n })
                      }
                    />
                  </Field>
                </div>
              </div>
            )}
          </div>
        </section>

        <section ref={channelsRef} className="ia2-modbus-channels">
          <SectionHeader
            title={`Channels · ${draft.channels.length}`}
            action={
              <div className="flex flex-wrap items-center gap-2">
                <Input type="search" aria-label="Filter channels" placeholder="Name, address or type"
                  className="h-8 w-48 text-xs" value={channelQuery} onChange={(e) => {
                    setChannelQuery(e.target.value)
                    setResults(undefined)
                    setPageIndex(0)
                  }} />
                {lastPage > 0 && (
                  <div className="flex items-center gap-1 font-mono text-xs">
                    <Button variant="ghost" size="xs" disabled={page === 0} onClick={() => setPageIndex(page - 1)}>
                      Previous
                    </Button>
                    {start + 1}–{start + visibleChannels.length} / {filtered.length}
                    <Button variant="ghost" size="xs" disabled={page === lastPage} onClick={() => setPageIndex(page + 1)}>
                      Next
                    </Button>
                  </div>
                )}
                {visibleChannels.length > 0 && <ChannelColumns viewport={tableViewport} />}
                <Button size="sm" variant="outline" onClick={addChannel}>
                  <Plus className="size-3.5" /> Add channel
                </Button>
              </div>
            }
          />
          {dirty && <p className="mb-2 text-xs text-muted-foreground">Save the device before editing variable links.</p>}
          {brokenBinding && (
            <p role="alert" className="mb-2 text-xs text-warn">
              Check IO Mapping · {brokenBinding.application}.{brokenBinding.variable} uses {brokenBinding.channel},
              which is {declared.has(brokenBinding.channel) ? "read-only" : "missing"}.
            </p>
          )}
          {modiconSuspect && (
            <div className="mb-3 flex items-start gap-2 rounded-md border border-warn/40 bg-warn/10 px-3 py-2 text-xs text-warn">
              <Info className="mt-0.5 size-3.5 shrink-0" />
              <span>
                Addresses in IA2 are <strong>0-based protocol offsets</strong> (e.g. Modicon{" "}
                <span className="font-mono">40001</span> = Holding Register address{" "}
                <span className="font-mono">0</span>). Verify any address in the 30001–49999 range.
              </span>
            </div>
          )}
          {draft.channels.length === 0 ? (
            <EmptyBox>
              No channels. Click <span className="font-mono">+ Add channel</span>{" "}
              to define one. Virtual read-only channels{" "}
              <span className="font-mono">_healthy</span> and{" "}
              <span className="font-mono">_poll_age_ms</span> are also available in IO Mapping.
            </EmptyBox>
          ) : visibleChannels.length === 0 ? (
            <EmptyBox>No matching channels.</EmptyBox>
          ) : (
            <div
              ref={tableViewport}
              className="ia2-channel-scroll min-w-0 overflow-x-auto"
              onFocus={(event) => {
                // Browsers can leave a tab stop partially clipped at the edge.
                if (event.currentTarget.contains(event.target) && event.target.matches(":focus-visible")) {
                  event.target.scrollIntoView({ block: "nearest", inline: "nearest" })
                }
              }}
            >
              <table className="ia2-table w-full min-w-[860px]">
                <thead className="text-xs text-muted-foreground">
                  <tr className="border-b border-border">
                    <th className="px-2 py-1.5 text-left">Name</th>
                    <th className="px-2 py-1.5 text-left">Kind</th>
                    <th
                      className="px-2 py-1.5 text-left"
                      title="0-based protocol address (Modicon 40001 -> address 0)"
                    >
                      Address
                    </th>
                    <th
                      className="px-2 py-1.5 text-left"
                      title="Register interpretation. 32-bit types (u32/i32/f32) span TWO consecutive registers."
                    >
                      Type
                    </th>
                    <th
                      className="px-2 py-1.5 text-left"
                      title="Word/byte order for 32-bit types: ABCD (hi-lo), CDAB (lo-hi), BADC, DCBA."
                    >
                      Words
                    </th>
                    <th className="px-2 py-1.5 text-left">Access</th>
                    <th className="px-2 py-1.5 text-left">Closed-loop</th>
                    <th className="px-2 py-1.5 text-left">{localRun ? "PLC variable · value" : "Linked to"}</th>
                    <th className="px-2 py-1.5"></th>
                  </tr>
                </thead>
                <tbody>
                  {visibleChannels.map((i) => {
                    const ch = draft.channels[i]
                    const isReg = isRegister(ch.kind)
                    const is32 = registerWidth(ch) === 2
                    const isReadOnlyKind =
                      ch.kind === "discrete_input" || ch.kind === "input_register"
                    const badges: string[] = []
                    if (ch.scale) badges.push("Scaled")
                    if (ch.bit != null) badges.push(`.${ch.bit}`)
                    if (ch.deadband != null && ch.deadband > 0) badges.push(`±${ch.deadband}`)
                    if (ch.failsafe && ch.failsafe.mode !== "zero") {
                      badges.push(
                        ch.failsafe.mode === "hold"
                          ? "Hold"
                          : `Safe=${ch.failsafe.value}`,
                      )
                    }
                    const expanded = expandedRow === i
                    const problem = validation?.channels?.includes(i) ? validation.field : undefined
                    return (
                      <Fragment key={i}>
                        <tr data-channel-row={i} className="border-b border-border align-top last:border-0">
                          <td className="px-2 py-1.5">
                            <Input
                              aria-label={`Channel name ${i + 1}`}
                              data-channel-index={i}
                              data-channel-field="name"
                              aria-invalid={problem === "name" || undefined}
                              value={ch.name}
                              title={ch.name}
                              onChange={(e) => setChannel(i, { name: e.target.value })}
                              className="h-8 w-40 font-mono text-[13px]"
                            />
                          </td>
                          <td className="px-2 py-1.5">
                            <EnumSelect<ModbusChannelKind>
                              aria-label={`Area for ${ch.name}`}
                              value={ch.kind}
                              onValueChange={(v) => setChannel(i, { kind: v })}
                              options={[
                                { value: "coil", label: "Coil" },
                                { value: "discrete_input", label: "Discrete Input" },
                                { value: "holding_register", label: "Holding Register" },
                                { value: "input_register", label: "Input Register" },
                              ]}
                              className="h-8 w-36 px-2 text-xs"
                            />
                          </td>
                          <td className="px-2 py-1.5">
                            <Input
                              type="number"
                              data-channel-field="offset"
                              aria-invalid={problem === "offset" || !Number.isInteger(ch.address) ||
                                ch.address < 0 || ch.address + registerWidth(ch) > 65536 || undefined}
                              min={0}
                              max={is32 ? 65534 : 65535}
                              aria-label={`Offset for ${ch.name}`}
                              value={Number.isFinite(ch.address) ? ch.address : ""}
                              onChange={(e) => setChannel(i, { address: e.currentTarget.valueAsNumber })}
                              className="h-8 w-[84px] px-2 font-mono text-[13px]"
                            />
                          </td>
                          <td className="px-2 py-1.5">
                            {isReg ? <EnumSelect<ModbusDataType>
                              aria-label={`Type for ${ch.name}`}
                              value={ch.data_type ?? "u16"}
                              onValueChange={(v) => setChannel(i, { data_type: v })}
                              options={[
                                { value: "u16", label: "u16" },
                                { value: "i16", label: "i16" },
                                { value: "u32", label: "u32 (2reg)" },
                                { value: "i32", label: "i32 (2reg)" },
                                { value: "f32", label: "f32 (2reg)" },
                              ]}
                              className="h-8 w-28 px-2 text-xs"
                            /> : <span className="inline-block px-2 py-2 font-mono text-xs">BOOL</span>}
                          </td>
                          <td className="px-2 py-1.5">
                            {is32 ? <EnumSelect<ModbusWordOrder>
                              aria-label={`Word order for ${ch.name}`}
                              value={ch.word_order ?? "hi_lo"}
                              onValueChange={(v) => setChannel(i, { word_order: v })}
                              options={[
                                { value: "hi_lo", label: "ABCD (hi-lo)" },
                                { value: "lo_hi", label: "CDAB (lo-hi)" },
                                { value: "byte_swap_hi_lo", label: "BADC" },
                                { value: "byte_swap_lo_hi", label: "DCBA" },
                              ]}
                              className="h-8 w-32 px-2 text-xs"
                            /> : <span className="inline-block px-2 py-2 text-xs text-muted-foreground">—</span>}
                          </td>
                          <td className="px-2 py-1.5">
                            <EnumSelect<ModbusAccess>
                              aria-label={`Access for ${ch.name}`}
                              value={isReadOnlyKind ? "read" : ch.access ?? "write"}
                              onValueChange={(v) => setChannel(i, { access: v })}
                              disabled={isReadOnlyKind}
                              options={[
                                { value: "write", label: "write" },
                                { value: "read", label: "read-only" },
                              ]}
                              className="h-8 w-24 px-2 text-xs"
                            />
                          </td>
                          <td className="px-2 py-1.5">
                            <button
                              type="button"
                              onClick={() => toggleTuning(i)}
                              className={cn(
                                "inline-flex h-8 items-center gap-1 whitespace-nowrap rounded border px-2 font-mono text-xs transition-colors",
                                badges.length > 0 || expanded
                                  ? "border-foreground/30 bg-accent text-foreground"
                                  : "border-border text-muted-foreground hover:bg-accent/50 hover:text-foreground",
                              )}
                              aria-label={`Tune ${ch.name}`}
                              aria-expanded={expanded}
                              title="Configure linear scaling, register bit, deadband, and failsafe policy"
                            >
                              <Settings className="size-3 shrink-0" />
                              {badges.length > 0 ? badges.join(" · ") : "Tune"}
                            </button>
                          </td>
                          <td className="px-2 py-1.5">
                            <LinkedToCell key={ch.name} channelName={ch.name} link={link}
                              readOnly={modbusReadOnly(ch)} unsaved={dirty} fresh={localRun ? fresh : undefined} />
                          </td>
                          <td className="px-2 py-1.5 text-right">
                            <button
                              type="button"
                              onClick={() => removeChannel(i)}
                              className="inline-flex size-7 shrink-0 items-center justify-center rounded text-muted-foreground hover:bg-accent/40 hover:text-destructive"
                              aria-label={`Remove ${ch.name}`}
                              title="Remove"
                            >
                              <Trash2 className="size-3.5" />
                            </button>
                          </td>
                        </tr>
                        {expanded && (
                          <tr data-channel-row={i} className="border-b border-border bg-secondary/25">
                            <td colSpan={9} className="px-4 py-3">
                              <ChannelTuningRow
                                channel={ch}
                                isReg={isReg}
                                is16BitReg={isReg && !is32}
                                isWritable={!modbusReadOnly(ch)}
                                onChange={(patch) => setChannel(i, patch)}
                              />
                            </td>
                          </tr>
                        )}
                      </Fragment>
                    )
                  })}
                </tbody>
              </table>
            </div>
          )}
        </section>
      </div>
    </>
  )
}

function ChannelTuningRow({
  channel,
  isReg,
  is16BitReg,
  isWritable,
  onChange,
}: {
  channel: ModbusChannel
  isReg: boolean
  is16BitReg: boolean
  isWritable: boolean
  onChange: (patch: Partial<ModbusChannel>) => void
}) {
  const fsMode = channel.failsafe?.mode ?? "zero"

  return (
    <div className="ia2-channel-tuning space-y-3 text-xs">
      <div className="flex flex-wrap items-start gap-x-6 gap-y-3">
        {isReg && (
          <div className="space-y-1.5">
            <label className="flex items-center gap-2 font-medium text-foreground">
              <input
                type="checkbox"
                checked={!!channel.scale}
                disabled={!channel.scale && channel.bit != null}
                onChange={(e) =>
                  onChange({
                    scale: e.target.checked
                      ? { raw_min: 0, raw_max: 10000, eng_min: 0, eng_max: 100, clamp: true }
                      : undefined,
                  })
                }
              />
              Linear engineering scaling (raw ↔ eng)
            </label>
            {channel.scale && (
              <div className="flex flex-wrap items-center gap-2">
                <span className="text-muted-foreground">raw</span>
                <NumberCell strict
                  data-channel-field="raw" aria-label="Raw minimum" step="any"
                  value={channel.scale.raw_min}
                  onChange={(n) => onChange({ scale: { ...channel.scale!, raw_min: n } })}
                  className="h-7 w-24 font-mono text-xs"
                />
                <span>..</span>
                <NumberCell strict
                  data-channel-field="raw" aria-label="Raw maximum" step="any"
                  value={channel.scale.raw_max}
                  onChange={(n) => onChange({ scale: { ...channel.scale!, raw_max: n } })}
                  className="h-7 w-24 font-mono text-xs"
                />
                <span className="text-muted-foreground">→ eng</span>
                <NumberCell strict
                  data-channel-field="engineering" aria-label="Engineering minimum" step="any"
                  value={channel.scale.eng_min}
                  onChange={(n) => onChange({ scale: { ...channel.scale!, eng_min: n } })}
                  className="h-7 w-20 font-mono text-xs"
                />
                <span>..</span>
                <NumberCell strict
                  data-channel-field="engineering" aria-label="Engineering maximum" step="any"
                  value={channel.scale.eng_max}
                  onChange={(n) => onChange({ scale: { ...channel.scale!, eng_max: n } })}
                  className="h-7 w-20 font-mono text-xs"
                />
                <label className="flex items-center gap-1 text-muted-foreground">
                  <input
                    type="checkbox"
                    checked={channel.scale.clamp}
                    onChange={(e) =>
                      onChange({ scale: { ...channel.scale!, clamp: e.target.checked } })
                    }
                  />
                  clamp
                </label>
              </div>
            )}
          </div>
        )}

        {is16BitReg && (
          <div className="space-y-1">
            <label className="flex items-center gap-1.5 text-muted-foreground">
              <input
                type="checkbox"
                checked={channel.bit != null}
                disabled={channel.bit == null && !!channel.scale}
                onChange={(e) => onChange({ bit: e.target.checked ? 0 : undefined })}
              />
              Packed register bit (0–15)
            </label>
            {channel.bit != null && (
              <NumberCell strict
                min={0}
                max={15}
                data-channel-field="bit" aria-label="Packed register bit"
                value={channel.bit}
                onChange={(n) => onChange({ bit: n })}
                className="h-7 w-20 font-mono text-xs"
              />
            )}
          </div>
        )}

        {isWritable && isReg && channel.bit == null && (
          <div className="space-y-1">
            <span className="block text-muted-foreground">Write deadband</span>
            <NumberCell strict
              min={0}
              data-channel-field="deadband" aria-label="Write deadband" step="any"
              value={channel.deadband ?? 0}
              onChange={(n) => onChange({ deadband: n === 0 ? undefined : n })}
              className="h-7 w-24 font-mono text-xs"
            />
          </div>
        )}

        {isWritable && (
          <div className="space-y-1">
            <span className="block text-muted-foreground">Stop / Trip failsafe</span>
            <div className="flex items-center gap-2">
              <EnumSelect<"zero" | "value" | "hold">
                aria-label="Stop / Trip failsafe"
                value={fsMode}
                onValueChange={(mode) => {
                  if (mode === fsMode) return
                  if (mode === "value") onChange({ failsafe: { mode, value: 0 } })
                  else onChange({ failsafe: mode === "hold" ? { mode } : undefined })
                }}
                options={[
                  { value: "zero", label: "Zero (default)" },
                  { value: "value", label: "Custom safe value" },
                  { value: "hold", label: "Hold last output" },
                ]}
                className="h-7 w-40 text-xs"
              />
              {channel.failsafe?.mode === "value" && (
                <NumberCell strict
                  data-channel-field="failsafe" aria-label="Custom safe value" step="any"
                  value={channel.failsafe.value}
                  onChange={(value) => onChange({ failsafe: { mode: "value", value } })}
                  className="h-7 w-24 font-mono text-xs"
                />
              )}
            </div>
          </div>
        )}
      </div>
    </div>
  )
}

// ============================================================
//  Modbus transport editor (TCP vs RTU picker)
// ============================================================

function ModbusTransportEditor({
  transport,
  onTransport,
}: {
  transport: ModbusTransport
  onTransport: (t: ModbusTransport) => void
}) {
  const [tcpDraft, setTcpDraft] = useState(() =>
    transport.kind === "tcp"
      ? { host: transport.host, port: transport.port }
      : { host: "127.0.0.1", port: 5502 },
  )
  const [rtuDraft, setRtuDraft] = useState(() =>
    transport.kind === "rtu"
      ? {
          serial_device: transport.serial_device,
          baud_rate: transport.baud_rate,
          data_bits: transport.data_bits,
          stop_bits: transport.stop_bits,
          parity: transport.parity,
          rs485: transport.rs485,
        }
      : {
          serial_device: "",
          baud_rate: 9600,
          data_bits: "eight" as ModbusDataBits,
          stop_bits: "one" as ModbusStopBits,
          parity: "none" as ModbusParity,
          rs485: null,
        },
  )

  useEffect(() => {
    if (transport.kind === "tcp") {
      setTcpDraft({ host: transport.host, port: transport.port })
    } else {
      setRtuDraft({
        serial_device: transport.serial_device,
        baud_rate: transport.baud_rate,
        data_bits: transport.data_bits,
        stop_bits: transport.stop_bits,
        parity: transport.parity,
        rs485: transport.rs485,
      })
    }
  }, [transport])

  return (
    <>
      <div className="mb-3 flex items-center gap-2">
        <span className="text-xs text-muted-foreground">Transport</span>
        <div className="inline-flex overflow-hidden rounded-md border border-border text-xs">
          <button
            type="button"
            aria-pressed={transport.kind === "tcp"}
            onClick={() => onTransport({ kind: "tcp", ...tcpDraft })}
            className={
              "px-3 py-1 transition-colors " +
              (transport.kind === "tcp"
                ? "bg-accent text-foreground"
                : "text-muted-foreground hover:bg-accent/40")
            }
          >
            TCP
          </button>
          <button
            type="button"
            aria-pressed={transport.kind === "rtu"}
            onClick={() => onTransport({ kind: "rtu", ...rtuDraft })}
            className={
              "border-l border-border px-3 py-1 transition-colors " +
              (transport.kind === "rtu"
                ? "bg-accent text-foreground"
                : "text-muted-foreground hover:bg-accent/40")
            }
          >
            RTU (serial)
          </button>
        </div>
      </div>

      {transport.kind === "tcp" ? (
        <div className="ia2-field-grid">
          <Field label="Host (IP or hostname)">
            <Input
              value={transport.host}
              onChange={(e) =>
                onTransport({
                  kind: "tcp",
                  host: e.target.value,
                  port: transport.port,
                })
              }
            />
          </Field>
          <Field label="Port">
            <NumberCell strict
              min={1}
              max={65535}
              value={transport.port}
              onChange={(n) =>
                onTransport({ kind: "tcp", host: transport.host, port: n })
              }
            />
          </Field>
        </div>
      ) : (
        <div className="ia2-field-grid">
          <Field label="Serial device">
            <Input
              value={transport.serial_device}
              placeholder={defaultSerialPath()}
              onChange={(e) =>
                onTransport({ ...transport, serial_device: e.target.value })
              }
            />
          </Field>
          <Field label="Baud rate">
            <EnumSelect
              value={String(transport.baud_rate)}
              onValueChange={(v) =>
                onTransport({ ...transport, baud_rate: Number(v) })
              }
              options={[...new Set([...BAUD_RATES, transport.baud_rate])].map((b) => ({
                value: String(b),
                label: String(b),
              }))}
              className="h-9 w-full"
            />
          </Field>
          <Field label="Parity">
            <EnumSelect<ModbusParity>
              value={transport.parity}
              onValueChange={(v) => onTransport({ ...transport, parity: v })}
              options={[
                { value: "none", label: "None" },
                { value: "even", label: "Even" },
                { value: "odd", label: "Odd" },
              ]}
              className="h-9 w-full"
            />
          </Field>
          <Field label="Data bits">
            <EnumSelect<ModbusDataBits>
              value={transport.data_bits}
              onValueChange={(v) => onTransport({ ...transport, data_bits: v })}
              options={[
                { value: "five", label: "5" },
                { value: "six", label: "6" },
                { value: "seven", label: "7" },
                { value: "eight", label: "8 (standard)" },
              ]}
              className="h-9 w-full"
            />
          </Field>
          <Field label="Stop bits">
            <EnumSelect<ModbusStopBits>
              value={transport.stop_bits}
              onValueChange={(v) => onTransport({ ...transport, stop_bits: v })}
              options={[
                { value: "one", label: "1" },
                { value: "two", label: "2" },
              ]}
              className="h-9 w-full"
            />
          </Field>
          <Field label="RS485 direction (Linux)">
            <EnumSelect<"on" | "off">
              value={transport.rs485 ? "on" : "off"}
              onValueChange={(v) =>
                onTransport({
                  ...transport,
                  rs485:
                    v === "on"
                      ? (transport.rs485 ?? {
                          rts_on_send: true,
                          rx_during_tx: false,
                          delay_rts_before_send_ms: 0,
                          delay_rts_after_send_ms: 0,
                        })
                      : null,
                })
              }
              options={[
                { value: "off", label: "Off (auto-direction)" },
                { value: "on", label: "On (RTS-gated adapter)" },
              ]}
              className="h-9 w-full"
            />
          </Field>
          {transport.rs485 && (
            <>
              <Field label="RTS on send">
                <EnumSelect<"high" | "low">
                  value={transport.rs485.rts_on_send ? "high" : "low"}
                  onValueChange={(v) =>
                    onTransport({
                      ...transport,
                      rs485: { ...transport.rs485!, rts_on_send: v === "high" },
                    })
                  }
                  options={[
                    { value: "high", label: "High while TX" },
                    { value: "low", label: "Low while TX" },
                  ]}
                  className="h-9 w-full"
                />
              </Field>
              <Field label="RX during TX">
                <EnumSelect<"on" | "off">
                  value={transport.rs485.rx_during_tx ? "on" : "off"}
                  onValueChange={(v) =>
                    onTransport({
                      ...transport,
                      rs485: {
                        ...transport.rs485!,
                        rx_during_tx: v === "on",
                      },
                    })
                  }
                  options={[
                    { value: "off", label: "Off" },
                    { value: "on", label: "On (no local echo)" },
                  ]}
                  className="h-9 w-full"
                />
              </Field>
              <Field label="RTS delay before (ms)">
                <NumberCell strict
                  min={0}
                  value={transport.rs485.delay_rts_before_send_ms}
                  onChange={(n) =>
                    onTransport({
                      ...transport,
                      rs485: {
                        ...transport.rs485!,
                        delay_rts_before_send_ms: n,
                      },
                    })
                  }
                />
              </Field>
              <Field label="RTS delay after (ms)">
                <NumberCell strict
                  min={0}
                  value={transport.rs485.delay_rts_after_send_ms}
                  onChange={(n) =>
                    onTransport({
                      ...transport,
                      rs485: {
                        ...transport.rs485!,
                        delay_rts_after_send_ms: n,
                      },
                    })
                  }
                />
              </Field>
            </>
          )}
          <div className="col-span-2 mt-1 flex items-start gap-2 text-xs text-muted-foreground">
            <Info className="mt-0.5 size-3 shrink-0" />
            <span>
              RTU waits at least 3.5 character times between frames (1.75 ms above 19,200 baud). Device path: macOS{" "}
              <span className="font-mono">/dev/cu.usbserial-*</span>, Linux{" "}
              <span className="font-mono">/dev/ttyUSB0</span>, Windows{" "}
              <span className="font-mono">COM3</span>. Turn{" "}
              <span className="font-mono">RS485 direction</span> on (Linux only)
              if requests time out with correct baud/parity/wiring — RTS-gated
              USB-485 adapters never drive the bus in plain serial mode.
            </span>
          </div>
        </div>
      )}
    </>
  )
}

const BAUD_RATES = [1200, 2400, 4800, 9600, 19200, 38400, 57600, 115200] as const

function defaultSerialPath(): string {
  const plat =
    typeof navigator !== "undefined" ? navigator.platform.toLowerCase() : ""
  if (plat.includes("mac")) return "/dev/cu.usbserial-1410"
  if (plat.includes("win")) return "COM3"
  return "/dev/ttyUSB0"
}
