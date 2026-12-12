/**
 * The human editing surface for HMI screens — a palette to add elements
 * and an editable inspector for the selected one. Every edit goes through
 * the SAME `/ops` endpoint agents use, so human and agent authorship are
 * indistinguishable to the document, the SSE stream, and the canvas's
 * spawn animation. There is no separate "editor save" path to drift.
 */

import { createContext, useContext, useEffect, useMemo, useState } from "react"
import { Plus, Trash2, X } from "@/components/ui/icons"
import { Button } from "@/components/ui/button"

import { fetchHmiSymbols } from "@/lib/api"
import { canHostAction } from "@/lib/hmi-actions"
import { findNode } from "@/lib/hmi-document"
import { useHmiEdits, type HmiEdits } from "@/state/hmi-edit"
import type { HmiBinding } from "@/types/generated/HmiBinding"
import type { HmiDoc } from "@/types/generated/HmiDoc"
import type { HmiNode } from "@/types/generated/HmiNode"
import type { HmiSymbolInfo } from "@/types/generated/HmiSymbolInfo"

// ---- palette -------------------------------------------------------

/** Non-symbol node kinds a human can place, with sensible defaults. */
const BASE_KINDS: {
  label: string
  make: () => Record<string, unknown>
  w: number
  h: number
}[] = [
  { label: "text", make: () => ({ type: "text", text: "Label", style: "section" }), w: 160, h: 20 },
  { label: "value", make: () => ({ type: "value", label: "value" }), w: 220, h: 24 },
  { label: "button", make: () => ({ type: "button", label: "Button" }), w: 120, h: 32 },
  { label: "input", make: () => ({ type: "input", label: "setpoint" }), w: 220, h: 28 },
  { label: "trend", make: () => ({ type: "trend", series: [], window_s: 300 }), w: 480, h: 180 },
  { label: "alarmbar", make: () => ({ type: "alarmbar" }), w: 600, h: 32 },
  { label: "alarmlist", make: () => ({ type: "alarmlist", max_rows: 0 }), w: 360, h: 200 },
  { label: "nav", make: () => ({ type: "nav", label: "Detail", target: "" }), w: 120, h: 32 },
  { label: "rect", make: () => ({ type: "shape", shape: "rect", points: [] }), w: 160, h: 100 },
  { label: "ellipse", make: () => ({ type: "shape", shape: "ellipse", points: [] }), w: 100, h: 100 },
  {
    label: "polyline (pipe)",
    make: () => ({
      type: "shape",
      shape: "polyline",
      points: [[0, 16], [80, 16], [80, 48], [160, 48]],
      props: { stroke: "var(--hmi-line)", stroke_width: 4, radius: 8, arrow: true, casing: true },
    }),
    w: 160,
    h: 64,
  },
]

export function HmiPalette({
  doc,
  edits,
  saving,
}: {
  doc: HmiDoc | null
  edits: HmiEdits
  saving: boolean
}) {
  const [symbols, setSymbols] = useState<HmiSymbolInfo[]>([])
  const [kind, setKind] = useState("text")
  useEffect(() => {
    void fetchHmiSymbols().then(setSymbols).catch(() => {})
  }, [])

  const add = (
    base: Record<string, unknown>,
    w: number,
    h: number,
    prefix: string,
  ) => {
    if (saving || !doc) return
    const id = freshId(doc, prefix)
    // Stagger placements so consecutive adds don't stack invisibly.
    const n = countNodes(doc)
    const node = {
      id,
      x: 96 + (n % 6) * 24,
      y: 96 + (n % 6) * 24,
      w,
      h,
      ...base,
    }
    const op = { op: "add_node", parent: null, node: node as unknown as HmiNode, index: null } as const
    edits.enqueue(doc, {
      op,
      against: (latest) => findNode(latest.root, id)
        ? { ...op, node: { ...op.node, id: freshId(latest, prefix) } }
        : op,
    })
  }

  return (
    <div className="flex shrink-0 flex-wrap items-center gap-3 border-b border-border bg-background px-4 py-2">
      <label htmlFor="hmi-element-kind" className="text-xs font-medium">Insert element</label>
      <select id="hmi-element-kind" value={kind} onChange={event => setKind(event.target.value)} className="h-8 min-w-44 rounded border border-input bg-background px-2 text-[13px]">
        <optgroup label="Elements">{BASE_KINDS.map(item => <option key={item.label} value={item.label}>{item.label}</option>)}</optgroup>
        <optgroup label="Process symbols">{symbols.map(symbol => <option key={symbol.name} value={`symbol:${symbol.name}`}>{symbol.name}</option>)}</optgroup>
      </select>
      <Button size="sm" disabled={!doc || saving} onClick={() => {
        if (kind.startsWith("symbol:")) {
          const symbol = symbols.find(item => item.name === kind.slice(7))
          if (symbol) void add({ type: "symbol", symbol: symbol.name, props: {} }, symbol.default_size[0], symbol.default_size[1], symbol.name)
        } else {
          const item = BASE_KINDS.find(item => item.label === kind)
          if (item) void add(item.make(), item.w, item.h, item.label)
        }
      }}><Plus />Add element</Button>
    </div>
  )
}

