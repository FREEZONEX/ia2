import { FileCode2, Network, Table2, Play, Plus, RotateCcw, Save } from "@/components/ui/icons"
import { useCallback, useEffect, useRef, useState } from "react"

import { DiagnosticsBanner } from "@/components/editor/DiagnosticsBanner"
import { NewPouDialog } from "@/components/dialogs/NewPouDialog"
import { FBDEditor } from "@/components/editor/FBDEditor"
import { LDEditor } from "@/components/editor/LDEditor"
import { SFCEditor } from "@/components/editor/SFCEditor"
import type { SourceLink } from "@/components/editor/project-links"
import { useProgramCheck } from "@/components/editor/shared/useProgramCheck"
import { editorColumn } from "@/components/editor/iec61131-language"
import { STEditor } from "@/components/editor/STEditor"
import { Button } from "@/components/ui/button"
import { EmptyState } from "@/components/ui/empty-state"
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs"
import { PaneHeader } from "@/components/ui/pane-header"
import { cn } from "@/lib/utils"
import { usePouSpawnTick, useRuntime } from "@/state/runtime"
import { DatasheetView } from "./DatasheetView"
import { LocalRunAction } from "./LocalRunAction"
import { VariablesPanel } from "./VariablesPanel"

export function ProgramPane({ active = true }: { active?: boolean }) {
  const {
    project,
    currentPou,
    selectPou,
    openTasks,
    reveal,
    setReveal,
    source,
    setSource,
    isDirty,
    externalChange,
    loadExternalChange,
    saveCurrentPou,
    run,
    stop,
    tasks,
    saveTasks,
    clearError,
  } = useRuntime()

  const [pending, setPending] = useState<"save" | "run" | "stop" | "schedule" | null>(null)
  const pendingRef = useRef(false)
  const [actionError, setActionError] = useState<string | null>(null)
  const [problemsOpen, setProblemsOpen] = useState(false)
  const [tab, setTab] = useState("source")
  const currentPath = currentPou?.path ?? null
  const declaration = currentPou?.declarations[0]
  const { diagnostics, checkNotice } = useProgramCheck(
    currentPou && (declaration?.language ?? "st") === "st" ? source : null, "st", currentPou?.path,
  )
  const projectName = project?.name
  const position = reveal?.path === currentPath ? reveal : null
  useEffect(() => {
    if (position) setTab("source")
  }, [position])
  const openLink = useCallback((target: SourceLink) => {
    if (!projectName) return
    void selectPou(target.path, {
      version: target.version, project: projectName, refresh: target.refresh,
      position: { path: target.path, line: target.line, column: target.column },
    })
  }, [projectName, selectPou])
  const navigation = {
    project: projectName,
    onOpen: openLink,
    onFailure: setActionError,
    reveal: position,
  }
  useEffect(() => {
    setActionError(null)
    setProblemsOpen(false)
  }, [currentPath, projectName])
  const perform = useCallback(async (action: NonNullable<typeof pending>, operation: () => Promise<void>) => {
    if (pendingRef.current) return
    pendingRef.current = true
    setPending(action)
    setActionError(null)
    clearError()
    try {
      await operation()
    } catch (error) {
      setActionError(String(error))
    } finally {
      pendingRef.current = false
      setPending(null)
    }
  }, [clearError])

  // Imported library blocks (pous/lib/**) open read-only: the server
  // rejects writes there anyway (they're managed via /api/library), so
  // don't let edits accumulate that can only fail on Save.
  // Agent-generated content reveal: when an SSE-driven update lands in
  // the open editor, sweep an acid scan line down the editor area (all
  // four languages) — the ST editor additionally staggers its lines.
  const spawnTick = usePouSpawnTick()
  const [sweeping, setSweeping] = useState(false)
  useEffect(() => {
    if (spawnTick === 0) return
    setSweeping(true)
    const t = setTimeout(() => setSweeping(false), 900)
    return () => clearTimeout(t)
  }, [spawnTick])

  const isLibrary = currentPou?.path.startsWith("lib/") ?? false
  const libraryName = isLibrary ? currentPou!.path.split("/")[1] : null

  useEffect(() => {
    const save = (event: KeyboardEvent) => {
      if (!currentPou || !(event.metaKey || event.ctrlKey) || event.key.toLowerCase() !== "s") return
      event.preventDefault()
      if (!active || document.querySelector('[role="dialog"], [role="alertdialog"]')) return
      if ((event.target as Element | null)?.closest?.('[aria-label="Monitor"]')) return
      if (isDirty && !isLibrary) void perform("save", saveCurrentPou)
    }
    window.addEventListener("keydown", save, true)
    return () => window.removeEventListener("keydown", save, true)
  }, [active, currentPou, isDirty, isLibrary, perform, saveCurrentPou])

  if (!currentPou) {
    return (
      <main className="flex h-full min-h-0 min-w-0 flex-col bg-background">
        <PaneHeader title="Program" />
        <EmptyState
          icon={<FileCode2 />}
          title="Open a program"
          description="Select a POU in the project tree, or create a new ST, LD, FBD, or SFC program."
          actions={
            <NewPouDialog
              trigger={
                <Button size="sm">
                  <Plus />
                  New POU
                </Button>
              }
            />
          }
        />
      </main>
    )
  }

  const target = currentPou.declarations.find((declaration) => declaration.type === "program")
  const hasIO = project && (project.devices.length > 0 || project.iomap.mappings.length > 0)
  const needsSchedule = hasIO && target && (tasks.programs.length > 1 ||
    (tasks.programs.length === 1 && tasks.programs[0].program.toLowerCase() !== target.name.toLowerCase()))
  const diagram = declaration && ["ld", "fbd", "sfc"].includes(declaration.language)
  const declarationLabel = currentPou.declarations.length > 1
    ? `${currentPou.declarations.length} POUs`
    : declaration?.type === "function_block" ? "Function block"
      : declaration?.type === "function" ? "Function" : "Program"

  return (
    <main className="flex h-full min-h-0 min-w-0 flex-col bg-background">
      <PaneHeader
        title={<span title={currentPou.path}>{currentPou.path}</span>}
        meta={<>
          <span>{declarationLabel} · {declaration?.language.toUpperCase() ?? "ST"}</span>
          {isLibrary && <span>Library · Read only</span>}
          {isDirty && <span className="text-warn">Modified</span>}
          {diagnostics.length > 0 && (
            <button
              type="button"
              onClick={() => setProblemsOpen((v) => !v)}
              title="Toggle ST compiler problems drawer"
              className="rounded px-1.5 py-0.5 text-destructive hover:bg-destructive/10"
            >
              {diagnostics.length} {diagnostics.length === 1 ? "issue" : "issues"}
            </button>
          )}
          <ScheduleHint
            currentPou={currentPou}
            tasks={tasks}
            pending={pending === "schedule"}
            disabled={pending !== null}
            onSchedule={(programName) => perform("schedule", async () => {
              const taskName = tasks.tasks[0]?.name ?? "plc_task"
              const nextTasks = tasks.tasks.length === 0
                ? [{ name: taskName, interval_ms: 100, priority: 1 }]
                : tasks.tasks
              const taken = new Set(tasks.programs.map((program) => program.instance))
              let instance = `${programName}_inst`
              let suffix = 1
              while (taken.has(instance)) instance = `${programName}_inst_${suffix++}`
              await saveTasks({
                ...tasks,
                tasks: nextTasks,
                programs: [...tasks.programs, { instance, program: programName, task: taskName }],
              })
            })}
          />
        </>}
        actions={<>
          {!isLibrary && <>
            <Button
              variant="ghost" size="sm" disabled={!isDirty || pending !== null}
              onClick={() => setSource(currentPou.source)} title="Discard unsaved changes in this file"
            >
              <RotateCcw /> Revert
            </Button>
            <Button
              variant="outline" size="sm" disabled={!isDirty || pending !== null}
              onClick={() => void perform("save", saveCurrentPou)} title="Save (Cmd/Ctrl+S)"
              aria-busy={pending === "save"}
            >
              <Save /> {pending === "save" ? "Saving…" : "Save"}
            </Button>
          </>}
          <LocalRunAction
            placement="program" disabled={pending !== null} stopping={pending === "stop"}
            onStop={() => void perform("stop", stop)}
          >
            {needsSchedule ?
              <Button variant="outline" size="sm" disabled={pending !== null}
                title="I/O belongs to scheduled instances. Review the schedule before running the project."
                onClick={() => void openTasks()}>Review schedule</Button> :
            <Button
              variant="default" size="sm" disabled={!target || pending !== null}
              onClick={() => target && void perform("run", () => run(target.name, currentPou.path))}
              title={target
                ? `Save, compile and run PROGRAM ${target.name} from this file in isolation`
                : "No PROGRAM in this file. Use Tasks to run the project schedule."}
              aria-busy={pending === "run"}
            >
              <Play />
              <span className="max-w-48 truncate">{pending === "run" ? "Starting…" : target ? `Run ${target.name}` : "Run"}</span>
            </Button>}
          </LocalRunAction>
        </>}
      />
      {actionError && <div role="alert" className="border-b border-border bg-destructive/5 px-4 py-2 text-[13px] text-destructive">{actionError}</div>}
      {checkNotice}
      {externalChange && (
        <div role="alert" className="flex items-center gap-3 border-b border-warn/50 bg-warn/10 px-4 py-2 text-[13px] text-warn">
          <span className="min-w-0 flex-1">
            Changed on disk while you were editing — another writer saved a different version.
            Save and Run will ask before replacing it.
          </span>
          <Button variant="outline" size="sm" className="shrink-0" onClick={loadExternalChange}>
            Load disk version
          </Button>
        </div>
      )}
      {isLibrary ? <div className="min-h-0 flex-1"><DatasheetView
          key={`${projectName}/${currentPou.path}`}
          source={source} libraryName={libraryName ?? ""} pouPath={currentPou.path} {...navigation}
        /></div> : (
        <Tabs value={tab} onValueChange={setTab}>
          <TabsList aria-label="Program views">
            <TabsTrigger value="source">{diagram ? <Network /> : <FileCode2 />}{diagram ? "Diagram" : "Source"}</TabsTrigger>
            <TabsTrigger value="variables"><Table2 />Variables</TabsTrigger>
          </TabsList>
          <TabsContent value="source" forceMount className="flex flex-col">
            {!diagram && problemsOpen && diagnostics.length > 0 && (
              <DiagnosticsBanner
                diagnostics={diagnostics}
                formatLocation={(d) => `line ${d.start_line}:${editorColumn(source, d.start_line, d.start_column)}`}
                onJump={(d) =>
                  setReveal({
                    path: currentPou.path,
                    line: d.start_line,
                    column: d.start_column,
                  })
                }
              />
            )}
            <div className={cn("relative min-h-0 min-w-0 flex-1", sweeping && "pou-sweep")}>
              {declaration?.language === "ld" ? (
                <LDEditor key={currentPou.path} value={source} onChange={setSource} path={currentPou.path} reveal={position} />
              ) : declaration?.language === "fbd" ? (
                <FBDEditor key={currentPou.path} value={source} onChange={setSource} path={currentPou.path} reveal={position} />
              ) : declaration?.language === "sfc" ? (
                <SFCEditor key={currentPou.path} value={source} onChange={setSource} path={currentPou.path} reveal={position} />
              ) : (
                <STEditor
                  key={`${project?.name}/${currentPou.path}`}
                  pouPath={currentPou.path}
                  value={source}
                  onChange={setSource}
                  diagnostics={diagnostics}
                  spawnTick={spawnTick}
                  {...navigation}
                />
              )}
            </div>
          </TabsContent>
          <TabsContent value="variables"><VariablesPanel /></TabsContent>
        </Tabs>
      )}
    </main>
  )
}

import type { Pou } from "@/types/generated/Pou"
import type { Tasks } from "@/types/generated/Tasks"

/** Scheduling is separate from the isolated file Run action above. */
function ScheduleHint({ currentPou, tasks, onSchedule, pending, disabled }: {
  currentPou: Pou
  tasks: Tasks
  onSchedule: (programName: string) => Promise<void>
  pending: boolean
  disabled: boolean
}) {
  const programs = currentPou.declarations.filter((declaration) => declaration.type === "program")
  if (programs.length === 0) return null
  const scheduled = new Set(tasks.programs.map((program) => program.program))
  const unscheduled = programs.filter((program) => !scheduled.has(program.name))
  if (unscheduled.length === 0) return null
  const target = unscheduled[0]
  return (
    <Button
      type="button" variant="ghost" size="sm" disabled={disabled} aria-busy={pending}
      onClick={() => void onSchedule(target.name)}
      title={`Add PROGRAM ${target.name} to the project task schedule`}
    >
      <Plus /> {pending ? "Scheduling…" : "Add to task"}
    </Button>
  )
}
