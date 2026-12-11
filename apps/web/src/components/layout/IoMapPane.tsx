import { Table } from "@/components/ui/table"
import { Cable, Plus, Save, Settings, Table2, Trash2 } from "@/components/ui/icons"
import { Fragment, useCallback, useEffect, useMemo, useState } from "react"

import { Button } from "@/components/ui/button"
import { Input } from "@/components/ui/input"
import { NumberCell } from "@/components/ui/number-cell"
import { EmptyState } from "@/components/ui/empty-state"
import { PaneHeader } from "@/components/ui/pane-header"
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select"
import { fetchIomap, fetchProjectVariables } from "@/lib/api"
import { snapshotVariable } from "@/lib/hmi-binding"
import { DocumentReloadButton, useDocumentDraft } from "@/lib/use-document-draft"
import { cn } from "@/lib/utils"
import { useLastSnapshot } from "@/state/live-feed"
import { useRuntime } from "@/state/runtime"
import type { Direction } from "@/types/generated/Direction"
import type { Mapping } from "@/types/generated/Mapping"
import type { VarSnapshot } from "@/types/generated/VarSnapshot"
import type { VariableInfo } from "@/types/generated/VariableInfo"
import { IoPatchbay } from "./IoPatchbay"

export function IoMapPane() {
  const { project, iomap, isRunning, saveIomap, selectDevice } = useRuntime()
  const lastSnapshot = useLastSnapshot()
  const { draft, setDraft, dirty, conflict, reload } = useDocumentDraft(iomap, project?.name ?? "")
  const [saving, setSaving] = useState(false)
  const [vars, setVars] = useState<Record<string, VariableInfo[]>>({})
  const [expandedRow, setExpandedRow] = useState<number | null>(null)
  const [mode, setMode] = useState<"wire" | "table">("wire")

  // Single HTTP call fetches every variable across the project's own POUs.
  useEffect(() => {
    if (!project) return
    let cancelled = false
    fetchProjectVariables(project.name)
      .then((res) => {
        if (cancelled) return
        const grouped: Record<string, VariableInfo[]> = {}
        for (const v of res.variables) {
          if (v.file_path.startsWith("lib/")) continue
          const arr = grouped[v.file_path] ?? (grouped[v.file_path] = [])
          arr.push({ name: v.name, type_name: v.type_name, direction: v.direction })
        }
        setVars(grouped)
      })
      .catch(() => {})
    return () => {
      cancelled = true
    }
  }, [project])

  const applications = useMemo(
    () => project?.pous.filter((p) => !p.path.startsWith("lib/")).map((p) => p.path) ?? [],
    [project],
  )

  const handleSave = useCallback(async () => {
    if (saving || !dirty) return
    setSaving(true)
    try {
      await saveIomap(draft)
    } catch {
      /* provider displays the error */
    } finally {
      setSaving(false)
    }
  }, [saving, dirty, saveIomap, draft])

  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (!(event.metaKey || event.ctrlKey) || event.key.toLowerCase() !== "s") return
      if (document.querySelector('[role="dialog"], [role="alertdialog"]')) return
      if ((event.target as Element | null)?.closest?.('[aria-label="Monitor"]')) return
      event.preventDefault()
      if (dirty) void handleSave()
    }
    window.addEventListener("keydown", onKey, true)
    return () => window.removeEventListener("keydown", onKey, true)
  }, [dirty, handleSave])

  const set = (idx: number, patch: Partial<Mapping>) => {
    const next = draft.mappings.map((m, i) =>
      i === idx ? { ...m, ...patch } : m,
    )
    setDraft({ ...draft, mappings: next })
  }

  const addMapping = useCallback(
    (mapping: Mapping) => {
      setDraft((prev) => ({ ...prev, mappings: [...prev.mappings, mapping] }))
    },
    [setDraft],
  )

  const add = () => {
    setMode("table")
    setDraft({
      ...draft,
      mappings: [
        ...draft.mappings,
        {
          application: applications[0] ?? "",
          variable: "",
          direction: "output",
          device: project?.devices[0]?.name ?? "",
          channel: "",
        },
      ],
    })
  }

  const remove = (idx: number) => {
    if (expandedRow === idx) setExpandedRow(null)
    else if (expandedRow != null && expandedRow > idx) setExpandedRow(expandedRow - 1)
    setDraft({ ...draft, mappings: draft.mappings.filter((_, i) => i !== idx) })
  }

  return (
    <main className="ia2-pane">
      <PaneHeader
        title="IO Mapping"
        meta={dirty ? <span className="text-warn">Unsaved changes</span> : `${draft.mappings.length} bindings`}
        actions={
          <>
            <div
              className="inline-flex items-center rounded border border-border bg-secondary/40 p-0.5 text-xs"
              role="group"
              aria-label="IO Mapping view"
            >
              <button
                type="button"
                aria-pressed={mode === "wire"}
                onClick={() => setMode("wire")}
                className={cn(
                  "inline-flex h-7 items-center gap-1.5 rounded px-2.5 transition-colors",
                  mode === "wire"
                    ? "bg-background font-medium text-foreground shadow-xs"
                    : "text-muted-foreground hover:text-foreground",
                )}
              >
                <Cable className="size-3.5" />
                Wire
              </button>
              <button
                type="button"
                aria-pressed={mode === "table"}
                onClick={() => setMode("table")}
                className={cn(
                  "inline-flex h-7 items-center gap-1.5 rounded px-2.5 transition-colors",
                  mode === "table"
                    ? "bg-background font-medium text-foreground shadow-xs"
                    : "text-muted-foreground hover:text-foreground",
                )}
              >
                <Table2 className="size-3.5" />
                Table
              </button>
            </div>
            <DocumentReloadButton reload={() => reload(fetchIomap)} conflict={conflict} />
            <Button size="sm" variant="outline" onClick={add}>
              <Plus className="size-4" /> Add mapping
            </Button>
            <Button size="sm" disabled={!dirty || saving} aria-busy={saving} onClick={() => void handleSave()}>
              <Save className="size-4" /> {saving ? "Saving…" : "Save changes"}
            </Button>
          </>
        }
      />
      {mode === "wire" ? (
        <IoPatchbay
          applications={applications}
          varsByApp={vars}
          devices={project?.devices ?? []}
          mappings={draft.mappings}
          lastSnapshot={lastSnapshot}
          isRunning={isRunning}
          onAddMapping={addMapping}
          onUpdateMapping={set}
          onRemoveMapping={remove}
          onSelectDevice={(name) => void selectDevice(name)}
        />
      ) : (
        <div className="min-h-0 flex-1 overflow-auto px-4 pb-6 md:px-6">
          {draft.mappings.length === 0 ? (
            <EmptyState
              title="No variable bindings"
              actions={
                <Button size="sm" onClick={add}>
                  <Plus className="size-4" /> Add mapping
                </Button>
              }
            />
          ) : (
            <div className="min-w-0 overflow-x-auto">
              <Table className="ia2-table w-full min-w-[740px]">
                <thead className="text-xs text-muted-foreground">
                  <tr className="border-b border-border">
                    <th className="px-2 py-1.5 text-left">Application</th>
                    <th className="px-2 py-1.5 text-left">Variable</th>
                    <th className="px-2 py-1.5 text-left">Direction</th>
                    <th className="px-2 py-1.5 text-left">Device</th>
                    <th className="px-2 py-1.5 text-left">Channel</th>
                    <th className="px-2 py-1.5 text-left">Current</th>
                    <th className="px-2 py-1.5 text-left">Meta</th>
                    <th className="px-2 py-1.5"></th>
                  </tr>
                </thead>
                <tbody>
                  {draft.mappings.map((m, i) => {
                    const expanded = expandedRow === i
                    return (
                      <MappingRow
                        key={i}
                        mapping={m}
                        appVars={vars[m.application] ?? []}
                        channelNames={channelsOf(project, m.device)}
                        live={liveMappingValue(m, lastSnapshot)}
                        applications={applications}
                        devices={project?.devices.map((d) => d.name) ?? []}
                        isRunning={isRunning}
                        expanded={expanded}
                        onToggleExpand={() => setExpandedRow(expanded ? null : i)}
                        onChange={(patch) => set(i, patch)}
                        onRemove={() => remove(i)}
                      />
                    )
                  })}
                </tbody>
              </Table>
            </div>
          )}
        </div>
      )}
    </main>
  )
}