function freshId(doc: HmiDoc | null, prefix: string): string {
  const used = new Set<string>()
  const walk = (n: HmiNode) => {
    used.add(n.id)
    if (n.type === "group") n.children.forEach(walk)
  }
  if (doc) walk(doc.root)
  let i = 1
  while (used.has(`${prefix}_${i}`)) i++
  return `${prefix}_${i}`
}

function countNodes(doc: HmiDoc | null): number {
  let n = 0
  const walk = (node: HmiNode) => {
    n++
    if (node.type === "group") node.children.forEach(walk)
  }
  if (doc) walk(doc.root)
  return n
}

// ---- editable inspector -------------------------------------------

type Patch = Record<string, unknown>
type NodePatch = (node: HmiNode) => Patch | null
const InspectorEdit = createContext<{
  base: HmiDoc
  node: HmiNode
  edits: HmiEdits
  draft: ReturnType<HmiEdits["snapshot"]>
} | null>(null)

function useInspectorEdit() {
  const editor = useContext(InspectorEdit)
  if (!editor) throw new Error("HMI property draft requires an inspector")
  return editor
}

function nodeIntent(node: HmiNode, build: NodePatch) {
  const patch = build(node)
  if (!patch) return null
  const op = { op: "update_node", id: node.id, patch } as const
  return {
    op,
    against: (doc: HmiDoc) => {
      const target = findNode(doc.root, node.id)
      const next = target?.type === node.type ? build(target) : null
      if (!next) throw new Error(`Element "${node.id}" or its property changed. Review the retained draft.`)
      return { ...op, patch: next }
    },
  }
}

export function HmiInspector({
  base,
  node,
  edits,
  variables,
  onClose,
}: {
  base: HmiDoc
  node: HmiNode
  edits: HmiEdits
  variables: string[]
  onClose: () => void
}) {
  const draft = useHmiEdits(edits)
  const patch = (build: NodePatch) => {
    const intent = nodeIntent(node, build)
    if (intent) edits.enqueue(base, intent)
  }
  const remove = () => {
    if (!confirm(`Delete element "${node.id}"?`)) return
    const op = { op: "remove_node", id: node.id } as const
    edits.enqueue(base, {
      op,
      against: (doc) => {
        if (findNode(doc.root, node.id)?.type !== node.type) {
          throw new Error(`Element "${node.id}" changed. Review the retained removal.`)
        }
        return op
      },
    })
  }

  return (
    <InspectorEdit.Provider value={{ base, node, edits, draft }}>
    <aside aria-label="Element properties" className="ia2-hmi-inspector flex w-72 shrink-0 flex-col gap-4 overflow-auto border-l border-border bg-background p-4 text-[13px]">
      <div className="flex items-center justify-between">
        <span className="truncate font-mono text-[12px] text-foreground">
          {node.id}
        </span>
        <div className="flex items-center gap-1">
          <button
            type="button"
            title="Delete element"
            onClick={() => void remove()}
            className="rounded p-1 text-muted-foreground hover:text-destructive"
          >
            <Trash2 className="size-3.5" />
          </button>
          <button
            type="button"
            onClick={onClose}
            aria-label="Close properties"
            title="Close properties"
            className="rounded px-1 text-muted-foreground hover:text-foreground"
          >
            <X className="size-4" />
          </button>
        </div>
      </div>
      <div className="-mt-2 font-mono text-xs text-muted-foreground">
        {node.type}
        {node.type === "symbol" && ` · ${node.symbol}`}
      </div>

      <Section label="Geometry">
        <div className="grid grid-cols-2 gap-1.5">
          {(["x", "y", "w", "h"] as const).map((k) => (
            <NumField
              key={k}
              label={k}
              value={node[k]}
              toPatch={(v) => ({ [k]: v })}
            />
          ))}
        </div>
      </Section>

      <TypeFields node={node} />

      <Section label="Bindings">
        <BindingsEditor node={node} />
      </Section>

      {/* validate_hmi rejects actions on non-control node types; keep the
          editor from authoring them. A legacy action still shows so it
          can be removed. */}
      {(canHostAction(node.type) || Object.keys(node.action).length > 0) && (
        <Section label="Actions">
          <ActionsEditor node={node} patch={patch} />
        </Section>
      )}

      {/* Shared datalist for every variable field in this panel. */}
      <datalist id="hmi-vars">
        {variables.map((v) => (
          <option key={v} value={v} />
        ))}
      </datalist>
    </aside>
    </InspectorEdit.Provider>
  )
}

