import {
  Activity,
  AlertCircle,
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  Info,
  Loader2,
  Plus,
  Settings,
  Trash2,
} from "@/components/ui/icons"
import { Fragment, useEffect, useRef, useState } from "react"

import { Button } from "@/components/ui/button"
import { EnumSelect } from "@/components/ui/enum-select"
import { Field } from "@/components/ui/field"
import { Input } from "@/components/ui/input"
import { NumberCell } from "@/components/ui/number-cell"
import { fetchRuntimeStatus, fetchServerHealth, probeModbusDevice } from "@/lib/api"
import { cn } from "@/lib/utils"
import { useRuntime } from "@/state/runtime"
import type { Device } from "@/types/generated/Device"
import type { ModbusAccess } from "@/types/generated/ModbusAccess"
import type { ModbusChannel } from "@/types/generated/ModbusChannel"
import type { ModbusChannelKind } from "@/types/generated/ModbusChannelKind"
import type { ModbusDataBits } from "@/types/generated/ModbusDataBits"
import type { ModbusDataType } from "@/types/generated/ModbusDataType"
import type { ModbusDiagnostics } from "@/types/generated/ModbusDiagnostics"
import type { ModbusFailsafe } from "@/types/generated/ModbusFailsafe"
import type { ModbusParity } from "@/types/generated/ModbusParity"
import type { ModbusProbeApiResponse } from "@/types/generated/ModbusProbeApiResponse"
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