function MappingRow({
  mapping,
  appVars,
  channelNames,
  live,
  applications,
  devices,
  isRunning,
  expanded,
  onToggleExpand,
  onChange,
  onRemove,
}: {
  mapping: Mapping
  appVars: VariableInfo[]
  channelNames: string[]
  live: { value: string; stale: boolean } | null
  applications: string[]
  devices: string[]
  isRunning: boolean
  expanded: boolean
  onToggleExpand: () => void
  onChange: (patch: Partial<Mapping>) => void
  onRemove: () => void
}) {
  const varListId = useMemo(
    () => `vars-${mapping.application || "_"}`,
    [mapping.application],
  )
  const chListId = useMemo(
    () => `chs-${mapping.device || "_"}`,
    [mapping.device],
  )
  const hasMeta =
    Boolean(mapping.unit) ||
    mapping.min != null ||
    mapping.max != null ||
    Boolean(mapping.description)

  return (
    <Fragment>
      <tr className="border-b border-border last:border-0">
        <td className="px-2 py-1.5">
          <Select
            value={mapping.application}
            onValueChange={(v) => onChange({ application: v })}
          >
            <SelectTrigger className="h-8 w-40">
              <SelectValue placeholder="(none)" />
            </SelectTrigger>
            <SelectContent>
              {applications.map((a) => (
                <SelectItem key={a} value={a}>
                  {a}
                </SelectItem>
              ))}
              {mapping.application && !applications.includes(mapping.application) && (
                <SelectItem value={mapping.application}>{mapping.application}</SelectItem>
              )}
            </SelectContent>
          </Select>
        </td>
        <td className="px-2 py-1.5">
          <Input
            list={varListId}
            value={mapping.variable}
            onChange={(e) => onChange({ variable: e.target.value })}
            className="h-8 w-40 font-mono"
            placeholder="counter"
          />
          <datalist id={varListId}>
            {appVars.map((v) => (
              <option key={v.name} value={v.name}>
                {v.type_name} · {v.direction}
              </option>
            ))}
          </datalist>
        </td>
        <td className="px-2 py-1.5">
          <Select
            value={mapping.direction}
            onValueChange={(v) => onChange({ direction: v as Direction })}
          >
            <SelectTrigger className="h-8 w-28">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              <SelectItem value="input">← input</SelectItem>
              <SelectItem value="output">→ output</SelectItem>
            </SelectContent>
          </Select>
        </td>
        <td className="px-2 py-1.5">
          <Select
            value={mapping.device}
            onValueChange={(v) => onChange({ device: v })}
          >
            <SelectTrigger className="h-8 w-36">
              <SelectValue placeholder="(none)" />
            </SelectTrigger>
            <SelectContent>
              {devices.map((d) => (
                <SelectItem key={d} value={d}>
                  {d}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
        </td>
        <td className="px-2 py-1.5">
          <Input
            list={chListId}
            value={mapping.channel}
            onChange={(e) => onChange({ channel: e.target.value })}
            className="h-8 w-40 font-mono"
            placeholder="ch_0"
          />
          <datalist id={chListId}>
            {channelNames.map((c) => (
              <option key={c} value={c} />
            ))}
          </datalist>
        </td>
        <td className="px-2 py-1.5 font-mono tabular-nums text-[13px]">
          {isRunning ? (
            live ? (
              <span className={cn(live.stale && "text-warn")}>
                {live.value}
                {mapping.unit ? ` ${mapping.unit}` : ""}
                {live.stale && <span className="ml-1 font-sans text-[11px]">Stale</span>}
              </span>
            ) : (
              <span className="text-muted-foreground">—</span>
            )
          ) : (
            <span className="text-muted-foreground/60">·</span>
          )}
        </td>
        <td className="px-2 py-1.5">
          <button
            type="button"
            onClick={onToggleExpand}
            className={cn(
              "inline-flex h-8 items-center gap-1 rounded border px-2 font-mono text-xs transition-colors",
              hasMeta || expanded
                ? "border-foreground/30 bg-accent text-foreground"
                : "border-border text-muted-foreground hover:bg-accent/50 hover:text-foreground",
            )}
            title="Edit engineering unit, range (min/max), and HMI label"
          >
            <Settings className="size-3" />
            {mapping.unit || (hasMeta ? "Meta" : "Edit")}
          </button>
        </td>
        <td className="px-2 py-1.5 text-right">
          <button
            type="button"
            onClick={onRemove}
            className="inline-flex size-7 shrink-0 items-center justify-center rounded text-muted-foreground hover:bg-accent/40 hover:text-destructive"
            title="Remove"
          >
            <Trash2 className="size-3.5" />
          </button>
        </td>
      </tr>
      {expanded && (
        <tr className="border-b border-border bg-secondary/25">
          <td colSpan={8} className="px-4 py-3">
            <div className="flex flex-wrap items-end gap-3 text-xs">
              <div className="space-y-1">
                <span className="block text-muted-foreground">Description (HMI label)</span>
                <Input
                  value={mapping.description ?? ""}
                  onChange={(e) =>
                    onChange({ description: e.target.value || undefined })
                  }
                  placeholder="e.g. Tank level"
                  className="h-7 w-56 text-xs"
                />
              </div>
              <div className="space-y-1">
                <span className="block text-muted-foreground">Unit</span>
                <Input
                  value={mapping.unit ?? ""}
                  onChange={(e) => onChange({ unit: e.target.value || undefined })}
                  placeholder="%, °C, bar, RPM"
                  className="h-7 w-24 font-mono text-xs"
                />
              </div>
              <div className="space-y-1">
                <span className="block text-muted-foreground">Min</span>
                <NumberCell
                  value={mapping.min ?? 0}
                  onChange={(n) => onChange({ min: n })}
                  className="h-7 w-24 font-mono text-xs"
                />
              </div>
              <div className="space-y-1">
                <span className="block text-muted-foreground">Max</span>
                <NumberCell
                  value={mapping.max ?? 100}
                  onChange={(n) => onChange({ max: n })}
                  className="h-7 w-24 font-mono text-xs"
                />
              </div>
              {(mapping.min != null || mapping.max != null) && (
                <Button
                  size="sm"
                  variant="ghost"
                  className="h-7 text-xs"
                  onClick={() => onChange({ min: undefined, max: undefined })}
                >
                  Clear range
                </Button>
              )}
            </div>
          </td>
        </tr>
      )}
    </Fragment>
  )
}

function channelsOf(
  project: ReturnType<typeof useRuntime>["project"],
  deviceName: string,
): string[] {
  const device = project?.devices.find((d) => d.name === deviceName)
  if (!device) return []
  const names = device.channels.map((c) => c.name)
  // Modbus exposes built-in virtual link-health channels for closed-loop safety logic.
  if (device.protocol === "modbus") {
    names.push("_healthy", "_poll_age_ms")
  }
  return names
}

/** Resolve a mapping's live value directly from the runtime VarSnapshot so
 *  ALL protocols (Modbus TCP/RTU, EtherCAT, OPC UA, CANopen) show live values. */
function liveMappingValue(
  mapping: Mapping,
  snapshot: VarSnapshot | null,
): { value: string; stale: boolean } | null {
  if (!snapshot || !mapping.variable) return null
  const qualified = mapping.application
    ? `${mapping.application}.${mapping.variable}`
    : mapping.variable
  const found =
    snapshotVariable(snapshot, qualified) ??
    snapshotVariable(snapshot, mapping.variable)
  if (!found) return null
  return { value: found.value, stale: found.input?.stale === true }
}