function Section({
  label,
  children,
}: {
  label: string
  children: React.ReactNode
}) {
  return (
    <div>
      <div className="mb-1 text-xs font-medium text-muted-foreground">
        {label}
      </div>
      {children}
    </div>
  )
}

function NumField({
  label,
  value,
  toPatch,
}: {
  label: string
  value: number
  toPatch: (v: number) => Patch
}) {
  return (
    <TextField compact label={label} value={String(value)} toPatch={(text) => {
      const number = Number(text)
      return Number.isFinite(number) ? toPatch(Math.round(number)) : null
    }} />
  )
}

function TextField({
  label,
  value,
  placeholder,
  list,
  field = label,
  compact = false,
  toPatch,
}: {
  label: string
  value: string
  placeholder?: string
  list?: string
  field?: string
  compact?: boolean
  toPatch: (text: string, node: HmiNode) => Patch | null
}) {
  const { base, node, edits, draft: { fields, pending } } = useInspectorEdit()
  const key = JSON.stringify([node.id, node.type, field])
  const previous = pending.filter((edit) => edit.field?.key === key).at(-1)?.field?.text ?? value
  const draft = fields.get(key)
  const commit = () => edits.commitField(key)
  return (
    <label className={compact ? "flex items-center gap-1" : "flex items-center gap-1.5"}>
      <span className={compact ? "w-3 font-mono text-xs text-muted-foreground" : "w-14 shrink-0 truncate font-mono text-xs text-muted-foreground"} title={label}>
        {label}
      </span>
      <input
        value={draft?.text ?? previous}
        list={list}
        placeholder={placeholder}
        onChange={(e) => edits.typeField(key, e.target.value, {
          base, nodeId: node.id, original: previous,
          makeIntent: (text) => nodeIntent(node, (target) => toPatch(text, target)),
        })}
        onBlur={commit}
        onKeyDown={(e) => e.key === "Enter" && commit()}
        className="h-6 w-full min-w-0 rounded border border-input bg-background px-1 font-mono text-xs text-foreground outline-none focus:border-ring"
      />
    </label>
  )
}

function SharedTrendScale({ checked }: { checked: boolean }) {
  const { base, node, edits } = useInspectorEdit()
  return (
    <label className="mt-2 flex items-center gap-1.5 text-xs text-muted-foreground">
      <input type="checkbox" checked={checked} onChange={event => {
        const shared = event.target.checked
        const intent = nodeIntent(node, () => ({ shared_scale: shared }))
        if (intent) edits.enqueue(base, intent)
      }} />
      Use a shared Y axis by default
    </label>
  )
}