export function ModbusDeviceEditor({ device, onSave, link }: DeviceEditorProps) {
  const { isRunning, attached } = useRuntime()
  const { draft, setDraft, dirty, reload, conflict } = useDeviceDraft(device)
  const [showAdvanced, setShowAdvanced] = useState(false)
  const [expandedRow, setExpandedRow] = useState<number | null>(null)
  const [demoAddr, setDemoAddr] = useState<string>("127.0.0.1:5502")
  const [liveDiag, setLiveDiag] = useState<ModbusDiagnostics | null>(null)

  // Live probe state
  const [probeOpen, setProbeOpen] = useState(false)
  const [probing, setProbing] = useState(false)
  const [probeResult, setProbeResult] = useState<ModbusProbeApiResponse | null>(null)
  const [probeError, setProbeError] = useState<string | null>(null)
  const [adhocKind, setAdhocKind] = useState<ModbusChannelKind>("holding_register")
  const [adhocAddr, setAdhocAddr] = useState(0)
  const [adhocCount, setAdhocCount] = useState(2)
  const probeSeqRef = useRef(0)
  useEffect(() => () => {
    probeSeqRef.current++
  }, [])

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

  // Poll live ModbusDiagnostics from /api/runtime/status while running locally.
  useEffect(() => {
    if (!isRunning || attached) {
      setLiveDiag(null)
      return
    }
    let cancelled = false
    let timer: ReturnType<typeof setTimeout> | null = null
    const tick = async () => {
      try {
        const status = await fetchRuntimeStatus()
        if (!cancelled) {
          const entry = status.device_health.find((d) => d.name === device.name)
          setLiveDiag(entry?.modbus ?? null)
        }
      } catch {
        /* ignore transient fetch failures */
      }
      if (!cancelled) timer = setTimeout(() => void tick(), 1500)
    }
    void tick()
    return () => {
      cancelled = true
      if (timer !== null) clearTimeout(timer)
    }
  }, [isRunning, attached, device.name])

  if (draft.protocol !== "modbus") return null

  const update = (patch: Partial<typeof draft>) =>
    setDraft({ ...draft, ...patch } as Device)

  const setChannel = (idx: number, patch: Partial<ModbusChannel>) => {
    const next = [...draft.channels]
    const merged: ModbusChannel = { ...next[idx], ...patch }
    // Keep access consistent when switching to read-only input tables.
    if (merged.kind === "discrete_input" || merged.kind === "input_register") {
      merged.access = "read"
      delete merged.failsafe
      delete merged.deadband
    }
    // Bit extraction only applies to 16-bit register channels.
    if (
      merged.kind === "coil" ||
      merged.kind === "discrete_input" ||
      merged.data_type === "u32" ||
      merged.data_type === "i32" ||
      merged.data_type === "f32"
    ) {
      delete merged.bit
    }
    next[idx] = merged
    update({ channels: next })
  }

  const addChannel = () => {
    const usedNames = new Set(draft.channels.map((c) => c.name))
    let suffix = draft.channels.length
    while (usedNames.has(`ch_${suffix}`)) suffix++
    const prev = draft.channels[draft.channels.length - 1]
    const prevStep =
      prev && (prev.data_type === "u32" || prev.data_type === "i32" || prev.data_type === "f32")
        ? 2
        : 1
    const nextKind: ModbusChannelKind = prev?.kind ?? "holding_register"
    const isInput = nextKind === "discrete_input" || nextKind === "input_register"
    update({
      channels: [
        ...draft.channels,
        {
          name: `ch_${suffix}`,
          kind: nextKind,
          address: prev ? Math.min(65535, prev.address + prevStep) : 0,
          data_type: prev?.data_type ?? "u16",
          word_order: prev?.word_order ?? "hi_lo",
          access: isInput ? "read" : prev?.access ?? "write",
        },
      ],
    })
  }

  const removeChannel = (idx: number) => {
    if (expandedRow === idx) setExpandedRow(null)
    else if (expandedRow != null && expandedRow > idx) setExpandedRow(expandedRow - 1)
    update({ channels: draft.channels.filter((_, i) => i !== idx) })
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

  const runProbe = async (adhoc: boolean) => {
    const seq = ++probeSeqRef.current
    setProbing(true)
    setProbeError(null)
    setProbeOpen(true)
    try {
      const res = await probeModbusDevice(
        device.name,
        adhoc ? { kind: adhocKind, address: adhocAddr, count: adhocCount } : {},
      )
      if (seq !== probeSeqRef.current) return
      setProbeResult(res)
    } catch (e) {
      if (seq !== probeSeqRef.current) return
      setProbeError(String(e))
      setProbeResult(null)
    } finally {
      if (seq === probeSeqRef.current) setProbing(false)
    }
  }

  const modiconSuspect = draft.channels.some(
    (c) => c.address >= 30001 && c.address <= 49999,
  )

  return (
    <>
      <DeviceSaveBar
        name={device.name}
        protocol="Modbus"
        dirty={dirty}
        onSave={() => onSave(draft)}
        reload={reload}
        conflict={conflict}
      />

      <div className="min-h-0 flex-1 space-y-6 overflow-auto p-4">
        {/* Live closed-loop Modbus telemetry strip while runtime is active */}
        {liveDiag && <LiveDiagnosticsBar diag={liveDiag} />}

        <section>
          <SectionHeader
            title="Connection"
            action={
              <div className="flex flex-wrap items-center gap-2">
                <Button
                  size="sm"
                  variant="ghost"
                  onClick={applyDemoPreset}
                  title={`Point this device at the built-in local Modbus TCP simulator (${demoAddr})`}
                >
                  Use demo slave ({demoAddr})
                </Button>
                <Button
                  size="sm"
                  variant="outline"
                  disabled={probing}
                  onClick={() => void runProbe(false)}
                  title={
                    dirty
                      ? "Save changes first to probe your latest edits (currently probes the saved device config)"
                      : "Connect directly to this Modbus slave, measure RTT, and decode registers across word orders"
                  }
                >
                  {probing ? (
                    <Loader2 className="mr-1.5 size-3.5 animate-spin" />
                  ) : (
                    <Activity className="mr-1.5 size-3.5" />
                  )}
                  Test &amp; Probe
                </Button>
              </div>
            }
          />
          <ModbusTransportEditor
            transport={draft.transport}
            onTransport={(t) => update({ transport: t })}
          />
          <div className="mt-3 ia2-field-grid">
            <Field label="Slave ID (1–247)">
              <NumberCell
                min={1}
                max={247}
                fallback={1}
                value={draft.slave_id}
                onChange={(n) => update({ slave_id: n })}
              />
            </Field>
            <Field label="Poll interval (ms)">
              <NumberCell
                min={5}
                max={60000}
                fallback={100}
                value={draft.poll_interval_ms}
                onChange={(n) => update({ poll_interval_ms: n })}
              />
            </Field>
            <Field label="Request timeout (ms)">
              <NumberCell
                min={50}
                max={30000}
                fallback={1000}
                value={draft.timeout_ms ?? 1000}
                onChange={(n) => update({ timeout_ms: n })}
              />
            </Field>
          </div>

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
                    title="Initial retry delay after link loss (doubles up to 10 s)"
                  >
                    <NumberCell
                      min={100}
                      max={30000}
                      fallback={1000}
                      value={draft.reconnect_backoff_ms ?? 1000}
                      onChange={(n) => update({ reconnect_backoff_ms: n })}
                    />
                  </Field>
                  <Field
                    label="Inter-frame delay (ms)"
                    title="RS-485 bus turnaround settle between requests (0 = none)"
                  >
                    <NumberCell
                      min={0}
                      max={1000}
                      fallback={0}
                      value={draft.inter_frame_delay_ms ?? 0}
                      onChange={(n) =>
                        update({ inter_frame_delay_ms: n > 0 ? n : undefined })
                      }
                    />
                  </Field>
                  <Field
                    label="Max span gap (regs)"
                    title="Gap bridged into one bulk read (0 = never bridge gaps)"
                  >
                    <NumberCell
                      min={0}
                      max={64}
                      fallback={8}
                      value={draft.max_span_gap ?? 8}
                      onChange={(n) => update({ max_span_gap: n })}
                    />
                  </Field>
                  <Field
                    label="Unhealthy after failures"
                    title="Consecutive poll failures before link trips unhealthy (1 = fastest)"
                  >
                    <NumberCell
                      min={1}
                      max={20}
                      fallback={3}
                      value={draft.unhealthy_after_failures ?? 3}
                      onChange={(n) => update({ unhealthy_after_failures: n })}
                    />
                  </Field>
                  <Field
                    label="Output refresh (ms)"
                    title="Periodically re-push unchanged outputs for slave power-cycle recovery (0 = off)"
                  >
                    <NumberCell
                      min={0}
                      max={60000}
                      fallback={0}
                      value={draft.output_refresh_ms ?? 0}
                      onChange={(n) =>
                        update({ output_refresh_ms: n > 0 ? n : undefined })
                      }
                    />
                  </Field>
                </div>
              </div>
            )}
          </div>
        </section>

        {/* Inline Live Probe & Word-Order Commissioning Drawer */}
        {probeOpen && (
          <section className="rounded-md border border-border bg-secondary/20 p-4">
            <div className="mb-3 flex flex-wrap items-center justify-between gap-2">
              <div className="flex items-center gap-2">
                <span className="text-sm font-medium">Live Modbus Probe</span>
                {dirty && (
                  <span className="text-xs text-warn">
                    Save changes to probe newly edited settings
                  </span>
                )}
              </div>
              <div className="flex flex-wrap items-center gap-2">
                <EnumSelect<ModbusChannelKind>
                  value={adhocKind}
                  onValueChange={setAdhocKind}
                  options={[
                    { value: "holding_register", label: "Holding Reg" },
                    { value: "input_register", label: "Input Reg" },
                    { value: "coil", label: "Coil" },
                    { value: "discrete_input", label: "Discrete In" },
                  ]}
                  className="h-7 w-32 text-xs"
                />
                <NumberCell
                  min={0}
                  max={65535}
                  value={adhocAddr}
                  onChange={setAdhocAddr}
                  className="h-7 w-20 text-xs"
                  aria-label="Probe address"
                />
                <NumberCell
                  min={1}
                  max={16}
                  fallback={2}
                  value={adhocCount}
                  onChange={setAdhocCount}
                  className="h-7 w-16 text-xs"
                  aria-label="Probe count"
                />
                <Button
                  size="sm"
                  variant="secondary"
                  disabled={probing}
                  onClick={() => void runProbe(true)}
                >
                  Read ad-hoc
                </Button>
                <Button
                  size="sm"
                  variant="ghost"
                  onClick={() => setProbeOpen(false)}
                >
                  Hide
                </Button>
              </div>
            </div>

            {probeError && (
              <div role="alert" className="text-xs text-destructive">
                {probeError}
              </div>
            )}
            {probeResult && (
              <div className="space-y-2">
                <div className="flex items-center gap-2 text-xs">
                  {probeResult.ok ? (
                    <span className="inline-flex items-center gap-1 font-medium text-highlight">
                      <CheckCircle2 className="size-3.5" /> Connected
                    </span>
                  ) : (
                    <span className="inline-flex items-center gap-1 font-medium text-destructive">
                      <AlertCircle className="size-3.5" /> Failed
                    </span>
                  )}
                  <span className="font-mono text-muted-foreground">
                    RTT {Number.isFinite(probeResult.rtt_ms) ? `${probeResult.rtt_ms.toFixed(1)} ms` : "—"}
                  </span>
                  {probeResult.error && (
                    <span className="text-destructive">{probeResult.error}</span>
                  )}
                </div>
                {probeResult.channels.length > 0 && (
                  <div className="overflow-x-auto rounded border border-border bg-background">
                    <table className="ia2-table w-full min-w-[640px] text-xs">
                      <thead>
                        <tr className="border-b border-border text-muted-foreground">
                          <th className="px-2 py-1.5">Channel</th>
                          <th className="px-2 py-1.5">Addr</th>
                          <th className="px-2 py-1.5">Raw hex</th>
                          <th className="px-2 py-1.5">Decoded</th>
                          <th className="px-2 py-1.5">All 32-bit word orders (f32 / i32)</th>
                        </tr>
                      </thead>
                      <tbody className="font-mono">
                        {probeResult.channels.map((ch, idx) => (
                          <tr key={idx} className="border-b border-border/50 last:border-0">
                            <td className="px-2 py-1.5">{ch.name}</td>
                            <td className="px-2 py-1.5 text-muted-foreground">{ch.address}</td>
                            <td className="px-2 py-1.5">{ch.raw_hex || "—"}</td>
                            <td className="px-2 py-1.5">
                              {ch.error ? (
                                <span className="text-destructive">{ch.error}</span>
                              ) : (
                                ch.decoded
                              )}
                            </td>
                            <td className="px-2 py-1.5 text-[11px] text-muted-foreground">
                              {ch.decodings ? (
                                <div className="flex flex-wrap gap-x-3 gap-y-0.5">
                                  <span>ABCD: {fmtF32(ch.decodings.f32_hi_lo)}</span>
                                  <span>CDAB: {fmtF32(ch.decodings.f32_lo_hi)}</span>
                                  <span>BADC: {fmtF32(ch.decodings.f32_byte_swap_hi_lo)}</span>
                                  <span>DCBA: {fmtF32(ch.decodings.f32_byte_swap_lo_hi)}</span>
                                </div>
                              ) : (
                                "—"
                              )}
                            </td>
                          </tr>
                        ))}
                      </tbody>
                    </table>
                  </div>
                )}
              </div>
            )}
          </section>
        )}

        <section>
          <SectionHeader
            title="Channels"
            action={
              <Button size="sm" variant="ghost" onClick={addChannel}>
                <Plus className="mr-1 size-3" />
                Add channel
              </Button>
            }
          />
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
          ) : (
            <div className="min-w-0 overflow-x-auto">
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
                    <th className="px-2 py-1.5 text-left">Linked to</th>
                    <th className="px-2 py-1.5"></th>
                  </tr>
                </thead>
                <tbody>
                  {draft.channels.map((ch, i) => {
                    const isReg =
                      ch.kind === "holding_register" || ch.kind === "input_register"
                    const is32 =
                      ch.data_type === "u32" ||
                      ch.data_type === "i32" ||
                      ch.data_type === "f32"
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
                    return (
                      <Fragment key={i}>
                        <tr className="border-b border-border align-top last:border-0">
                          <td className="px-2 py-1.5">
                            <Input
                              value={ch.name}
                              onChange={(e) => setChannel(i, { name: e.target.value })}
                              className="h-8 w-28 font-mono"
                            />
                          </td>
                          <td className="px-2 py-1.5">
                            <EnumSelect<ModbusChannelKind>
                              value={ch.kind}
                              onValueChange={(v) => setChannel(i, { kind: v })}
                              options={[
                                { value: "coil", label: "Coil" },
                                { value: "discrete_input", label: "Discrete Input" },
                                { value: "holding_register", label: "Holding Register" },
                                { value: "input_register", label: "Input Register" },
                              ]}
                              className="h-8 w-36"
                            />
                          </td>
                          <td className="px-2 py-1.5">
                            <NumberCell
                              min={0}
                              max={is32 ? 65534 : 65535}
                              value={ch.address}
                              onChange={(n) => setChannel(i, { address: n })}
                              className="h-8 w-[72px] font-mono"
                            />
                          </td>
                          <td className="px-2 py-1.5">
                            <EnumSelect<ModbusDataType>
                              value={ch.data_type ?? "u16"}
                              onValueChange={(v) => setChannel(i, { data_type: v })}
                              disabled={!isReg}
                              options={[
                                { value: "u16", label: "u16" },
                                { value: "i16", label: "i16" },
                                { value: "u32", label: "u32 (2reg)" },
                                { value: "i32", label: "i32 (2reg)" },
                                { value: "f32", label: "f32 (2reg)" },
                              ]}
                              className="h-8 w-28"
                            />
                          </td>
                          <td className="px-2 py-1.5">
                            <EnumSelect<ModbusWordOrder>
                              value={ch.word_order ?? "hi_lo"}
                              onValueChange={(v) => setChannel(i, { word_order: v })}
                              disabled={!isReg || !is32}
                              options={[
                                { value: "hi_lo", label: "ABCD (hi-lo)" },
                                { value: "lo_hi", label: "CDAB (lo-hi)" },
                                { value: "byte_swap_hi_lo", label: "BADC" },
                                { value: "byte_swap_lo_hi", label: "DCBA" },
                              ]}
                              className="h-8 w-32"
                            />
                          </td>
                          <td className="px-2 py-1.5">
                            <EnumSelect<ModbusAccess>
                              value={isReadOnlyKind ? "read" : ch.access ?? "write"}
                              onValueChange={(v) => setChannel(i, { access: v })}
                              disabled={isReadOnlyKind}
                              options={[
                                { value: "write", label: "write" },
                                { value: "read", label: "read-only" },
                              ]}
                              className="h-8 w-24"
                            />
                          </td>
                          <td className="px-2 py-1.5">
                            <button
                              type="button"
                              onClick={() => setExpandedRow(expanded ? null : i)}
                              className={cn(
                                "inline-flex h-8 items-center gap-1 whitespace-nowrap rounded border px-2 font-mono text-xs transition-colors",
                                badges.length > 0 || expanded
                                  ? "border-foreground/30 bg-accent text-foreground"
                                  : "border-border text-muted-foreground hover:bg-accent/50 hover:text-foreground",
                              )}
                              title="Configure linear scaling, register bit, deadband, and failsafe policy"
                            >
                              <Settings className="size-3 shrink-0" />
                              {badges.length > 0 ? badges.join(" · ") : "Tune"}
                            </button>
                          </td>
                          <td className="px-2 py-1.5">
                            <LinkedToCell channelName={ch.name} link={link} />
                          </td>
                          <td className="px-2 py-1.5 text-right">
                            <button
                              type="button"
                              onClick={() => removeChannel(i)}
                              className="inline-flex size-7 shrink-0 items-center justify-center rounded text-muted-foreground hover:bg-accent/40 hover:text-destructive"
                              title="Remove"
                            >
                              <Trash2 className="size-3.5" />
                            </button>
                          </td>
                        </tr>
                        {expanded && (
                          <tr className="border-b border-border bg-secondary/25">
                            <td colSpan={9} className="px-4 py-3">
                              <ChannelTuningRow
                                channel={ch}
                                isReg={isReg}
                                is16BitReg={isReg && !is32}
                                isWritable={!isReadOnlyKind && (ch.access ?? "write") === "write"}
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

function fmtF32(v: number | null | undefined): string {
  if (v == null) return "—"
  if (!Number.isFinite(v)) return "NaN"
  if (Math.abs(v) > 1e6 || (v !== 0 && Math.abs(v) < 1e-3)) return v.toExponential(2)
  return v.toFixed(3)
}

function LiveDiagnosticsBar({ diag }: { diag: ModbusDiagnostics }) {
  const errCount = Number(diag.transport_errors) + Number(diag.protocol_errors)
  return (
    <div className="flex flex-wrap items-center gap-x-4 gap-y-1 rounded-md border border-border bg-secondary/40 px-3 py-2 font-mono text-xs">
      <span
        className={cn(
          "inline-flex items-center gap-1.5 font-sans font-medium",
          diag.connected ? "text-highlight" : "text-destructive",
        )}
      >
        <span
          className={cn(
            "size-2 rounded-full",
            diag.connected ? "bg-highlight" : "bg-destructive",
          )}
        />
        {diag.connected ? "Modbus linked" : "Disconnected"}
      </span>
      <span className="text-muted-foreground">
        RTT{" "}
        <span className="text-foreground">
          {Number.isFinite(diag.avg_rtt_ms) ? `${diag.avg_rtt_ms.toFixed(1)} ms` : "—"}
        </span>{" "}
        (max {Number.isFinite(diag.max_rtt_ms) ? `${diag.max_rtt_ms.toFixed(1)} ms` : "—"})
      </span>
      <span className="text-muted-foreground">
        polls <span className="text-foreground">{Number(diag.poll_count).toLocaleString()}</span>{" "}
        ({diag.span_count} spans)
      </span>
      {Number(diag.poll_overruns) > 0 && (
        <span className="text-warn">overruns {Number(diag.poll_overruns)}</span>
      )}
      <span className="text-muted-foreground">
        writes <span className="text-foreground">{Number(diag.write_count).toLocaleString()}</span>
        {Number(diag.coalesced_writes) > 0 && ` (${Number(diag.coalesced_writes)} coalesced)`}
      </span>
      {errCount > 0 && (
        <span className="text-destructive">
          errors {errCount} (T:{Number(diag.transport_errors)} P:{Number(diag.protocol_errors)})
        </span>
      )}
      {diag.last_error && (
        <span className="truncate text-destructive" title={diag.last_error}>
          {diag.last_error}
        </span>
      )}
    </div>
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
  const setFailsafe = (mode: "zero" | "value" | "hold", val = 0) => {
    const next: ModbusFailsafe | undefined =
      mode === "zero"
        ? undefined
        : mode === "hold"
          ? { mode: "hold" }
          : { mode: "value", value: val }
    onChange({ failsafe: next })
  }

  return (
    <div className="space-y-3 text-xs">
      <div className="flex flex-wrap items-start gap-x-6 gap-y-3">
        {isReg && (
          <div className="space-y-1.5">
            <label className="flex items-center gap-2 font-medium text-foreground">
              <input
                type="checkbox"
                checked={!!channel.scale}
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
                <NumberCell
                  value={channel.scale.raw_min}
                  onChange={(n) => onChange({ scale: { ...channel.scale!, raw_min: n } })}
                  className="h-7 w-24 font-mono text-xs"
                />
                <span>..</span>
                <NumberCell
                  value={channel.scale.raw_max}
                  onChange={(n) => onChange({ scale: { ...channel.scale!, raw_max: n } })}
                  className="h-7 w-24 font-mono text-xs"
                />
                <span className="text-muted-foreground">→ eng</span>
                <NumberCell
                  value={channel.scale.eng_min}
                  onChange={(n) => onChange({ scale: { ...channel.scale!, eng_min: n } })}
                  className="h-7 w-20 font-mono text-xs"
                />
                <span>..</span>
                <NumberCell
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
                onChange={(e) => onChange({ bit: e.target.checked ? 0 : undefined })}
              />
              Packed register bit (0–15)
            </label>
            {channel.bit != null && (
              <NumberCell
                min={0}
                max={15}
                value={channel.bit}
                onChange={(n) => onChange({ bit: n })}
                className="h-7 w-20 font-mono text-xs"
              />
            )}
          </div>
        )}

        {isWritable && isReg && (
          <div className="space-y-1">
            <span className="block text-muted-foreground">Write deadband</span>
            <NumberCell
              min={0}
              fallback={0}
              value={channel.deadband ?? 0}
              onChange={(n) => onChange({ deadband: n > 0 ? n : undefined })}
              className="h-7 w-24 font-mono text-xs"
            />
          </div>
        )}

        {isWritable && (
          <div className="space-y-1">
            <span className="block text-muted-foreground">Stop / Trip failsafe</span>
            <div className="flex items-center gap-2">
              <EnumSelect<"zero" | "value" | "hold">
                value={fsMode}
                onValueChange={(m) =>
                  setFailsafe(
                    m,
                    channel.failsafe?.mode === "value" ? channel.failsafe.value : 0,
                  )
                }
                options={[
                  { value: "zero", label: "Zero (default)" },
                  { value: "value", label: "Custom safe value" },
                  { value: "hold", label: "Hold last output" },
                ]}
                className="h-7 w-40 text-xs"
              />
              {channel.failsafe?.mode === "value" && (
                <NumberCell
                  value={channel.failsafe.value}
                  onChange={(n) => setFailsafe("value", n)}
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
          serial_device: defaultSerialPath(),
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
            <NumberCell
              min={1}
              max={65535}
              fallback={502}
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
                onTransport({ ...transport, baud_rate: Number(v) || 9600 })
              }
              options={BAUD_RATES.map((b) => ({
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
                    { value: "on", label: "On (echo-tolerant)" },
                  ]}
                  className="h-9 w-full"
                />
              </Field>
              <Field label="RTS delay before (ms)">
                <NumberCell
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
                <NumberCell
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
              Device path: macOS{" "}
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
