import { Table } from "@/components/ui/table"
import { AlertCircle, Cable, Plus, Save, Settings, Table2, Trash2 } from "@/components/ui/icons"
import { Fragment, useCallback, useEffect, useId, useMemo, useRef, useState } from "react"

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
import { DocumentReloadButton, useDocumentDraft } from "@/lib/use-document-draft"
import { cn } from "@/lib/utils"
import { useSnapshotFresh } from "@/state/live-feed"
import { useRuntime } from "@/state/runtime"
import type { Direction } from "@/types/generated/Direction"
import type { Mapping } from "@/types/generated/Mapping"
import type { VariableInfo } from "@/types/generated/VariableInfo"
import { IoPatchbay } from "./IoPatchbay"
import { PlcReading } from "./IoFeedback"
import { chPortKey, inspectWiring, type ChannelDescriptor, type WiringProblem } from "./ioWiring"

export function IoMapPane() {
  const { project, iomap, isRunning, runningProject, saveIomap, selectDevice } = useRuntime()
  const localRun = isRunning && !!runningProject && runningProject === project?.name
  const fresh = useSnapshotFresh()
  const { draft, setDraft, dirty, conflict, reload } = useDocumentDraft(iomap, project?.name ?? "")
  const [saving, setSaving] = useState(false)
  const [vars, setVars] = useState<Record<string, VariableInfo[]>>({})
  const [expandedRow, setExpandedRow] = useState<number | null>(null)
  const [mode, setMode] = useState<"wire" | "table">("wire")
  const [variableError, setVariableError] = useState<string | null>(null)
  const [jumpRow, setJumpRow] = useState<number | null>(null)
  const tableRef = useRef<HTMLDivElement>(null)
  const listId = useId()
  const { byDevice, channels, problems } = useMemo(
    () => inspectWiring(project?.devices ?? [], draft.mappings),
    [project?.devices, draft.mappings],
  )
  const errors = Array.from(problems).filter(([, issue]) => issue.severity === "error")
  const [firstIndex, firstProblem] = errors[0] ?? Array.from(problems)[0] ?? []
  const problemRow = draft.mappings[firstIndex]
  useEffect(() => {
    if (jumpRow == null || mode !== "table") return
    const row = tableRef.current?.querySelector(`[data-mapping-index="${jumpRow}"]`)
    row?.scrollIntoView?.({ block: "center", inline: "nearest" })
    setJumpRow(null)
  }, [mode, jumpRow])

  // Single HTTP call fetches every variable across the project's own POUs.
  useEffect(() => {
    if (!project) return
    let cancelled = false
    setVariableError(null)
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
      .catch((error) => {
        if (cancelled) return
        setVars({})
        setVariableError(String(error))
      })
    return () => {
      cancelled = true
    }
  }, [project])

  const applications = useMemo(
    () => project?.pous.filter((p) => !p.path.startsWith("lib/")).map((p) => p.path) ?? [],
    [project],
  )

  const handleSave = useCallback(async () => {
    if (saving || !dirty || errors.length) return
    setSaving(true)
    try {
      await saveIomap(draft)
    } catch {
      /* provider displays the error */
    } finally {
      setSaving(false)
    }
  }, [saving, dirty, errors.length, saveIomap, draft])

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
    setJumpRow(draft.mappings.length)
    setDraft({
      ...draft,
      mappings: [
        ...draft.mappings,
        {
          application: applications[0] ?? "",
          variable: "",
          direction: "input",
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
    <main className="ia2-pane [&_.ia2-pane-header>div:first-child]:min-w-40">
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
            <Button size="sm" disabled={!dirty || saving || errors.length > 0} aria-busy={saving} onClick={() => void handleSave()}>
              <Save className="size-4" /> {saving ? "Saving…" : "Save changes"}
            </Button>
          </>
        }
      />
      {variableError && <div role="alert" className="px-4 py-2 text-xs text-destructive">Variable list unavailable · {variableError}</div>}
      {firstProblem && problemRow && (
        <div role="status" className={cn(
          "flex shrink-0 items-center gap-2 border-b border-border px-4 py-1.5 text-xs md:px-6",
          errors.length ? "bg-destructive/5 text-destructive" : "bg-warn/5 text-warn",
        )}>
          <AlertCircle className="size-4 shrink-0" />
          <span className="min-w-0 flex-1 break-words">
            <strong>Row {firstIndex + 1}</strong>
            {problemRow.channel && <span className="font-mono"> · {problemRow.device}/{problemRow.channel}</span>}
            {" · "}{firstProblem.message}
          </span>
          <Button size="xs" variant="outline" onClick={() => {
            setMode("table")
            setJumpRow(firstIndex)
          }}>Review ({problems.size})</Button>
        </div>
      )}
      {mode === "wire" ? (
        <IoPatchbay
          applications={applications}
          varsByApp={vars}
          devices={project?.devices ?? []}
          mappings={draft.mappings}
          isRunning={localRun}
          fresh={fresh}
          problems={problems}
          onAddMapping={addMapping}
          onUpdateMapping={set}
          onRemoveMapping={remove}
          onSelectDevice={(name) => {
            if (!dirty || window.confirm("Discard unsaved IO mappings and open the device?")) void selectDevice(name)
          }}
        />
      ) : (
        <div ref={tableRef} className="min-h-0 flex-1 overflow-auto px-4 pb-6 md:px-6">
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
              {Object.entries(vars).map(([app, variables]) => (
                <datalist key={app} id={`${listId}-vars-${encodeURIComponent(app)}`}>
                  {variables.map((v, i) => (
                    <option key={i} value={v.name}>{v.type_name} · {v.direction}</option>
                  ))}
                </datalist>
              ))}
              {Array.from(byDevice.values(), (group) => (
                <datalist key={group.name} id={`${listId}-channels-${encodeURIComponent(group.name)}`}>
                  {group.channels.map((c) => <option key={c.name} value={c.name} label={c.tag} />)}
                </datalist>
              ))}
              <Table className="ia2-table w-full min-w-[740px]">
                <thead className="text-xs text-muted-foreground">
                  <tr className="border-b border-border">
                    <th className="px-2 py-1.5 text-left">Application</th>
                    <th className="px-2 py-1.5 text-left">Variable</th>
                    <th className="px-2 py-1.5 text-left">Direction</th>
                    <th className="px-2 py-1.5 text-left">Device</th>
                    <th className="px-2 py-1.5 text-left">Channel</th>
                    <th className="px-2 py-1.5 text-left">PLC value</th>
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
                        listId={listId}
                        index={i}
                        problem={problems.get(i)}
                        channel={channels.get(chPortKey(m.device, m.channel))}
                        fresh={fresh}
                        applications={applications}
                        devices={project?.devices.map((d) => d.name) ?? []}
                        isRunning={localRun}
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
  listId,
  index,
  problem,
  channel,
  fresh,
  applications,
  devices,
  isRunning,
  expanded,
  onToggleExpand,
  onChange,
  onRemove,
}: {
  mapping: Mapping
  listId: string
  index: number
  problem?: WiringProblem
  channel?: ChannelDescriptor
  fresh: boolean
  applications: string[]
  devices: string[]
  isRunning: boolean
  expanded: boolean
  onToggleExpand: () => void
  onChange: (patch: Partial<Mapping>) => void
  onRemove: () => void
}) {
  const hasMeta =
    Boolean(mapping.unit) ||
    mapping.min != null ||
    mapping.max != null ||
    Boolean(mapping.description)

  return (
    <Fragment>
      <tr data-mapping-index={index} className={cn(
        "border-b border-border last:border-0",
        problem && (problem.severity === "error" ? "bg-destructive/5" : "bg-warn/5"),
      )}>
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
            aria-label={`Variable ${index + 1}`}
            list={`${listId}-vars-${encodeURIComponent(mapping.application)}`}
            value={mapping.variable}
            onChange={(e) => onChange({ variable: e.target.value })}
            className="h-8 w-40 font-mono"
            placeholder="counter"
          />
        </td>
        <td className="px-2 py-1.5">
          <Select
            value={mapping.direction}
            onValueChange={(v) => onChange({ direction: v as Direction })}
          >
            <SelectTrigger aria-label={`Direction ${index + 1}`} className="h-8 w-28">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              <SelectItem value="input" disabled={channel?.outputOnly}>← input</SelectItem>
              <SelectItem value="output" disabled={channel?.readOnly}>→ output</SelectItem>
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
            aria-label={`Channel ${index + 1}`}
            list={`${listId}-channels-${encodeURIComponent(mapping.device)}`}
            value={mapping.channel}
            onChange={(e) => onChange({ channel: e.target.value })}
            className="h-8 w-40 font-mono"
            placeholder="ch_0"
          />
        </td>
        <td className="px-2 py-1.5 font-mono tabular-nums text-[13px]">
          {isRunning ? (
            <PlcReading application={mapping.application} variable={mapping.variable} mapping={mapping} fresh={fresh} />
          ) : <span className="text-muted-foreground">—</span>}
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
      {problem && (
        <tr className={problem.severity === "error" ? "text-destructive" : "text-warn"}>
          <td colSpan={8} className="px-2 py-1 text-xs">Row {index + 1} · {problem.message}</td>
        </tr>
      )}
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