/** Per-type editable fields (the common ones; exotic props stay CLI-side). */
function TypeFields({
  node,
}: {
  node: HmiNode
}) {
  switch (node.type) {
    case "text": {
      const color = typeof node.props["color"] === "string" ? (node.props["color"] as string) : ""
      const size = typeof node.props["size"] === "number" ? String(node.props["size"]) : ""
      return (
        <Section label="Text">
          <div className="space-y-1.5">
            <TextField label="text" value={node.text} toPatch={(v) => ({ text: v })} />
            <TextField
              label="style"
              value={node.style}
              placeholder="body | section | title | caption"
              toPatch={(v) => ({ style: v })}
            />
            <TextField
              label="color"
              value={color}
              placeholder="ok | warn | alarm | #hex"
              toPatch={(v) => ({ props: { color: v || null } })}
            />
            <TextField
              label="size"
              value={size}
              placeholder="px"
              toPatch={(v) => {
                const n = Number(v)
                return { props: { size: v === "" || !Number.isFinite(n) ? null : n } }
              }}
            />
          </div>
        </Section>
      )
    }
    case "operation":
      return (
        <Section label="Operation">
          <TextField label="group" value={node.group} toPatch={(group) => ({ group })} />
        </Section>
      )
    case "shape": {
      const fill = typeof node.props["fill"] === "string" ? (node.props["fill"] as string) : ""
      const stroke = typeof node.props["stroke"] === "string" ? (node.props["stroke"] as string) : ""
      const sw =
        typeof node.props["stroke_width"] === "number" ? String(node.props["stroke_width"]) : ""
      const rx =
        typeof node.props["radius"] === "number"
          ? String(node.props["radius"])
          : typeof node.props["rx"] === "number"
            ? String(node.props["rx"])
            : ""
      const isLine = node.shape === "line" || node.shape === "polyline"
      const arrow = node.props["arrow"] === true
      const casing = node.props["casing"] === true
      return (
        <Section label="Shape">
          <div className="space-y-1.5">
            {!isLine && (
              <TextField
                label="fill"
                value={fill}
                placeholder="ok | warn | #hex | empty"
                toPatch={(v) => ({ props: { fill: v || null } })}
              />
            )}
            <TextField
              label="stroke"
              value={stroke}
              placeholder="color/token"
              toPatch={(v) => ({ props: { stroke: v || null } })}
            />
            <TextField
              label="width"
              value={sw}
              placeholder="px"
              toPatch={(v) => {
                const n = Number(v)
                return { props: { stroke_width: v === "" || !Number.isFinite(n) ? null : n } }
              }}
            />
            <TextField
              label="radius"
              value={rx}
              placeholder="px"
              toPatch={(v) => {
                const n = Number(v)
                const key = isLine ? "radius" : "rx"
                return { props: { [key]: v === "" || !Number.isFinite(n) ? null : n } }
              }}
            />
            {isLine && <ShapeFlagCheckboxes arrow={arrow} casing={casing} />}
          </div>
        </Section>
      )
    }
    case "value":
    case "input":
      return (
        <Section label={node.type === "input" ? "Input" : "Value"}>
          <div className="space-y-1.5">
            <TextField
              label="label"
              value={node.label ?? ""}
              toPatch={(v) => ({ label: v || null })}
            />
            <TextField
              label="unit"
              value={node.unit ?? ""}
              toPatch={(v) => ({ unit: v || null })}
            />
          </div>
        </Section>
      )
    case "button":
      return (
        <Section label="Button">
          <TextField label="label" value={node.label} toPatch={(v) => ({ label: v })} />
        </Section>
      )
    case "nav":
      return (
        <Section label="Nav">
          <div className="space-y-1.5">
            <TextField label="label" value={node.label} toPatch={(v) => ({ label: v })} />
            <TextField
              label="target"
              value={node.target}
              placeholder="screen slug"
              toPatch={(v) => ({ target: v })}
            />
          </div>
        </Section>
      )
    case "symbol": {
      const label = typeof node.props["label"] === "string" ? (node.props["label"] as string) : ""
      const unit = typeof node.props["unit"] === "string" ? (node.props["unit"] as string) : ""
      const color = typeof node.props["color"] === "string" ? (node.props["color"] as string) : ""
      const orientation = typeof node.props["orientation"] === "string" ? (node.props["orientation"] as string) : ""
      const numStr = (k: string) => (typeof node.props[k] === "number" ? String(node.props[k]) : "")
      const hasRange = ["analog", "bar", "gauge", "tank"].includes(node.symbol)
      const hasOrient = ["valve", "pipe", "bar"].includes(node.symbol)
      const toOptNum = (key: string) => (v: string) => {
        const n = Number(v)
        return { props: { [key]: v.trim() === "" || !Number.isFinite(n) ? null : n } }
      }
      return (
        <Section label="Symbol props">
          <div className="space-y-1.5">
            <TextField
              label="label"
              value={label}
              toPatch={(v) => ({ props: { label: v || null } })}
            />
            <TextField
              label="unit"
              value={unit}
              toPatch={(v) => ({ props: { unit: v || null } })}
            />
            {hasRange && (
              <div className="grid grid-cols-2 gap-1.5">
                <TextField compact label="min" value={numStr("min")} placeholder="0" toPatch={toOptNum("min")} />
                <TextField compact label="max" value={numStr("max")} placeholder="100" toPatch={toOptNum("max")} />
                <TextField compact label="lo" value={numStr("lo")} placeholder="band" toPatch={toOptNum("lo")} />
                <TextField compact label="hi" value={numStr("hi")} placeholder="band" toPatch={toOptNum("hi")} />
              </div>
            )}
            {hasOrient && (
              <TextField
                label="orient"
                value={orientation}
                placeholder="h | v"
                toPatch={(v) => ({ props: { orientation: v.trim() || null } })}
              />
            )}
            <TextField
              label="color"
              value={color}
              placeholder="token | #hex"
              toPatch={(v) => ({ props: { color: v.trim() || null } })}
            />
          </div>
        </Section>
      )
    }
    case "trend":
      return (
        <Section label="Trend series (comma-sep variables)">
          <TextField
            label="vars"
            value={node.series.map((s) => s.variable).join(", ")}
            list="hmi-vars"
            toPatch={(v) => ({
                series: v
                  .split(",")
                  .map((s) => s.trim())
                  .filter(Boolean)
                  .map((variable) => ({ variable, label: node.series.find(s => s.variable === variable)?.label ?? null })),
            })}
          />
          <SharedTrendScale checked={node.shared_scale === true} />
        </Section>
      )
    case "alarmlist":
      return (
        <Section label="Alarm list">
          <TextField
            label="rows"
            value={String(node.max_rows)}
            placeholder="0 = 8"
            toPatch={(v) => {
              const n = Number(v)
              return { max_rows: !Number.isFinite(n) ? 0 : Math.max(0, Math.round(n)) }
            }}
          />
        </Section>
      )
    default:
      return null
  }
}

