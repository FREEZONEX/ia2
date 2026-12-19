import { deviceProblem, formatPollGap } from "@/lib/device-health"
import { useCallback, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from "react"

import { Button } from "@/components/ui/button"
import { EnumSelect } from "@/components/ui/enum-select"
import { Activity, AlertCircle, CheckCircle2, Plus, X } from "@/components/ui/icons"
import { Input } from "@/components/ui/input"
import { DocumentConflictError, probeModbusDevice } from "@/lib/api"
import { cn } from "@/lib/utils"
import { useLastSnapshot, useSnapshotFresh } from "@/state/live-feed"
import type { Device } from "@/types/generated/Device"
import type { ModbusChannel } from "@/types/generated/ModbusChannel"
import type { ModbusChannelKind } from "@/types/generated/ModbusChannelKind"
import type { ModbusProbeApiResponse } from "@/types/generated/ModbusProbeApiResponse"
import type { ModbusProbeApiDecodings } from "@/types/generated/ModbusProbeApiDecodings"
import { SectionHeader } from "./deviceEditorShared"
import { modbusArea, registerWidth } from "./ioWiring"

type ModbusDevice = Extract<Device, { protocol: "modbus" }>

export function ModbusTelemetry({ name }: { name: string }) {
  // Health and PLC values now come from the same scan. No second status timer.
  const frame = useLastSnapshot()
  const fresh = useSnapshotFresh()
  const device = frame?.device_health?.find((d) => d.name === name)
  if (!frame || !fresh || !device) {
    return <div className="text-xs text-warn" role="status">
      {!frame ? "Waiting for the first scan" : !fresh ? "Snapshot stale · Modbus diagnostics unavailable" : "Device not reported by the running program"}
    </div>
  }
  const diag = device.modbus
  const rejected = diag?.unconfirmed_outputs ?? 0
  const problem = deviceProblem(device)
  const healthy = !problem
  const errors = diag && Number(diag.transport_errors) + Number(diag.protocol_errors)
  const hasPoll = diag && Number(diag.poll_count) > 0
  return (
    <div className="flex flex-wrap items-center gap-x-5 gap-y-2 rounded border border-border bg-card px-3 py-2 text-xs tabular-nums">
      <strong role="status" className={cn("inline-flex items-center gap-1.5", healthy ? "text-highlight" : "text-destructive")}>
        <Activity className="size-4" />
        {problem ?? "Link healthy"}
      </strong>
      {diag && <>
        <Metric label="Last good poll" value={hasPoll ? `${Number(diag.last_good_age_ms)} ms ago` : "—"} />
        <Metric label="Longest poll gap" value={formatPollGap(diag.max_poll_gap_ms)} />
        <Metric label="Poll RTT avg / max" value={hasPoll ? `${diag.avg_rtt_ms.toFixed(2)} / ${diag.max_rtt_ms.toFixed(2)} ms` : "—"} />
        <Metric label="Polls" value={Number(diag.poll_count).toLocaleString()} />
        {hasPoll && <Metric label="Spans" value={diag.span_count} />}
        <Metric label="Write acks" value={Number(diag.write_count).toLocaleString()} />
        {Number(diag.coalesced_writes) > 0 && <Metric label="Coalesced" value={Number(diag.coalesced_writes).toLocaleString()} />}
        {Number(diag.poll_overruns) > 0 && <span className="text-warn">{Number(diag.poll_overruns)} poll overruns</span>}
        {!!errors && <span className="text-warn">
          Errors · {Number(diag.transport_errors)} transport / {Number(diag.protocol_errors)} protocol
        </span>}
        {diag.consecutive_failures > 0 && <span className="text-destructive">{diag.consecutive_failures} consecutive failures</span>}
        {rejected > 0 && <span role="alert" className="basis-full break-words text-destructive">
          {rejected} {rejected === 1 ? "output" : "outputs"} unconfirmed{diag.output_error && ` · ${diag.output_error}`}
        </span>}
        {diag.last_error && diag.last_error !== diag.output_error &&
          <span className={cn("basis-full break-words", healthy ? "text-muted-foreground" : "text-destructive")}>
            {!hasPoll ? "Startup error" : healthy ? "Previous error" : "Last error"} · {diag.last_error}
          </span>}
      </>}
    </div>
  )
}

function Metric({ label, value }: { label: string; value: string | number }) {
  return <span>
    <span className="block text-muted-foreground">{label}</span>
    <span className="font-mono">{value}</span>
  </span>
}

type Sample = {
  response: ModbusProbeApiResponse
  requested: number
  range: boolean
  target: string
  time: string
}

// A range result is a sequence of raw words/bits. Never infer a float, scale,
// writable output or second channel inside an already configured 32-bit pair.
function newInputs(sample: Sample, existing: ModbusChannel[]): ModbusChannel[] {
  if (!sample.range || !sample.response.ok) return []
  const names = new Set(existing.map((ch) => ch.name))
  const used = new Set<string>()
  for (const ch of existing) {
    for (let i = 0; i < registerWidth(ch); i++) used.add(`${ch.kind}:${ch.address + i}`)
  }
  const additions: ModbusChannel[] = []
  for (const { kind, address, error } of sample.response.channels) {
    const key = `${kind}:${address}`
    if (error || used.has(key)) continue
    const base = `${modbusArea[kind].toLowerCase()}_${address}`
    let name = base
    for (let suffix = 2; names.has(name); suffix++) name = `${base}_${suffix}`
    names.add(name)
    used.add(key)
    additions.push({ name, kind, address, access: "read", data_type: "u16", word_order: "hi_lo" })
  }
  return additions
}

export function ModbusProbe({
  device, dirty, serialBusy, preset, onAdd,
}: {
  device: ModbusDevice
  dirty: boolean
  serialBusy: boolean
  preset: ReactNode
  onAdd: (channels: ModbusChannel[]) => void
}) {
  const [mode, setMode] = useState<"range" | "saved" | null>(null)
  const [pending, setPending] = useState(false)
  const [sample, setSample] = useState<Sample | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [kind, setKind] = useState<ModbusChannelKind>("holding_register")
  const [offset, setOffset] = useState("0")
  const [length, setLength] = useState("2")
  const active = useRef<AbortController | null>(null)
  const clear = useCallback(() => {
    active.current?.abort()
    active.current = null
    setPending(false)
    setSample(null)
    setError(null)
  }, [])
  // Edits, changing station and closing the panel all invalidate the
  // result. An in-flight response must never re-enable an old import.
  useLayoutEffect(() => {
    if (dirty || serialBusy) clear()
    return () => active.current?.abort()
  }, [dirty, serialBusy, clear])

  const address = Number(offset)
  const count = Number(length)
  const limit = kind === "coil" || kind === "discrete_input" ? 2000 : 125
  const valid = /^\d+$/.test(offset) && /^\d+$/.test(length) &&
    count >= 1 && count <= limit && address + count <= 65536
  const reason = dirty ? "Save changes before probing." :
    serialBusy ? "A local program is running. Stop it before opening the serial port for a separate probe." : null
  const run = async (range: boolean) => {
    if (pending || reason || (range && !valid)) return
    const request = new AbortController()
    active.current = request
    setMode(range ? "range" : "saved")
    setPending(true)
    setError(null)
    setSample(null)
    try {
      const response = await probeModbusDevice(device, range ? { kind, address, count } : {}, request.signal)
      if (request.signal.aborted) return
      if (range && response.ok && (response.channels.length !== count ||
        response.channels.some((row, i) => row.kind !== kind || row.address !== address + i || row.error))) {
        setError("The reply did not match the requested range. Read it again before adding channels.")
        return
      }
      const t = device.transport
      const endpoint = t.kind === "tcp" ? `${t.host}:${t.port}` : t.serial_device
      setSample({
        response, range,
        requested: range ? count : device.channels.length,
        target: `${endpoint} · ID ${device.slave_id}`,
        time: new Date().toLocaleTimeString(),
      })
    } catch (err) {
      if (!request.signal.aborted) setError(err instanceof DocumentConflictError
        ? "Device changed on disk. Reload it before probing."
        : String(err))
    } finally {
      if (active.current === request) {
        active.current = null
        setPending(false)
      }
    }
  }

  const additions = useMemo(() => sample && !reason ? newInputs(sample, device.channels) : [],
    [sample, reason, device.channels])
  return (
    <>
      <SectionHeader title="Connection" action={
        <div className="flex flex-wrap items-center gap-2">
          {preset}
          <Button size="sm" variant="outline" disabled={pending || !!reason} aria-expanded={mode === "range"}
            onClick={() => { if (mode !== "range") { clear(); setMode("range") } }}>
            Read range
          </Button>
          <Button size="sm" variant="outline" disabled={pending || !!reason} onClick={() => void run(false)}>
            <Activity className="size-3.5" /> Test &amp; Probe
          </Button>
        </div>
      } />
      {reason && <div role="status" className="mb-2 text-xs text-warn">{reason}</div>}
      {mode && (
        <section aria-label="Modbus probe" className="mb-4 space-y-3 rounded border border-border bg-secondary/20 p-3 text-xs">
          <div className="flex items-center justify-between gap-2">
            <span className="inline-flex items-center gap-2 font-medium">
              <Activity className="size-4 text-trend" />
              {mode === "range" ? "Address range" : device.channels.length ? "Saved channels" : "Connection check · HR 0"} · read-only
            </span>
            <Button size="icon-xs" variant="ghost" aria-label="Close probe" onClick={() => { clear(); setMode(null) }}>
              <X className="size-3.5" />
            </Button>
          </div>
          {mode === "range" && <div className="flex flex-wrap items-center gap-2">
            <EnumSelect<ModbusChannelKind>
              aria-label="Probe area"
              value={kind}
              onValueChange={(v) => { clear(); setKind(v) }}
              options={[
                { value: "holding_register", label: "Holding · FC03" },
                { value: "input_register", label: "Input · FC04" },
                { value: "coil", label: "Coil · FC01" },
                { value: "discrete_input", label: "Discrete · FC02" },
              ]}
              className="h-8 w-36 text-xs"
            />
            <label className="flex items-center gap-2">Offset (0-based)
              <Input aria-label="Probe address" inputMode="numeric" value={offset}
                onChange={(e) => { clear(); setOffset(e.target.value) }} className="h-8 w-20 font-mono text-xs" />
            </label>
            <label className="flex items-center gap-2">Count
              <Input aria-label="Probe count" inputMode="numeric" value={length}
                onChange={(e) => { clear(); setLength(e.target.value) }} className="h-8 w-16 font-mono text-xs" />
            </label>
            <Button variant="primary" size="sm" disabled={pending || !!reason || !valid}
              onClick={() => void run(true)}>Read</Button>
            {!valid && <span role="alert" className="text-destructive">Read 1–{limit} points within offsets 0–65535.</span>}
          </div>}
          {pending && <div role="status">Reading saved device…</div>}
          {error && <div role="alert" className="break-words text-destructive">{error}</div>}
          {sample && <ProbeResult sample={sample} />}
          {sample?.range && sample.response.ok && !reason && additions.length < sample.requested && <div className="text-muted-foreground">
            {sample.requested - additions.length} already configured · existing channels will be kept.
          </div>}
          {additions.length > 0 && (
            <Button variant="outline" size="xs" onClick={() => { clear(); setMode(null); onAdd(additions) }}>
              <Plus className="size-3" /> Add {additions.length} read-only {additions.length === 1 ? "channel" : "channels"} to draft
            </Button>
          )}
        </section>
      )}
    </>
  )
}

function ProbeResult({ sample }: { sample: Sample }) {
  const { response, requested, target, time } = sample
  const [page, setPage] = useState(0)
  const [query, setQuery] = useState("")
  const pageSize = 32
  const start = page * pageSize
  // Filter saved points only. Range imports always refer to the entire read.
  const needle = query.trim().toLowerCase()
  const matches = !needle ? response.channels : response.channels.filter((ch) =>
    `${ch.name} ${modbusArea[ch.kind]} ${ch.address}`.toLowerCase().includes(needle))
  const rows = matches.slice(start, start + pageSize)
  const good = response.channels.filter((ch) => !ch.error).length
  const ok = response.ok && requested === good
  return (
    <div className="space-y-2">
      <div role="status" className="flex flex-wrap items-center gap-x-4 gap-y-1 text-muted-foreground">
        <span className={cn("inline-flex items-center gap-1 font-medium", ok ? "text-highlight" : "text-destructive")}>
          {ok ? <CheckCircle2 className="size-3.5" /> : <AlertCircle className="size-3.5" />}
          {requested ? `${good}/${requested} read` : ok ? "Device replied · No configured channels" : "Probe failed"}
        </span>
        <span className="font-mono">{target}</span>
        <span>Sampled {time} · {response.rtt_ms === 0 ? "<1" : response.rtt_ms} ms total</span>
      </div>
      {response.error && <div className="break-words text-destructive">{response.error}</div>}
      {!sample.range && response.channels.length > pageSize && <div className="flex flex-wrap items-center gap-2">
        <Input type="search" aria-label="Filter probe results" placeholder="Channel or offset"
          className="h-8 w-48 text-xs" value={query} onChange={(e) => { setQuery(e.target.value); setPage(0) }} />
        {needle && <span role="status">{matches.length === 0 ? "No matching channels" :
          `${matches.length} matching ${matches.length === 1 ? "channel" : "channels"}`}</span>}
      </div>}
      {rows.length > 0 && (
        <div key={`${page}:${needle}`} className="max-h-60 overflow-auto rounded border border-border bg-background">
          <table className="ia2-table w-full text-left text-xs">
            <thead className="sticky top-0 bg-secondary text-muted-foreground">
              <tr>
                {["Channel", "Offset", "Raw hex", "Decoded", "f32 by word order"].map((label) =>
                  <th key={label} className="whitespace-nowrap px-2 py-1.5">{label}</th>)}
              </tr>
            </thead>
            <tbody className="font-mono">
              {rows.map((ch, i) => (
                <tr key={i} className="border-t border-border">
                  <td className="px-2 py-2">{ch.name}</td>
                  <td className="whitespace-nowrap px-2 py-2">{modbusArea[ch.kind]} {ch.address}</td>
                  <td className="whitespace-nowrap px-2 py-2">{ch.raw_hex || "—"}</td>
                  <td className="px-2 py-2">
                    {ch.error ? <span className="text-destructive">{ch.error}</span> : ch.decoded}
                  </td>
                  <td className="px-2 py-2"><FloatOrders values={ch.decodings} /></td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}
      {matches.length > pageSize && (
        <div className="flex flex-wrap items-center justify-end gap-2 tabular-nums">
          {sample.range && <EnumSelect aria-label="Jump to offsets" className="mr-auto h-8 w-40 text-xs"
            value={String(page)} onValueChange={v => setPage(Number(v))}
            options={Array.from({ length: Math.ceil(matches.length / pageSize) }, (_, i) => {
              const first = matches[i * pageSize]
              const last = matches[Math.min((i + 1) * pageSize, matches.length) - 1]
              return { value: String(i), label: `${modbusArea[first.kind]} ${first.address}–${last.address}` }
            })} />}
          <Button variant="ghost" size="xs" disabled={page === 0} onClick={() => setPage(page - 1)}>Previous results</Button>
          <span>{start + 1}–{start + rows.length} / {matches.length}</span>
          <Button variant="ghost" size="xs" disabled={start + rows.length >= matches.length}
            onClick={() => setPage(page + 1)}>Next results</Button>
        </div>
      )}
    </div>
  )
}

function FloatOrders({ values }: { values?: ModbusProbeApiDecodings }) {
  if (values?.u32_hi_lo == null) return <>—</>
  const orders = {
    ABCD: values.f32_hi_lo, CDAB: values.f32_lo_hi,
    BADC: values.f32_byte_swap_hi_lo, DCBA: values.f32_byte_swap_lo_hi,
  }
  return <div className="grid grid-cols-2 gap-x-3 gap-y-1 text-[11px]">
    {Object.entries(orders).map(([order, value]) => (
      <span key={order} className="whitespace-nowrap">
        <span className="text-muted-foreground">{order}</span>{" "}
        {value != null && Number.isFinite(value) ? (Object.is(value, -0) ? "-0" : String(value)) : "—"}
      </span>
    ))}
  </div>
}
