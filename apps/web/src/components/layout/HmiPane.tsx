/**
 * HMI view: toolbar (title, ISA level, operate/arrange switch, check) +
 * the live canvas, plus the human editing surface — Arrange mode shows the
 * palette strip and an editable inspector (geometry, props, bindings,
 * actions), Operate mode a read-only one. Both agents (via `cs hmi op`)
 * and humans edit through the same /ops endpoint — drags included — so
 * either side's changes land live on the other's canvas and neither can
 * overwrite what the other added.
 */

import { useCallback, useEffect, useMemo, useRef, useState } from "react"
import { ExternalLink, Hand, MousePointerClick, RefreshCw, ShieldAlert } from "@/components/ui/icons"

import { HmiCanvas, type CanvasMode } from "@/components/hmi/HmiCanvas"
import { HmiInspector, HmiPalette } from "@/components/hmi/HmiEditorPanel"
import { HmiHostProvider, type HmiHost } from "@/components/hmi/host"
import {
  ackRuntimeAlarm,
  apiFetch,
  checkHmi,
  documentVersion,
  fetchHmi,
  fetchProjectVariables,
  fetchRuntimeAlarms,
  fetchRuntimeHistory,
  fetchRuntimeStatus,
  generateHmi,
  writeVariable,
} from "@/lib/api"
import { findNode } from "@/lib/hmi-document"
import { PaneHeader } from "@/components/ui/pane-header"
import { EmptyState } from "@/components/ui/empty-state"
import { Button } from "@/components/ui/button"
import { cn } from "@/lib/utils"
import { useHmiMutation } from "@/state/hmi-live"
import { hmiEditsFor, useHmiEdits } from "@/state/hmi-edit"
import { useRuntime } from "@/state/runtime"
import { outputLatchMessage } from "@/lib/output-latch"
import type { HmiDoc } from "@/types/generated/HmiDoc"
import type { HmiIssue } from "@/types/generated/HmiIssue"
import type { HmiNode } from "@/types/generated/HmiNode"

export function HmiPane() {
  const { currentHmi, project } = useRuntime()
  const [mode, setMode] = useState<CanvasMode>("operate")
  if (!currentHmi || !project) {
    return (
      <EmptyState title="No screen selected" description="Choose a screen in the HMI section to operate it or edit its layout." />
    )
  }
  const key = JSON.stringify([project.name, project.path, currentHmi])
  return (
    <HmiScreenPane key={key} draftKey={key} project={project.name} path={currentHmi}
      mode={mode} onModeChange={setMode} />
  )
}