/** The bind map, editable per known key of the node type (plus the keys
 *  already present). Value = variable name with autocomplete; empty
 *  clears the binding. */
function BindingsEditor({ node }: { node: HmiNode }) {
  const keys = useMemo(() => {
    const known: Record<string, string[]> = {
      value: ["value", "color"],
      input: ["value", "enable"],
      button: ["on", "enable"],
      symbol: symbolBindKeys(node),
      text: ["text", "color"],
      shape: node.type === "shape" && (node.shape === "line" || node.shape === "polyline")
        ? ["flow", "stroke"]
        : ["fill", "stroke"],
      trend: [],
      alarmbar: [],
      alarmlist: [],
    }
    const base = known[node.type] ?? []
    const existing = Object.keys(node.bind)
    // Every element can be condition-shown; keep `visible` last so the
    // common keys stay on top.
    return Array.from(new Set([...base, ...existing, "visible"]))
  }, [node])

  if (keys.length === 0) {
    return (
      <div className="text-xs text-muted-foreground/70">
        This element has no bindable props.
      </div>
    )
  }
  return (
    <div className="space-y-1.5">
      {keys.map((k) => {
        const b = node.bind[k]
        const current = b == null ? "" : typeof b === "string" ? b : b.variable
        const isSpec = b != null && typeof b !== "string"
        return (
          <TextField
            key={k}
            label={isSpec ? `${k}*` : k}
            value={current}
            placeholder="variable"
            list="hmi-vars"
            field={`bind.${k}`}
            toPatch={(v, target) => {
              const name = v.trim()
              const binding = target.bind[k]
              // Keep the other parts of the binding when renaming the variable.
              const next = name && binding && typeof binding === "object"
                ? { ...binding, variable: name } : name || null
              return { bind: { [k]: next } }
            }}
          />
        )
      })}
    </div>
  )
}

function symbolBindKeys(node: HmiNode): string[] {
  if (node.type !== "symbol") return []
  switch (node.symbol) {
    case "tank":
      return ["value", "alarm", "color"]
    case "valve":
      return ["open", "fault"]
    case "pump":
    case "motor":
      return ["running", "fault"]
    case "fan":
    case "conveyor":
      return ["running", "fault"]
    case "gauge":
    case "setpoint":
    case "sparkline":
      return ["value"]
    case "analog":
      return ["value", "sp"]
    case "bar":
    case "led":
      return ["value", "color"]
    case "pipe":
    case "pipe_h":
    case "pipe_v":
      return ["flow", "color"]
    case "indicator":
      return ["on", "alarm"]
    case "switch":
      return ["on"]
    default:
      return []
  }
}

