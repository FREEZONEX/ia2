import { useRef, useState, type ReactNode } from "react"
import { ChevronRight, X } from "lucide-react"
import { Dialog, DialogClose, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog"
import { bindingVariable, colorBinding, cssColor, displayBinding, resolveBinding, resolveStateFeedback } from "@/lib/hmi-binding"
import type { HmiNode } from "@/types/generated/HmiNode"
import type { VarSnapshot } from "@/types/generated/VarSnapshot"
import type { HmiActionError } from "./HmiCanvasActions"
import { resolveNodeFeedback } from "./hmi-node-feedback"
import type { ProcessItem, ProcessPlan } from "./process-layout"
import { analogScale, HmiSymbol, type SymbolLive } from "./symbols"
import "./process-diagram.css"

type Feed = { snapshot: VarSnapshot | null; fresh: boolean }
const fmt = (v: number) => Number.isInteger(v) ? String(v) : v.toFixed(1)
const quality = (s: string) => s === "stale" ? "Stale" : "Unknown"

function AlarmMark() {
  return <svg data-hmi-alarm="true" width={13} height={13} viewBox="0 0 13 13" className="shrink-0" aria-hidden="true">
    <rect width={13} height={13} rx={2.5} className="fill-hmi-alarm" />
    <rect x={5.6} y={2.6} width={1.8} height={4.9} rx={0.9} className="fill-hmi-alarm-foreground" />
    <circle cx={6.5} cy={9.9} r={1.05} className="fill-hmi-alarm-foreground" />
  </svg>
}

function MeterGlyph({ alarm, stale }: { alarm: boolean; stale: boolean }) {
  return <svg width={48} height={48} viewBox="0 0 48 48" className="overflow-visible">
    <circle cx={24} cy={24} r={19}
      className={alarm ? "fill-hmi-surface stroke-hmi-alarm" : "fill-hmi-surface stroke-hmi-line-strong"}
      strokeWidth={alarm ? 2 : 1.5} strokeDasharray={stale ? "3 2" : undefined} />
    <line x1={12} y1={24} x2={36} y2={24} className="stroke-hmi-faint" strokeWidth={1.5} />
    <text x={24} y={21} textAnchor="middle" className={alarm ? "fill-hmi-alarm font-mono text-[10px] font-medium" : "fill-foreground font-mono text-[10px] font-medium"}>PV</text>
    <line x1={17} y1={31} x2={31} y2={31} className={alarm ? "stroke-hmi-alarm" : "stroke-hmi-process-line"} strokeWidth={2.5} strokeLinecap="round" />
    {alarm && <g data-hmi-alarm="true" transform="translate(34 3)">
      <rect width={13} height={13} rx={2.5} className="fill-hmi-alarm" />
      <rect x={5.6} y={2.6} width={1.8} height={4.9} rx={0.9} className="fill-hmi-alarm-foreground" />
      <circle cx={6.5} cy={9.9} r={1.05} className="fill-hmi-alarm-foreground" />
    </g>}
  </svg>
}

function caption({ device, feedback, command }: ProcessItem) {
  const label = device.props.label
  const b = feedback ?? device.bind.value ?? command
  return typeof label === "string" && label ? label : b ? bindingVariable(b) : device.id
}

function Instrument({ item, snapshot, fresh }: Feed & { item: ProcessItem }) {
  const { device: d, meter, command } = item
  const { state, sources } = resolveNodeFeedback(d, snapshot, fresh)
  const live: SymbolLive = {}
  for (const [key, b] of Object.entries(d.bind)) live[key] = b ? resolveBinding(snapshot, b) : null
  const level = d.symbol === "tank"
  const sp = meter?.bind.sp ?? d.bind.sp
  const value = d.bind.value
  const unit = (typeof d.props.unit === "string" && d.props.unit)
    || (typeof meter?.props.unit === "string" && meter.props.unit) || ""
  const status = state === "on" ? "ON" : state === "off" ? "OFF" : state ? quality(state) : null
  const cmd = command && resolveStateFeedback(snapshot, command, fresh)
  const target = sp && resolveStateFeedback(snapshot, sp, fresh)
  const alert = d.bind.fault ?? d.bind.alarm
  const fault = alert && resolveStateFeedback(snapshot, alert, fresh)
  const liveColor = d.bind.color ? colorBinding(snapshot, d.bind.color) : null

  const scaleProps = meter?.props ?? (d.symbol === "analog" ? d.props : undefined)
  const numericVal = value ? resolveBinding(snapshot, value) : null
  const numericSp = sp ? resolveBinding(snapshot, sp) : null
  const { min, max, lo, hi, scaled, banded, alarm: outOfBand, position: pct } = analogScale(scaleProps, numericVal)

  return <>
    <div className="pd-glyph" data-symbol={d.symbol} aria-hidden="true">
      {d.symbol === "analog" ? <MeterGlyph alarm={outOfBand || fault === "on"} stale={!fresh || sources.length > 0} /> :
        <HmiSymbol symbol={d.symbol} w={level ? 68 : 54} h={level ? 96 : 48}
          props={{ ...d.props, label: null }} live={live} feedback={state}
          liveColor={liveColor} />}
    </div>
    <div className="pd-body">
      <strong>{caption(item)}</strong>
      {value && <div className={outOfBand ? "pd-number pd-alarm" : "pd-number"}
        style={!outOfBand && liveColor ? { color: cssColor(liveColor) } : undefined}>
        {outOfBand && <AlarmMark />}
        {displayBinding(snapshot, value) ?? "—"}<small>{unit}</small>
      </div>}
      {scaled && <div className="pd-scale" aria-hidden="true">
        <div className="pd-track">
          {banded && <div className="pd-band" style={{ left: pct(lo), right: `calc(100% - ${pct(hi)})` }} />}
          {numericVal != null && <div className={outOfBand ? "pd-fill pd-fill-alarm" : "pd-fill"} style={{ width: pct(numericVal) }} />}
          {numericSp != null && <div className="pd-sp-tick" style={{ left: pct(numericSp) }} />}
        </div>
        <div className="pd-limits"><span>{fmt(min)}</span><span>{fmt(max)}</span></div>
      </div>}
      {target && sp && <span className="pd-meta pd-sp"><span>SP</span> <span>{target === "unknown" || target === "stale"
        ? quality(target) : <>{displayBinding(snapshot, sp) ?? "—"}{unit && <small>{unit}</small>}</>}</span></span>}
      {cmd && <span className="pd-meta"><span>CMD</span> <span>{cmd === "on" ? "ON" : cmd === "off" ? "OFF" : quality(cmd)}</span></span>}
      {status && <span className="pd-meta pd-status" data-state={state}><span>FB</span> <span>{status}</span></span>}
      {fault === "on" && <span className="pd-alarm"><AlarmMark />Alarm</span>}
      {fault && fault !== "off" && fault !== "on" && <span className="pd-stale">Alarm {quality(fault)}</span>}
      {(!fresh || sources.length > 0) && <span className="pd-stale">{quality("stale")}{sources.length ? ` · ${sources.join(", ")}` : ""}</span>}
    </div>
  </>
}

export function ProcessDiagram({ plan, snapshot, fresh, renderNode, actionError }: Feed & {
  plan: ProcessPlan
  renderNode: (node: HmiNode, sheet?: symbol) => ReactNode
  actionError?: HmiActionError | null
}) {
  const [selected, setSelected] = useState<{ item: ProcessItem; sheet: symbol } | null>(null)
  const trigger = useRef<HTMLButtonElement | null>(null)
  // A reloaded document can reuse a device ID for a different write target.
  const active = selected && plan.items.includes(selected.item) ? selected.item : null
  const controls = active?.controls.filter(n =>
    !n.bind.visible || resolveBinding(snapshot, n.bind.visible) !== 0) ?? []
  const sheetError = active && actionError && actionError.sheet === selected?.sheet &&
    active.controls.some(n => n.id === actionError.nodeId) ? actionError.message : null
  return <section className="pd" aria-label="Vertical process diagram">
    <header><strong>Process</strong>
      <span>Tap a device for details</span>
    </header>
    {plan.items.map(item => {
      const flow = item.outgoing && resolveStateFeedback(snapshot, item.outgoing, fresh)
      const reverse = flow === "on" && (resolveBinding(snapshot, item.outgoing!) ?? 0) < 0
      return <div className="pd-stage" key={item.device.id}>
        <button type="button" className="pd-row" aria-haspopup="dialog" data-device={item.device.id}
          onClick={e => { trigger.current = e.currentTarget; setSelected({ item, sheet: Symbol() }) }}>
          <Instrument item={item} snapshot={snapshot} fresh={fresh} />
          <ChevronRight aria-hidden size={18} />
        </button>
        {flow && <div className="pd-link" data-flow={flow}>
          <i className={flow === "on" ? (reverse ? "hmi-flow-v-rev" : "hmi-flow-v") : undefined} />
          {(flow === "unknown" || flow === "stale") && <span>Flow unavailable</span>}
        </div>}
      </div>
    })}
    {!!plan.notes.length && <div className="hmi-controls-view pd-notes">{plan.notes.map(n => renderNode(n))}</div>}
    {active && <Dialog open onOpenChange={open => { if (!open) setSelected(null) }}>
      <DialogContent showCloseButton={false} className="pd-sheet"
        onEscapeKeyDown={e => { if (e.target instanceof HTMLInputElement && e.target.value) e.preventDefault() }}
        onCloseAutoFocus={e => { e.preventDefault(); trigger.current?.focus({ preventScroll: true }) }}>
        <header>
          <DialogTitle>{caption(active)}</DialogTitle>
          <DialogClose aria-label="Close"><X size={19} /></DialogClose>
        </header>
        <DialogDescription>{controls.length ? "Device controls"
          : "Read only · No control configured for this device"}</DialogDescription>
        <div className="pd-row"><Instrument item={active} snapshot={snapshot} fresh={fresh} /></div>
        {controls.length > 0 && <div className="hmi-controls-view">{controls.map(n => renderNode(n, selected?.sheet))}</div>}
        {sheetError && <p role="alert" className="pd-error">{sheetError}</p>}
      </DialogContent>
    </Dialog>}
  </section>
}