function HmiScreenPane({ draftKey, project, path, mode, onModeChange }: {
  draftKey: string
  project: string
  path: string
  mode: CanvasMode
  onModeChange: (mode: CanvasMode) => void
}) {
  const { selectHmi, attached } = useRuntime()
  const screen = useMemo(() => ({ project, path }), [project, path])
  const [edits] = useState(() => hmiEditsFor(draftKey, screen))
  const draft = useHmiEdits(edits)
  const [selected, setSelected] = useState<string | null>(() =>
    draft.fields.values().next().value?.nodeId ?? null)
  const [doc, setDoc] = useState<HmiDoc | null>(null)
  const [issues, setIssues] = useState<HmiIssue[]>([])
  const [issuesOpen, setIssuesOpen] = useState(false)
  const [generating, setGenerating] = useState(false)
  const [variables, setVariables] = useState<string[]>([])
  const [checkError, setCheckError] = useState<string | null>(null)
  const mutation = useHmiMutation(project)
  const [reloads, setReloads] = useState(0)
  const reviewing = useRef(false)
  const [reviewedVersion, setReviewedVersion] = useState<string | undefined>()
  const onDocLoaded = useCallback((loaded: HmiDoc | null) => {
    setDoc(loaded)
    if (reviewing.current) {
      reviewing.current = false
      setReviewedVersion(loaded ? documentVersion(loaded) : undefined)
    }
  }, [])

  // The IDE-side host: documents and writes go through the project
  // server; nav switches the workbench's active screen. The standalone
  // edge panel provides its own implementation of this seam.
  const host = useMemo<HmiHost>(
    () => ({
      // Attached to an edge, the canvas below is rendering the EDGE's snapshot
      // stream while `writeVariable` still posts to this server's own runtime
      // — there is no edge write proxy. Refuse rather than command a runtime
      // the operator is not looking at; MonitorPane has always done the same.
      writesBlocked: attached
        ? "Attached to a remote edge — values are the edge's, writes are not proxied; read-only"
        : null,
      fetchDoc: () => fetchHmi(screen),
      operationFetch: (input, init) => apiFetch(input, init, screen.project),
      write: writeVariable,
      nav: (target) => void selectHmi(target),
      runtimeState: async () => {
        const s = await fetchRuntimeStatus()
        const latch = outputLatchMessage(s)
        // mode rides along so a paused scan loop doesn't show as a
        // green "Running" in the canvas alarmbar. unhealthyDevices does
        // the same job for a dead fieldbus: the scan loop keeps running
        // and every value keeps updating, so without this the IDE's
        // alarmbar shows a calm green plant while the bus is down —
        // the standalone edge panel has always shown it.
        return {
          running: s.running && !latch,
          retainProblem: s.retain?.attention ?? null,
          alarm: [s.last_error, latch].filter(Boolean).join(". ") || null,
          mode: s.mode?.kind,
          scanPeriodMs: s.scan_period_ms,
          unhealthyDevices: s.device_health
            .filter((d) => !d.healthy)
            .map((d) => d.name),
        }
      },
      history: (vars, stepMs) => fetchRuntimeHistory(vars, { stepMs }),
      alarms: fetchRuntimeAlarms,
      ackAlarm: ackRuntimeAlarm,
    }),
    [selectHmi, attached, screen],
  )

  const beginMove = (base: HmiDoc, node: HmiNode) => (x: number, y: number) => {
    const op = { op: "update_node", id: node.id, patch: { x, y } } as const
    edits.enqueue(base, {
      op,
      against: (latest) => {
        if (findNode(latest.root, node.id)?.type !== node.type) {
          throw new Error(`Element "${node.id}" changed. Review the retained move.`)
        }
        return op
      },
    })
  }
  const beginResize = (base: HmiDoc, node: HmiNode) => (w: number, h: number) => {
    const op = { op: "update_node", id: node.id, patch: { w, h } } as const
    edits.enqueue(base, {
      op,
      against: (latest) => {
        if (findNode(latest.root, node.id)?.type !== node.type) {
          throw new Error(`Element "${node.id}" changed. Review the retained resize.`)
        }
        return op
      },
    })
  }

  const regenerateScreen = async () => {
    if (generating) return
    if (
      !confirm(
        `Regenerate "${path}" from the project's POUs, iomap, and alarms? Current layout edits on this screen will be replaced.`,
      )
    ) {
      return
    }
    setGenerating(true)
    setCheckError(null)
    try {
      await generateHmi(path, { force: true, title: doc?.title, project })
      edits.discard()
      setSelected(null)
      setReloads((v) => v + 1)
    } catch (error) {
      setCheckError(`Regenerate failed: ${String(error)}`)
    } finally {
      setGenerating(false)
    }
  }

  useEffect(() => {
    let active = true
    void fetchProjectVariables(project)
      .then((r) => { if (active) setVariables([...new Set(r.variables.map((v) => v.name))]) })
      .catch(() => {})
    return () => { active = false }
  }, [project])

  const screenMutation = mutation?.path === path ? mutation : null
  useEffect(() => {
    let active = true
    void checkHmi(screen).then((result) => {
      if (!active) return
      setIssues(result)
      setCheckError(null)
    }).catch((error) => {
      if (!active) return
      setIssues([])
      setCheckError(`Screen validation unavailable: ${String(error)}`)
    })
    return () => { active = false }
  }, [screen, screenMutation, draft.saves])

  const errors = issues.filter((i) => i.severity === "error").length
  const warnings = issues.length - errors
  const selectedNode = doc && selected ? findNode(doc.root, selected) : null
  const hiddenFields = [...draft.fields.values()].some((field) =>
    mode !== "arrange" || field.nodeId !== selectedNode?.id)

  return (
    <main className="flex h-full min-h-0 min-w-0 flex-col">
      <PaneHeader title={doc?.title || path} meta={<>
        <span className="font-mono">{path}</span>
        {doc && <span>Level {doc.level}</span>}
        {issues.length > 0 && (
          <button
            type="button"
            onClick={() => setIssuesOpen((v) => !v)}
            title="Show screen validation issues"
            className={cn(
              "flex items-center gap-1 rounded px-1.5 py-0.5 hover:bg-accent",
              errors > 0 ? "text-destructive" : "text-warn",
            )}
          >
            <ShieldAlert className="size-4" />
            {errors > 0 ? `${errors} errors` : `${warnings} warnings`}
          </button>
        )}
      </>} actions={<div className="flex flex-wrap items-center gap-2">
        {mode === "arrange" && (
          <Button
            size="sm"
            variant="outline"
            disabled={generating || draft.saving}
            onClick={() => void regenerateScreen()}
            title="Synthesize an ISA-101 process flow overview from project POUs, iomap, and alarms"
          >
            <RefreshCw className={cn("size-3.5", generating && "animate-spin")} />
            Generate
          </Button>
        )}
        <a
          href={`/hmi/${encodeURIComponent(path)}`}
          target="_blank"
          rel="noopener noreferrer"
          title="Open standalone operator panel in a new tab"
          className="inline-flex h-8 items-center gap-1.5 rounded border border-border px-2.5 text-xs font-medium text-muted-foreground hover:bg-accent hover:text-foreground"
        >
          <ExternalLink className="size-3.5" />
          Panel
        </a>
        <ModeSwitch mode={mode} onChange={(next) => {
          onModeChange(next)
          setSelected(next === "arrange" ? draft.fields.values().next().value?.nodeId ?? null : null)
        }} />
      </div>} />
      {issuesOpen && issues.length > 0 && (
        <div className="max-h-36 overflow-auto border-b border-border bg-secondary/40 px-4 py-2 text-xs">
          <ul className="space-y-1">
            {issues.map((issue, idx) => (
              <li key={idx} className="flex items-center gap-2">
                <span className={issue.severity === "error" ? "font-medium text-destructive" : "font-medium text-warn"}>
                  {issue.severity}
                </span>
                {issue.node_id && (
                  <button
                    type="button"
                    onClick={() => {
                      if (mode !== "arrange") onModeChange("arrange")
                      setSelected(issue.node_id)
                    }}
                    className="rounded bg-card px-1.5 py-0.5 font-mono text-[11px] text-foreground underline-offset-2 hover:underline"
                  >
                    {issue.node_id}
                  </button>
                )}
                <span className="text-muted-foreground">{issue.message}</span>
              </li>
            ))}
          </ul>
        </div>
      )}
      {checkError && <div role="alert" className="border-b border-border px-4 py-2 text-xs text-destructive">{checkError}</div>}

      {draft.saving && <div role="status" className="px-4 py-2 text-xs">Saving layout…</div>}
      {(draft.error || hiddenFields) && (
        <div className="border-b border-border bg-background px-4 py-2 text-xs">
          {draft.error
            ? <p role="alert" className="text-destructive">{draft.error}</p>
            : <p>Unsubmitted property edits are kept with this screen.</p>}
          <details className="my-2">
            <summary>Retained draft</summary>
            <pre className="max-h-32 overflow-auto">{JSON.stringify({
              ops: draft.pending.map((edit) => edit.op),
              unsubmitted: [...draft.fields].map(([key, field]) => ({
                element: field.nodeId, property: JSON.parse(key)[2], text: field.text,
              })),
            }, null, 2)}</pre>
          </details>
          <div className="flex flex-wrap gap-2">
            {draft.error && <Button size="sm" variant="outline" onClick={() => {
              setReviewedVersion(undefined)
              reviewing.current = true
              setReloads((value) => value + 1)
            }}>Reload to review</Button>}
            {draft.error && doc && reviewedVersion && documentVersion(doc) === reviewedVersion && (
              <Button size="sm" onClick={() => {
                setReviewedVersion(undefined)
                edits.reapply(doc)
              }}>Apply retained edits</Button>
            )}
            <Button size="sm" variant="ghost" disabled={draft.saving} onClick={() => {
              reviewing.current = false
              setReviewedVersion(undefined)
              edits.discard()
            }}>Discard draft</Button>
          </div>
        </div>
      )}
      {mode === "arrange" && <HmiPalette doc={doc} edits={edits} saving={draft.saving} />}
      <div className="ia2-hmi-workarea min-h-0 flex-1">
        <div className="ia2-hmi-panes flex h-full min-h-0">
          <div className="min-h-0 min-w-0 flex-1">
            <HmiHostProvider value={host}>
              <HmiCanvas
                project={project}
                path={path}
                mode={mode}
                selected={selected}
                onSelect={setSelected}
                onDocLoaded={onDocLoaded}
                refreshToken={reloads + draft.saves}
                beginMove={beginMove}
                beginResize={beginResize}
              />
            </HmiHostProvider>
          </div>
          {doc && selectedNode && mode === "arrange" && (
            <HmiInspector
              key={`${selectedNode.id}:${selectedNode.type}`}
              base={doc}
              node={selectedNode}
              edits={edits}
              variables={variables}
              onClose={() => setSelected(null)}
            />
          )}
        </div>
      </div>
    </main>
  )
}

function ModeSwitch({
  mode,
  onChange,
}: {
  mode: CanvasMode
  onChange: (m: CanvasMode) => void
}) {
  const btn = (m: CanvasMode, icon: React.ReactNode, label: string) => (
    <Button
      size="sm"
      variant={mode === m ? "secondary" : "ghost"}
      aria-pressed={mode === m}
      type="button"
      onClick={() => onChange(m)}
      title={
        m === "operate"
          ? "Operate: actions are live; layout is locked"
          : "Arrange: drag elements (snap to grid); actions are inert"
      }
    >
      {icon}
      {label}
    </Button>
  )
  return (
    <div className="flex items-center gap-1 rounded-md border border-border p-0.5" role="group" aria-label="HMI mode">
      {btn("operate", <MousePointerClick className="size-3" />, "Operate")}
      {btn("arrange", <Hand className="size-3" />, "Arrange")}
    </div>
  )
}