/** Simple action editor: one row per gesture the node type supports
 *  (`tap` for most, `commit` for inputs) — kind, variable, confirm. */
function ActionsEditor({
  node,
  patch,
}: {
  node: HmiNode
  patch: (build: NodePatch) => void
}) {
  const gesture = node.type === "input" ? "commit" : "tap"
  const a = node.action[gesture]
  const kinds =
    node.type === "input"
      ? ["set_value"]
      : ["toggle", "write", "pulse", "increment", "nav"]

  const setKind = (kind: string) => {
    if (kind === "") {
      patch(() => ({ action: { [gesture]: null } }))
      return
    }
    const next: Record<string, unknown> =
      kind === "nav"
        ? { kind, target: "" }
        : kind === "write"
          ? { kind, variable: "", value: 1, confirm: true }
          : kind === "pulse"
            ? { kind, variable: "", ms: 500, confirm: true }
            : kind === "set_value"
              ? { kind, variable: "", min: null, max: null, confirm: true }
              : kind === "increment"
                ? { kind, variable: "", step: 1, min: null, max: null, confirm: true }
                : { kind, variable: "", confirm: true }
    patch(() => ({ action: { [gesture]: next } }))
  }

  const changeAction = (target: HmiNode, delta: Patch): Patch | null => {
    const action = target.action[gesture]
    return action && action.kind === a?.kind
      ? { action: { [gesture]: { ...action, ...delta } } } : null
  }

  return (
    <div className="space-y-1.5">
      <label className="flex items-center gap-1.5">
        <span className="w-10 shrink-0 font-mono text-xs text-muted-foreground">
          {gesture}
        </span>
        <select
          value={a?.kind ?? ""}
          onChange={(e) => setKind(e.target.value)}
          className="h-6 w-full rounded border border-input bg-background px-1 font-mono text-xs text-foreground outline-none"
        >
          <option value="">none</option>
          {kinds.map((k) => (
            <option key={k} value={k}>
              {k}
            </option>
          ))}
        </select>
      </label>
      {a && a.kind !== "nav" && (
        <TextField
          label="var"
          value={"variable" in a ? a.variable : ""}
          list="hmi-vars"
          field="action.variable"
          toPatch={(v, node) => changeAction(node, { variable: v })}
        />
      )}
      {a && a.kind === "increment" && (
        <TextField
          label="step"
          value={String(a.step)}
          field="action.step"
          toPatch={(v, node) => {
            const n = Number(v)
            return Number.isFinite(n) && n !== 0 ? changeAction(node, { step: n }) : null
          }}
        />
      )}
      {a && a.kind === "nav" && (
        <TextField
          label="target"
          value={a.target}
          placeholder="screen slug"
          field="action.target"
          toPatch={(v, node) => changeAction(node, { target: v })}
        />
      )}
      {a && a.kind !== "nav" && (
        <label className="flex items-center gap-1.5 text-xs text-muted-foreground">
          <input
            type="checkbox"
            checked={"confirm" in a ? a.confirm : true}
            onChange={(e) => {
              const confirm = e.target.checked
              patch((node) => changeAction(node, { confirm }))
            }}
          />
          require confirmation
        </label>
      )}
    </div>
  )
}
export type { HmiBinding }

function ShapeFlagCheckboxes({
  arrow,
  casing,
}: {
  arrow: boolean
  casing: boolean
}) {
  const { base, node, edits } = useInspectorEdit()
  const toggle = (key: "arrow" | "casing", next: boolean) => {
    const intent = nodeIntent(node, () => ({ props: { [key]: next } }))
    if (intent) edits.enqueue(base, intent)
  }
  return (
    <div className="flex items-center gap-3 pt-0.5 text-xs text-muted-foreground">
      <label className="flex items-center gap-1">
        <input
          type="checkbox"
          checked={arrow}
          onChange={(e) => toggle("arrow", e.target.checked)}
        />
        arrow
      </label>
      <label className="flex items-center gap-1">
        <input
          type="checkbox"
          checked={casing}
          onChange={(e) => toggle("casing", e.target.checked)}
        />
        pipe casing
      </label>
    </div>
  )
}
