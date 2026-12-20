import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
  type ReactNode,
} from "react"
import type { SaveDocument } from "@/lib/use-document-draft"
import type { AppEvent } from "@/types/generated/AppEvent"
import type { MutationEvent } from "@/types/generated/MutationEvent"
import type { FaultFrame } from "@/types/generated/FaultFrame"
import type { Device } from "@/types/generated/Device"
import type { Edge } from "@/types/generated/Edge"
import type { IoMap } from "@/types/generated/IoMap"
import type { MigrationResponse } from "@/types/generated/MigrationResponse"
import type { Pou } from "@/types/generated/Pou"
import type { PouLanguage } from "@/types/generated/PouLanguage"
import type { PouType } from "@/types/generated/PouType"
import type { ProjectListing } from "@/types/generated/ProjectListing"
import type { ProjectTree } from "@/types/generated/ProjectTree"
import type { RunningInfo as WireRunningInfo } from "@/types/generated/RunningInfo"
import type { Protocol } from "@/types/generated/Protocol"
import type { Tasks } from "@/types/generated/Tasks"
import { SnapshotStream } from "@/state/snapshot-stream"
import { agentActivityStore } from "@/state/agent-activity"
import { hmiLiveStore } from "@/state/hmi-live"
import { liveFeedStore } from "@/state/live-feed"
import { buildProjectFbDefs, setProjectFbs, type FbPin } from "@/lib/ld-fbs"
import { invalidationBus, Topic } from "@/state/invalidation"
import {
  attachEdge as apiAttachEdge,
  closeProject as apiCloseProject,
  currentProject,
  createDevice as apiCreateDevice,
  createDeviceFolder as apiCreateDeviceFolder,
  createEdge as apiCreateEdge,
  createEdgeFolder as apiCreateEdgeFolder,
  createPou as apiCreatePou,
  createPouFolder as apiCreatePouFolder,
  createProject as apiCreateProject,
  deleteDevice as apiDeleteDevice,
  deleteEdge as apiDeleteEdge,
  deletePou as apiDeletePou,
  detachEdge as apiDetachEdge,
  DocumentConflictError,
  documentVersion,
  eventsUrl,
  fetchAttachment,
  fetchDevice,
  fetchEdge,
  fetchIomap,
  fetchPou,
  fetchProject,
  fetchPouVariables,
  fetchProjects as apiFetchProjects,
  fetchRuntimeStatus,
  fetchTasks,
  migrateTasks as apiMigrateTasks,
  openProject as apiOpenProject,
  runProgram,
  savePou,
  stopProgram,
  updateDevice as apiUpdateDevice,
  updateEdge as apiUpdateEdge,
  updateIomap as apiUpdateIomap,
  updateTasks as apiUpdateTasks,
  withDocumentVersion,
} from "@/lib/api"

import { DraftContext, useDiscardChanges } from "@/lib/use-discard-changes"
import { useExternalChangePrompt } from "@/lib/use-external-change"

export type View = "app" | "device" | "iomap" | "edge" | "tasks" | "hmi"

/** Select the project before the next API request reads its routing header.
 * Creating and opening must both replace a previous window's selector. */
function selectWindowProject(name: string | null): void {
  if (typeof window === "undefined") return
  const url = new URL(window.location.href)
  if (name) url.searchParams.set("project", name)
  else url.searchParams.delete("project")
  window.history.replaceState(null, "", url.toString())
}

/**
 * Handle a single `Mutation` event from `/api/events`.
 *
 * Two outputs only — invalidate the matching cache topic, and (if
 * a new POU was created) auto-jump the editor onto it.
 *
 * Toasts used to live here but were removed once the agent takeover
 * overlay landed. The overlay is the canonical surface for
 * "something happened in the background." When no agent is active,
 * the only things firing mutations are the user's own clicks in the
 * IDE — toasting those was always redundant noise.
 *
 * Auto-jump policy (pou_created): jump to the new POU iff the
 * editor is currently empty OR clean. Never disturb a user with
 * unsaved work — they need to navigate manually in that case.
 */
/** Bumps every time an AGENT-driven change lands in the open editor
 * (SSE per-POU refresh, or the auto-jump to a freshly created POU).
 * The editors listen and play their "generated" reveal. Human typing
 * never routes through here. */
class PouSpawnStore {
  private tick = 0
  private listeners = new Set<() => void>()
  getTick = (): number => this.tick
  subscribe = (l: () => void): (() => void) => {
    this.listeners.add(l)
    return () => {
      this.listeners.delete(l)
    }
  }
  bump(): void {
    this.tick += 1
    this.listeners.forEach((l) => l())
  }
}
export const pouSpawnStore = new PouSpawnStore()
export function usePouSpawnTick(): number {
  return useSyncExternalStore(pouSpawnStore.subscribe, pouSpawnStore.getTick)
}

export function handleMutationEvent(
  event: MutationEvent,
  currentPouRef: React.MutableRefObject<Pou | null>,
  sourceRef: React.MutableRefObject<string>,
  selectPouRef: React.MutableRefObject<
    ((path: string) => Promise<void>) | null
  >,
  displayedProject: string | null,
  onProjectClosed: () => void,
): void {
  // Project-scoping: the SSE channel is single, but server tags every
  // mutation with its `project` so windows can filter. A window with
  // `?project=foo` ignores mutations from `?project=bar` so editing
  // one project doesn't auto-jump or invalidate state in the other.
  //
  // `event.project === ""` means a server still tagged something
  // without a name (defensive) — treat as universal and let it
  // through so we don't lose events from edge cases.
  const ours = currentProject() ?? displayedProject
  // A closed project no longer has a tree to fetch. Consume its explicit
  // lifecycle event before invalidation, and only clear the window that
  // actually displays it (including a window without a URL selector).
  if (event.detail.kind === "project_closed") {
    if (event.project && event.project === ours) onProjectClosed()
    return
  }
  if (ours && event.project && event.project !== ours) {
    return
  }

  // A connection event does not edit the saved edge document.
  if (event.detail.kind === "edge_attached" || event.detail.kind === "edge_detached") return

  // (1) Fan out cache invalidation. Any hook subscribed via
  // useInvalidate refetches its own slice.
  invalidationBus.emit(event.topic)

  // (1b) HMI mutations additionally carry the touched node ids — feed
  // the dedicated store so open canvases reload AND spawn-animate
  // exactly the elements this batch placed.
  if (event.detail.kind === "hmi_upserted") {
    hmiLiveStore.upserted(event.project, event.detail.path, event.detail.touched)
  } else if (event.detail.kind === "hmi_deleted") {
    hmiLiveStore.deleted(event.project, event.detail.path)
  }

  // (2) Auto-jump for newly-created POUs. Per-POU refetch on
  // updates is handled by the dedicated subscription effect in
  // RuntimeProvider (`Topic.pou(currentPou.path)`).
  if (event.detail.kind === "pou_created") {
    const cur = currentPouRef.current
    const dirty = !!cur && sourceRef.current !== cur.source
    if (!cur || !dirty) {
      void selectPouRef.current?.(event.detail.path)?.then(() => pouSpawnStore.bump())
    }
  }
}

/** The server's description of a run, in this module's shape. */
function runningFromWire(info: WireRunningInfo): RunningInfo {
  return info.kind === "isolated"
    ? { kind: "isolated", program: info.program, filePath: info.file_path }
    : { kind: "scheduled", programs: info.programs }
}

/** Which edge (if any) the IDE is currently attached to. When attached,
 * the SSE source switches from the local bridge to the edge's runtime
 * via the SSH-forwarded port. */
export type AttachedEdge = { name: string; project: string; localPort: number; id: string } | null

function releaseAttachment(edge: NonNullable<AttachedEdge>) {
  return apiDetachEdge(edge.name, edge.project, edge.id)
}

/** What the runtime is currently executing.
 *
 *  - `isolated`: ProgramPane "Run THIS POU" — one PROGRAM, compiled from
 *    a single source file, on a synthetic single-task schedule.
 *  - `scheduled`: TasksPane "Run project" — every PROGRAM instance bound
 *    in `tasks.toml`. We snapshot the list at run-time so the Monitor
 *    header stays accurate even if the user edits tasks.toml afterwards.
 *  - `remote`: attached to an edge runtime. We can't easily know the
 *    edge's running programs without calling its `/status` endpoint, so
 *    show the edge name and let the operator inspect there.
 *  - `null`: nothing running locally and not attached. */
export type RunningInfo =
  | { kind: "isolated"; program: string; filePath: string }
  | { kind: "scheduled"; programs: string[] }
  | { kind: "remote"; edge: string }
  | null

type SourcePosition = Pick<FaultFrame, "path" | "line" | "column" | "ld_location" | "fbd_location" | "sfc_location">
type PouTarget = { project: string; version: string; position: SourcePosition; refresh?: () => void }

type AppState = {
  // Project
  project: ProjectTree | null
  projectLoading: boolean
  availableProjects: ProjectListing[]
  projectListError: string | null

  // Center-pane focus
  view: View | null
  currentPou: Pou | null
  reveal: SourcePosition | null
  setReveal: (position: SourcePosition | null) => void
  source: string
  setSource: (s: string) => void
  isDirty: boolean
  /** The open program as it now stands on disk, when another writer changed
   *  it while this window held unsaved edits. Null otherwise. Save and Run
   *  ask before writing over it. */
  externalChange: Pou | null
  /** Replace the buffer with `externalChange`, discarding unsaved edits. */
  loadExternalChange: () => void
  confirmDiscard: () => Promise<boolean>
  /** Bumps on every project-tree refresh. Editors put it in their
   *  diagnostics-effect deps so importing/removing a library re-checks
   *  an already-open POU (its FB references may have just (un)resolved). */
  projectEpoch: number

  currentDevice: Device | null
  /** Selected HMI screen slug when view === "hmi". */
  currentHmi: string | null
  currentEdge: Edge | null
  iomap: IoMap
  tasks: Tasks

  /** Live attachment to an edge runtime (or null when running locally). */
  attached: AttachedEdge

  // Runtime. High-frequency feed state (last snapshot, SSE link) lives
  // in `state/live-feed.ts` — subscribe with useLastSnapshot() /
  // useConnected() instead of through this context, so snapshot ticks
  // don't re-render every context consumer.
  isRunning: boolean
  stoppedRevision: number
  /** Owner of the local runtime. Never derive it from the active project. */
  runningProject: string | null
  /** What the runtime is currently executing — see `RunningInfo`. */
  running: RunningInfo

  // Errors
  error: string | null
  /** Dismiss the current global error (used by the toast). */
  clearError: () => void

  // Project actions
  createProject: (name: string) => Promise<boolean>
  openProject: (path: string) => Promise<boolean>
  closeProject: () => Promise<void>
  refreshProjects: () => Promise<void>
  refreshProject: () => Promise<void>

  // Selection actions
  selectPou: (path: string, target?: PouTarget) => Promise<void>
  selectDevice: (name: string) => Promise<void>
  selectHmi: (path: string) => Promise<void>
  selectEdge: (name: string) => Promise<void>
  openIoMap: () => Promise<void>
  openTasks: () => Promise<void>

  // POU / Device mutations
  saveCurrentPou: () => Promise<void>
  /** Returns true on success; dialogs keep themselves open on false. */
  createPou: (path: string, type_: PouType, language?: PouLanguage) => Promise<boolean>
  deletePou: (path: string) => Promise<void>
  createDevice: (name: string, protocol: Protocol) => Promise<boolean>
  deleteDevice: (name: string) => Promise<void>
  createPouFolder: (path: string) => Promise<boolean>
  createDeviceFolder: (path: string) => Promise<boolean>
  createEdge: (name: string, host: string) => Promise<boolean>
  deleteEdge: (name: string) => Promise<void>
  saveEdge: SaveDocument<Edge>
  createEdgeFolder: (path: string) => Promise<boolean>

  /** Open an SSH tunnel to the edge's runtime port and switch the SSE
   * stream over to it. Updates `attached`. */
  attachEdge: (edge: Edge) => Promise<void>
  /** Close the SSH tunnel and switch back to the local bridge SSE. */
  detachEdge: () => Promise<void>

  saveTasks: SaveDocument<Tasks>
  /** One-shot migration: extract inline CONFIGURATION blocks from POUs
   * into tasks.toml, strip them from the POU source files. */
  migrateTasks: () => Promise<MigrationResponse>
  saveDevice: SaveDocument<Device>
  saveIomap: SaveDocument<IoMap>

  // Runtime actions. `run()` runs the project's tasks.toml schedule.
  // `run(program, file_path)` runs JUST that PROGRAM ad-hoc, compiling
  // only the named file's source so Monitor shows exactly the running
  // PROGRAM's variables. Tasks.toml on disk is never touched either way.
  run: (program?: string, file_path?: string) => Promise<void>
  stop: () => Promise<void>
}

const Ctx = createContext<AppState | null>(null)

// An edit and a completed GET can share a React batch. Event handlers need
// the last accepted buffer/base immediately, before React publishes the render.
function useEditorValue<T>(initial: T) {
  const [value, renderValue] = useState(initial)
  const current = useRef(initial)
  const setValue = useCallback((next: T) => {
    current.current = next
    renderValue(() => next)
  }, [])
  return [value, setValue, current] as const
}

export function RuntimeProvider({ children }: { children: ReactNode }) {
  const [project, setProject] = useState<ProjectTree | null>(null)
  const [projectLoading, setProjectLoading] = useState(true)
  const [availableProjects, setAvailableProjects] = useState<ProjectListing[]>(
    [],
  )

  const [projectListError, setProjectListError] = useState<string | null>(null)
  const listRequest = useRef(0)

  const [view, setView] = useState<View | null>(null)
  const [currentPou, setCurrentPou, currentPouRef] = useEditorValue<Pou | null>(null)
  const [reveal, setReveal] = useState<SourcePosition | null>(null)
  const [source, updateSource, sourceRef] = useEditorValue("")
  const setSource = useCallback((text: string) => {
    setReveal(null)
    updateSource(text)
  }, [updateSource])
  const { askExternalChange, externalChangeDialog } = useExternalChangePrompt()
  // What another writer left on disk while this buffer was dirty. Kept raw
  // and compared against the base on every render, so this window's own
  // save — whose echo can arrive before the PUT returns — stops counting
  // the moment the base catches up, without guessing who wrote it.
  const [externalDisk, setExternalDisk] = useState<Pou | null>(null)
  const externalChange =
    externalDisk && currentPou && externalDisk.path === currentPou.path && externalDisk.source !== currentPou.source
      ? externalDisk
      : null
  const externalChangeRef = useRef<Pou | null>(null)
  externalChangeRef.current = externalChange
  const pouSelectionRef = useRef(0)
  // Unified navigation token across POU / Device / Edge / HMI / IO Map / Tasks
  // so an earlier slow fetch can never jump the center pane over a newer click.
  const navSeqRef = useRef(0)
  const { confirmDiscard, discardDialog, reportDraft, form } =
    useDiscardChanges(!!currentPou && source !== currentPou.source, navSeqRef)
  // Serializes overlapping saveCurrentBuffer calls (e.g. rapid Cmd+S or Save+Run).
  const saveInFlightRef = useRef<Promise<"saved" | "cancelled" | "conflict"> | null>(null)
  const iomapRevisionRef = useRef(0)
  const tasksRevisionRef = useRef(0)
  // Keep the read covered from the initial GET (or create) through the
  // commit that installs the editor's live subscription. Coalesce any
  // intervening mutations of this particular file into one catch-up read.
  const openingPou = useRef<{ path: string; changed: boolean; unsubscribe: () => void } | null>(null)
  const finishOpeningPou = useCallback(() => {
    const opening = openingPou.current
    opening?.unsubscribe()
    openingPou.current = null
  }, [])
  const beginOpeningPou = useCallback((path: string) => {
    finishOpeningPou()
    const opening = {
      path,
      changed: false,
      unsubscribe: invalidationBus.subscribe(Topic.pou(path), () => { opening.changed = true }),
    }
    openingPou.current = opening
    return ++pouSelectionRef.current
  }, [finishOpeningPou])
  useEffect(() => () => {
    ++pouSelectionRef.current
    finishOpeningPou()
  }, [finishOpeningPou])
  const [projectEpoch, setProjectEpoch] = useState(0)
  const [currentDevice, setCurrentDevice] = useState<Device | null>(null)
  const [currentHmi, setCurrentHmi] = useState<string | null>(null)
  const [currentEdge, setCurrentEdge] = useState<Edge | null>(null)
  const [attached, setAttached] = useState<AttachedEdge>(null)
  const attachmentRevision = useRef(0)
  const [iomap, setIomap] = useState<IoMap>({ mappings: [] })
  const [tasks, setTasks] = useState<Tasks>({ tasks: [], programs: [] })

  const [isRunning, setIsRunning] = useState(false)
  // A first-scan fault can deliver both events in one React batch. In
  // that case isRunning stays false, but the final status is still new.
  const [stoppedRevision, setStoppedRevision] = useState(0)
  const [error, setError] = useState<string | null>(null)
  const clearError = useCallback(() => setError(null), [])
  const [runningProject, setRunningProject] = useState<string | null>(null)
  const [running, setRunning] = useState<RunningInfo>(null)

  const esRef = useRef<EventSource | null>(null)
  const [fullSnapshots, setFullSnapshots] = useState(false)
  const reconcileLocal = useRef<(() => void) | null>(null)

  const selectPouRef = useRef<((path: string) => Promise<void>) | null>(null)
  const displayedProjectRef = useRef<string | null>(null)
  useLayoutEffect(() => {
    const name = project?.name ?? null
    if (displayedProjectRef.current === name) return
    displayedProjectRef.current = name
    liveFeedStore.setSnapshot(null)
    if (name) reconcileLocal.current?.()
  }, [project])

  const clearEditorState = useCallback(() => {
    ++tasksRevisionRef.current
    ++iomapRevisionRef.current
    ++pouSelectionRef.current
    ++navSeqRef.current
    finishOpeningPou()
    setCurrentPou(null)
    setCurrentDevice(null)
    setCurrentEdge(null)
    setCurrentHmi(null)
    setView(null)
    setSource("")
    setIomap({ mappings: [] })
    setTasks({ tasks: [], programs: [] })
  }, [finishOpeningPou])

  const windowRevision = useRef(0)
  const refreshProjectInFlight = useRef<{ project: string; promise: Promise<void> } | null>(null)
  const clearProjectState = useCallback((next: string | null = null) => {
    ++windowRevision.current
    ++attachmentRevision.current
    refreshProjectInFlight.current = null
    selectWindowProject(next)
    clearEditorState()
    displayedProjectRef.current = null
    setProject(null)
    setAttached(null)
    setIsRunning(false)
    setRunning(null)
    setRunningProject(null)
    liveFeedStore.setSnapshot(null)
  }, [clearEditorState])

  // Register the project's own FUNCTION_BLOCKs (e.g. the imported
  // process-control library) so the graphical FBD / LD editors offer
  // them in the block palette alongside the builtins, with pins from
  // each FB's VAR_INPUT / VAR_OUTPUT. Re-runs whenever the POU set
  // changes (import/create/delete a block).
  const fbSignature = project?.pous
    .flatMap((p) =>
      p.declarations
        .filter((d) => d.type === "function_block")
        .map((d) => `${p.path}:${d.name}`),
    )
    .sort()
    .join(",")
  useEffect(() => {
    let cancelled = false
    const tree = project
    if (!tree) {
      setProjectFbs([])
      return
    }
    // One file → its FB declarations; pins come from the file's
    // input/output vars (library convention is one FB per file, so the
    // mapping is exact). Fetch each FB file's variables once.
    const fbFiles = tree.pous.filter((p) =>
      p.declarations.some((d) => d.type === "function_block"),
    )
    ;(async () => {
      const pinsByType = new Map<string, FbPin[]>()
      const pathByType = new Map<string, string>()
      await Promise.all(
        fbFiles.map(async (p) => {
          try {
            const vars = await fetchPouVariables(p.path)
            const pins: FbPin[] = vars
              .filter((v) => v.direction === "input" || v.direction === "output")
              .map((v) => ({
                pin: v.name,
                direction: v.direction === "output" ? "output" : "input",
                type: v.type_name,
                doc: `${v.direction} ${v.type_name}`,
              }))
            for (const d of p.declarations.filter(
              (d) => d.type === "function_block",
            )) {
              pinsByType.set(d.name, pins)
              pathByType.set(d.name, p.path)
            }
          } catch {
            // Leave this FB pinless rather than dropping it — it can
            // still be placed; pins fill in once it parses.
          }
        }),
      )
      if (cancelled) return
      const defs = buildProjectFbDefs(
        [...pinsByType.keys()].map((type) => ({
          type,
          path: pathByType.get(type),
        })),
        (type) => pinsByType.get(type) ?? [],
      )
      setProjectFbs(defs)
    })()
    return () => {
      cancelled = true
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [fbSignature, project?.name])

  // ---------------- Bootstrap ----------------

  const refreshProjects = useCallback(async () => {
    const request = ++listRequest.current
    try {
      const listings = await apiFetchProjects()
      if (request !== listRequest.current) return
      setAvailableProjects(listings)
      setProjectListError(null)
    } catch (e) {
      if (request === listRequest.current) setProjectListError(String(e))
    }
  }, [])

  const refreshProject = useCallback(async () => {
    // Only a window already displaying a project may refresh its tree.
    // A picker must not adopt the server's active-project fallback.
    const targetProject = displayedProjectRef.current
    if (!targetProject) return
    if (
      refreshProjectInFlight.current &&
      refreshProjectInFlight.current.project === targetProject
    ) {
      return refreshProjectInFlight.current.promise
    }
    let p: Promise<void> | undefined
    p = (async () => {
      try {
        const tree = await fetchProject(targetProject)
        // A close and reopen can select a new copy with the same name.
        if (refreshProjectInFlight.current?.promise !== p || targetProject !== displayedProjectRef.current) return
        if (!tree) {
          clearProjectState()
          await refreshProjects()
          return
        }
        setProject(tree)
        setProjectEpoch((e) => e + 1)
        const cur = currentPouRef.current
        if (cur && !tree.pous.some((pou) => pou.path === cur.path)) {
          setCurrentPou(null)
          setSource("")
        }
      } catch (e) {
        if (refreshProjectInFlight.current?.promise === p) setError(String(e))
      } finally {
        if (refreshProjectInFlight.current?.promise === p) {
          refreshProjectInFlight.current = null
        }
      }
    })()
    refreshProjectInFlight.current = { project: targetProject, promise: p }
    return p
  }, [clearProjectState, refreshProjects])

  // Initial fetch.
  useEffect(() => {
    let cancelled = false
    ;(async () => {
      let loadedProject = false
      try {
        const tree = await fetchProject()
        if (cancelled) return
        loadedProject = true
        // Pin a window opened at / before another client can change the
        // server's active-project fallback for subsequent requests.
        if (tree && !currentProject()) selectWindowProject(tree.name)
        setProject(tree)
        if (!tree) {
          if (currentProject()) selectWindowProject(null)
          await refreshProjects()
        }
      } catch (e) {
        if (cancelled) return
        if (!loadedProject) setProjectListError(String(e))
        setError(String(e))
      } finally {
        if (!cancelled) setProjectLoading(false)
      }
    })()
    return () => { cancelled = true }
  }, [refreshProjects])

  // Auto-select the first POU when a project loads and nothing is open yet.
  useEffect(() => {
    if (!project || view !== null || openingPou.current) return
    if (project.pous.length === 0) return
    void selectPou(project.pous[0].path)
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [project])

  // Nested tree values have no per-file version. Always fetch the full
  // documents before a client can use them as replacement-write bases.
  useEffect(() => {
    if (!project) return
    let cancelled = false
    const mapRev = ++iomapRevisionRef.current
    const taskRev = ++tasksRevisionRef.current
    void Promise.all([fetchIomap(), fetchTasks()]).then(([map, schedule]) => {
      if (cancelled) return
      if (mapRev === iomapRevisionRef.current) setIomap(map)
      if (taskRev === tasksRevisionRef.current) setTasks(schedule)
    }).catch((e) => { if (!cancelled) setError(String(e)) })
    return () => { cancelled = true }
  }, [project])

  const onMutation = useCallback((event: MutationEvent) => {
    // The server can send project_opened before POST /projects/open
    // returns. Auto-selecting a POU here would cancel the user's navigation.
    if (!displayedProjectRef.current) {
      if (event.topic === Topic.PROJECT_META) void refreshProjects()
      return
    }
    handleMutationEvent(event, currentPouRef, sourceRef, selectPouRef, displayedProjectRef.current, () => {
      clearProjectState()
      void refreshProjects()
    })
  }, [clearProjectState, refreshProjects])

  // A local reconnect can miss the detach notification. Do not follow a
  // replacement, even if the OS has already reused the listening port.
  const checkAttachment = useCallback(() => {
    if (!attached) return
    void fetchAttachment(attached.name, attached.project).then(status => {
      if (!status.attached || status.local_port !== attached.localPort || status.attachment_id !== attached.id) {
        setAttached(current => current === attached ? null : current)
      }
    }).catch(() => { /* network loss alone cannot establish detachment */ })
  }, [attached])

  // ---------------- SSE source ----------------
  //
  // Two modes:
  //  (a) Local — subscribe to /api/events, which carries AppEvent JSON.
  //  (b) Attached to an edge — subscribe to the SSH-forwarded edge runtime
  //      at http://127.0.0.1:<localPort>/events, which streams bare
  //      VarSnapshot JSON. Wait for a real sample before showing a run.
  //
  // The effect tears down and rebuilds the EventSource whenever the
  // attachment state changes, so existing MonitorPane / VariablesPanel
  // consumers of `lastSnapshot` keep working without knowing about edges.

  useEffect(() => {
    const url = attached
      ? `http://127.0.0.1:${attached.localPort}/events`
      : eventsUrl()
    const frames = new SnapshotStream()
    const es = new EventSource(fullSnapshots ? url : url + "?delta=true")
    esRef.current = es
    // A stream can outlive several runs. Its identity alone cannot reject
    // a status response sampled before a stop or a newer started event.
    let runGeneration = 0
    let openedOnce = false
    let receivedRemote = false
    // Mount, attach/detach, external starts and SSE reconnections all use
    // the same revision guard. A late GET cannot undo a newer stop.
    let retry: ReturnType<typeof setTimeout> | undefined
    const reconcile = () => {
      clearTimeout(retry)
      const generation = ++runGeneration
      const feed = liveFeedStore.getGeneration()
      void fetchRuntimeStatus().then((status) => {
        if (esRef.current !== es || generation !== runGeneration) return
        setIsRunning(!!status.running)
        setRunningProject(status.running ? status.running_project ?? null : null)
        setRunning(status.running && status.running_info ? runningFromWire(status.running_info) : null)
        liveFeedStore.setScanPeriodMs(status.scan_period_ms, feed)
        if (!status.running || (status.running_project && status.running_project !== displayedProjectRef.current)) {
          liveFeedStore.setSnapshot(null)
        }
      }).catch(() => {
        // A healthy event stream can outlive a transient status failure.
        if (esRef.current !== es || generation !== runGeneration) return
        retry = setTimeout(() => {
          if (esRef.current === es && generation === runGeneration) reconcile()
        }, 1500)
      })
    }
    if (!attached) {
      reconcileLocal.current = reconcile
      reconcile()
    }
    es.onopen = () => {
      if (esRef.current !== es) return
      frames.reset()
      liveFeedStore.setConnected(true)
      if (attached) {
        checkAttachment()
      } else {
        // A start can land in the gap between the initial GET and SSE open.
        reconcile()
      }
      if (!attached && openedOnce && !displayedProjectRef.current) void refreshProjects()
      if (!attached && openedOnce && displayedProjectRef.current) {
        void refreshProjectRef.current()
        const ioRev = ++iomapRevisionRef.current
        void fetchIomap()
          .then((m) => { if (ioRev === iomapRevisionRef.current) setIomap(m) })
          .catch(() => {})
        const taskRev = ++tasksRevisionRef.current
        void fetchTasks()
          .then((t) => { if (taskRev === tasksRevisionRef.current) setTasks(t) })
          .catch(() => {})
      }
      openedOnce = true
    }
    es.onerror = () => {
      if (esRef.current !== es) return
      ++runGeneration
      setRunningProject(null)
      liveFeedStore.setConnected(false)
      if (attached) {
        receivedRemote = false
        liveFeedStore.setSnapshot(null)
        setIsRunning(false)
        setRunning(null)
        checkAttachment()
      } else {
        agentActivityStore.clear()
      }
    }
    es.onmessage = (msg) => {
      if (esRef.current !== es) return
      try {
        if (attached) {
          const sample = frames.read(JSON.parse(msg.data))
          if (!receivedRemote) {
            receivedRemote = true
            setIsRunning(true)
            setRunningProject(null)
            setRunning({ kind: "remote", edge: attached.name })
            setError(null)
          }
          liveFeedStore.setSnapshot(sample)
        } else {
          const ev = JSON.parse(msg.data) as AppEvent & { project?: string }
          switch (ev.type) {
            case "snapshot":
            case "snapshot_delta": {
              // Track the connection even while another project is open.
              // Only the matching project may publish to the UI.
              const snapshot = frames.read(ev.data, ev.project)
              if (!ev.project || ev.project === displayedProjectRef.current) {
                liveFeedStore.setSnapshot(snapshot)
              }
              break
            }
            case "started": {
              setIsRunning(true)
              setRunningProject(null)
              setRunning(null)
              liveFeedStore.setSnapshot(null)
              setError(null)
              reconcile()
              break
            }
            case "stopped":
              ++runGeneration
              setStoppedRevision(n => n + 1)
              setIsRunning(false)
              setRunningProject(null)
              setRunning(null)
              liveFeedStore.setSnapshot(null)
              break
            case "error":
              setError(ev.data)
              break
            case "mutation":
              onMutation(ev.data)
              break
            case "agent_activity":
              agentActivityStore.ingest({
                active: ev.data.active,
                command: ev.data.command,
                session: ev.data.session,
                session_label: ev.data.session_label,
              })
              break
          }
        }
      } catch {
        // A proxy may have removed an event without closing the socket.
        // Invalidate pending actions and reconnect in full-frame mode.
        frames.reset()
        liveFeedStore.setSnapshot(null)
        if (!fullSnapshots) {
          es.close()
          liveFeedStore.setConnected(false)
          setFullSnapshots(true)
        }
      }
    }
    return () => {
      clearTimeout(retry)
      es.close()
      reconcileLocal.current = null
      esRef.current = null
      liveFeedStore.setConnected(false)
      liveFeedStore.setSnapshot(null)
    }
  }, [attached, onMutation, checkAttachment, fullSnapshots, refreshProjects])

  // Secondary local /api/events subscription ONLY while attached to a remote
  // edge (when the primary stream above is repointed at the edge runtime).
  // In local mode the primary stream already carries `agent_activity`, so we
  // avoid opening a duplicate EventSource and double-parsing 10 Hz snapshots.
  useEffect(() => {
    if (!attached) return
    const es = new EventSource(eventsUrl() + "?delta=true")
    es.onopen = checkAttachment
    es.onmessage = (msg) => {
      try {
        const ev = JSON.parse(msg.data) as AppEvent
        if (ev.type === "mutation") {
          onMutation(ev.data)
          const detail = ev.data.detail
          if (ev.data.project === attached.project && "name" in detail && detail.name === attached.name
              && detail.kind.startsWith("edge_")) checkAttachment()
        } else if (ev.type === "agent_activity") {
          agentActivityStore.ingest({
            active: ev.data.active,
            command: ev.data.command,
            session: ev.data.session,
            session_label: ev.data.session_label,
          })
        }
      } catch {
        /* ignore malformed frames */
      }
    }
    return () => es.close()
  }, [attached, checkAttachment, onMutation])

  // ---------------- Invalidation bus subscriptions ----------------
  //
  // The SSE message handler emits to `invalidationBus` on every
  // server-side `Mutation` event. Here we wire each topic to the
  // matching refetch in this provider. Effects run once (mount) and
  // rely on stable refs for the actual fetchers so we don't
  // re-subscribe on every state update.

  const refreshProjectRef = useRef<() => Promise<void>>(() => Promise.resolve())
  useEffect(() => {
    refreshProjectRef.current = refreshProject
  }, [refreshProject])

  useEffect(() => {
    const subs = [
      invalidationBus.subscribe(Topic.PROJECT, () => {
        void refreshProjectRef.current()
      }),
      invalidationBus.subscribe(Topic.PROJECT_META, () => {
        // Re-load both the open project state AND the available list
        // (a project_created event from another client should show
        // up in the picker).
        void refreshProjectRef.current()
        void refreshProjects()
      }),
      invalidationBus.subscribe(Topic.IOMAP, () => {
        const rev = ++iomapRevisionRef.current
        void fetchIomap()
          .then((m) => { if (rev === iomapRevisionRef.current) setIomap(m) })
          .catch(() => {})
      }),
      invalidationBus.subscribe(Topic.TASKS, () => {
        const rev = ++tasksRevisionRef.current
        void fetchTasks()
          .then((t) => { if (rev === tasksRevisionRef.current) setTasks(t) })
          .catch(() => {})
      }),
      invalidationBus.subscribe(Topic.DEVICES, () => {
        // Devices show up in the project tree; refresh that. Per-
        // device editor refetches via the device:<name> topic.
        void refreshProjectRef.current()
      }),
      invalidationBus.subscribe(Topic.EDGES, () => {
        void refreshProjectRef.current()
      }),
    ]
    return () => {
      subs.forEach((u) => u())
    }
  }, [refreshProjects])

  // Each subscription owns its reads, also when two projects have the
  // same POU path. Only the newest request can update the base or conflict.
  useLayoutEffect(() => {
    const path = currentPou?.path
    setExternalDisk(null)
    if (!path) return
    const projectSelector = currentProject()
    const isOpen = () => currentPouRef.current?.path === path && currentProject() === projectSelector
    let revision = 0
    const reload = async () => {
      if (!isOpen()) return
      const request = ++revision
      try {
        const fresh = await fetchPou(path)
        const cur = currentPouRef.current
        if (request !== revision || !cur || !isOpen()) return
        if (fresh.source === cur.source) {
          if (sourceRef.current === cur.source) setCurrentPou(fresh)
          setExternalDisk(null)
        } else if (sourceRef.current === fresh.source) {
          // Our save can echo before the PUT reply.
          setCurrentPou(fresh)
          setExternalDisk(null)
        } else if (sourceRef.current !== cur.source) {
          setExternalDisk(fresh)
        } else {
          setCurrentPou(fresh)
          setSource(fresh.source)
          setExternalDisk(null)
          pouSpawnStore.bump()
        }
      } catch (error) {
        if (request === revision && isOpen()) setError(String(error))
      }
    }
    const unsubscribe = invalidationBus.subscribe(Topic.pou(path), reload)
    const opening = openingPou.current
    if (opening?.path === path) {
      finishOpeningPou()
      if (opening.changed) void reload()
    }
    return () => {
      ++revision
      unsubscribe()
    }
  }, [currentPou?.path, project?.name, finishOpeningPou])

  // Clean buffer + recorded change = the user reverted (or typed their way
  // back to the base). There is nothing left to protect, and leaving the
  // stale base on screen would present the other writer's version as if it
  // did not exist.
  useEffect(() => {
    if (!externalChange || !currentPou || source !== currentPou.source) return
    setCurrentPou(externalChange)
    setSource(externalChange.source)
    setExternalDisk(null)
  }, [externalChange, currentPou, source])

  const loadExternalChange = useCallback(() => {
    const ext = externalChangeRef.current
    if (!ext) return
    setCurrentPou(ext)
    setSource(ext.source)
    setExternalDisk(null)
    pouSpawnStore.bump()
  }, [])

  /** Before writing the buffer: settle a recorded external change. Returns
   *  false when nothing should be written. Loading the disk version never
   *  continues into the caller's write or run — the user sees it first. */
  const settleExternalChange = useCallback(async (): Promise<Pou | null | false> => {
    const ext = externalChangeRef.current
    if (!ext) return null
    const choice = await askExternalChange(ext.path)
    if (choice === "overwrite") return ext
    if (choice === "load") loadExternalChange()
    return false
  }, [askExternalChange, loadExternalChange])

  // Per-device / per-edge live-reload, mirroring the per-POU pattern
  // above: while an editor pane is open on it, an agent-side `cs device
  // set` / `cs set edges/…` refreshes the pane through the `device:<name>`
  // / `edge:<name>` mutation topics the server already emits. Without
  // this the pane kept showing the select-time snapshot.
  useEffect(() => {
    const name = currentDevice?.name
    if (!name) return
    let rev = 0
    const unsub = invalidationBus.subscribe(Topic.device(name), () => {
      const req = ++rev
      void fetchDevice(name)
        .then((fresh) => {
          if (req === rev) setCurrentDevice((cur) => (cur?.name === name ? fresh : cur))
        })
        .catch(() => {})
    })
    return () => {
      ++rev
      unsub()
    }
  }, [currentDevice?.name, project?.name])

  useEffect(() => {
    const name = currentEdge?.name
    if (!name) return
    let rev = 0
    const unsub = invalidationBus.subscribe(Topic.edge(name), () => {
      const req = ++rev
      void fetchEdge(name)
        .then((fresh) => {
          if (req === rev) setCurrentEdge((cur) => (cur?.name === name ? fresh : cur))
        })
        .catch(() => {})
    })
    return () => {
      ++rev
      unsub()
    }
  }, [currentEdge?.name, project?.name])

  // ---------------- Project actions ----------------

  const createProject = useCallback(async (name: string): Promise<boolean> => {
    if (!await confirmDiscard()) return false
    const navSeq = ++navSeqRef.current
    setError(null)
    try {
      const info = await apiCreateProject(name)
      const tree = await fetchProject(info.name)
      if (!tree) throw new Error("Project closed before it could be opened.")
      if (navSeq !== navSeqRef.current) return false
      // Switch the transport, project header and rendered tree together.
      if (attached) void releaseAttachment(attached).catch(() => {})
      clearProjectState(info.name)
      setProject(tree)
      return true
    } catch (e) {
      setError(String(e))
      return false
    }
  }, [confirmDiscard, clearProjectState, attached])

  const openProject = useCallback(async (path: string): Promise<boolean> => {
    if (!await confirmDiscard()) return false
    const navSeq = ++navSeqRef.current
    setError(null)
    try {
      const info = await apiOpenProject(path)
      const tree = await fetchProject(info.name)
      if (!tree) throw new Error("Project closed before it could be opened.")
      if (navSeq !== navSeqRef.current) return false
      // Switch the transport, project header and rendered tree together.
      if (attached) void releaseAttachment(attached).catch(() => {})
      clearProjectState(info.name)
      setProject(tree)
      return true
    } catch (e) {
      setError(String(e))
      return false
    }
  }, [confirmDiscard, clearProjectState, attached])

  const closeProject = useCallback(async () => {
    if (!await confirmDiscard()) return
    setError(null)
    try {
      const revision = windowRevision.current
      await apiCloseProject()
      // A close event may have arrived and the user opened a second copy.
      if (revision !== windowRevision.current) return
      clearProjectState()
      await refreshProjects()
    } catch (e) {
      setError(String(e))
    }
  }, [clearProjectState, confirmDiscard, refreshProjects])

  // ---------------- POU / Device actions ----------------

  const selectPou = useCallback(async (path: string, target?: PouTarget) => {
    const same = currentPouRef.current?.path === path
    if (same && form.current && !await confirmDiscard("form")) return
    if (same && !target) {
      ++navSeqRef.current
      if (openingPou.current && openingPou.current.path !== path) {
        ++pouSelectionRef.current
        finishOpeningPou()
      }
      setView("app")
      return
    }
    if (same && sourceRef.current !== currentPouRef.current?.source) {
      setError("Save or revert your edits before following a saved source location.")
      return
    }
    if (!same && !await confirmDiscard()) return
    const navSeq = ++navSeqRef.current
    const selection = beginOpeningPou(path)
    const previous = sourceRef.current
    setError(null)
    try {
      const pou = target ? await fetchPou(path, target.project) : await fetchPou(path)
      if (selection !== pouSelectionRef.current) return
      if (navSeq !== navSeqRef.current || (target && target.project !== displayedProjectRef.current)) {
        finishOpeningPou()
        return
      }
      if (previous !== sourceRef.current && currentPouRef.current?.source !== sourceRef.current) {
        throw new Error("Navigation cancelled because you edited the current source while loading.")
      }
      if (target && (target.position.path !== path || documentVersion(pou) !== target.version || openingPou.current?.changed)) {
        target.refresh?.()
        throw new Error(target.refresh
          ? "The target changed on disk. Go to the definition again to use its latest location."
          : "The source changed since this run. The fault location belongs to an older version.")
      }
      // The open file already has a live subscription. Its effect won't
      // remount just because the user followed a link to the same path.
      if (same) finishOpeningPou()
      setCurrentPou(pou)
      setSource(pou.source)
      setView("app")
      setReveal(target?.position ?? null)
    } catch (e) {
      if (selection === pouSelectionRef.current) {
        finishOpeningPou()
        if (navSeq === navSeqRef.current) setError(String(e))
      }
    }
  }, [confirmDiscard, beginOpeningPou, finishOpeningPou, setSource, form])

  // Mirror selectPou into the ref so the SSE Mutation handler (which
  // lives outside React's render scope) can call the latest version.
  useEffect(() => {
    selectPouRef.current = (path) => form.current ? Promise.resolve() : selectPou(path)
  }, [selectPou, form])

  const selectDevice = useCallback(async (name: string) => {
    if (view === "device" && currentDevice?.name === name) { ++navSeqRef.current; return }
    if (form.current && !await confirmDiscard("form")) return
    const navSeq = ++navSeqRef.current
    setError(null)
    try {
      const device = await fetchDevice(name)
      if (navSeq !== navSeqRef.current) return
      setCurrentDevice(device)
      setView("device")
    } catch (e) {
      if (navSeq === navSeqRef.current) setError(String(e))
    }
  }, [confirmDiscard, form, view, currentDevice?.name])

  const selectHmi = useCallback(async (path: string) => {
    if (form.current && !await confirmDiscard("form")) return
    ++navSeqRef.current
    setError(null)
    setCurrentHmi(path)
    setView("hmi")
  }, [confirmDiscard, form])

  const selectEdge = useCallback(async (name: string) => {
    if (view === "edge" && currentEdge?.name === name) { ++navSeqRef.current; return }
    if (form.current && !await confirmDiscard("form")) return
    const navSeq = ++navSeqRef.current
    setError(null)
    try {
      const edge = await fetchEdge(name)
      if (navSeq !== navSeqRef.current) return
      setCurrentEdge(edge)
      setView("edge")
    } catch (e) {
      if (navSeq === navSeqRef.current) setError(String(e))
    }
  }, [confirmDiscard, form, view, currentEdge?.name])

  const openIoMap = useCallback(async () => {
    if (view === "iomap") { ++navSeqRef.current; return }
    if (form.current && !await confirmDiscard("form")) return
    const navSeq = ++navSeqRef.current
    setError(null)
    try {
      const rev = ++iomapRevisionRef.current
      const m = await fetchIomap()
      if (rev === iomapRevisionRef.current) setIomap(m)
      if (navSeq !== navSeqRef.current) return
      setView("iomap")
    } catch (e) {
      if (navSeq === navSeqRef.current) setError(String(e))
    }
  }, [confirmDiscard, form, view])

  const openTasks = useCallback(async () => {
    if (view === "tasks") { ++navSeqRef.current; return }
    if (form.current && !await confirmDiscard("form")) return
    ++navSeqRef.current
    setError(null)
    setView("tasks")
  }, [confirmDiscard, form, view])

  // A mutation GET can deliver another client's edit before our PUT returns.
  // Publish the acknowledgement only if the displayed snapshot is unchanged.
  // Always return our own version to the caller for any edits still in flight.
  const saveDevice = useCallback(
    async (device: Device) => {
      setError(null)
      try {
        const owner = currentProject()
        const saved = await apiUpdateDevice(device.name, device)
        if (owner !== currentProject() || owner !== displayedProjectRef.current) return
        const written = withDocumentVersion(device, saved)
        setCurrentDevice((cur) => cur === currentDevice && cur?.name === device.name ? written : cur)
        await refreshProject()
        return written
      } catch (e) {
        setError(String(e))
        throw e
      }
    },
    [currentDevice, refreshProject],
  )

  const saveIomap = useCallback(
    async (next: IoMap) => {
      setError(null)
      try {
        const owner = currentProject()
        const rev = iomapRevisionRef.current
        const saved = await apiUpdateIomap(next)
        if (owner !== currentProject() || owner !== displayedProjectRef.current) return
        if (rev === iomapRevisionRef.current) ++iomapRevisionRef.current
        const written = withDocumentVersion(next, saved)
        setIomap((cur) => cur === iomap ? written : cur)
        await refreshProject()
        return written
      } catch (e) {
        setError(String(e))
        throw e
      }
    },
    [iomap, refreshProject],
  )

  const saveTasks = useCallback(
    async (next: Tasks) => {
      setError(null)
      try {
        const owner = currentProject()
        const rev = tasksRevisionRef.current
        const saved = await apiUpdateTasks(next)
        if (owner !== currentProject() || owner !== displayedProjectRef.current) return
        if (rev === tasksRevisionRef.current) ++tasksRevisionRef.current
        const written = withDocumentVersion(next, saved)
        setTasks((cur) => cur === tasks ? written : cur)
        await refreshProject()
        return written
      } catch (e) {
        setError(String(e))
        throw e
      }
    },
    [tasks, refreshProject],
  )

  const migrateTasks = useCallback(async (): Promise<MigrationResponse> => {
    setError(null)
    try {
      const report = await apiMigrateTasks()
      await refreshProject()
      return report
    } catch (e) {
      setError(String(e))
      return {
        migrated: false,
        tasks_count: 0,
        programs_count: 0,
        pous_modified: [],
      }
    }
  }, [refreshProject])

  // Save and Run acknowledge the same version. A mutation received while
  // the PUT is in flight can describe a later write, so its conflict must
  // survive this response. Only clear the version approved before saving,
  // or an echo whose contents are exactly what this request wrote.
  const saveCurrentBuffer = useCallback(async (): Promise<"saved" | "cancelled" | "conflict"> => {
    if (saveInFlightRef.current) return saveInFlightRef.current
    const job = (async (): Promise<"saved" | "cancelled" | "conflict"> => {
      const pou = currentPouRef.current
      if (!pou) return "cancelled"
      const approvedExternal = await settleExternalChange()
      if (approvedExternal === false) return "cancelled"
      const textToSave = sourceRef.current
      let saved
      try {
        saved = await savePou(pou.path, textToSave, approvedExternal ?? pou)
      } catch (error) {
        if (error instanceof DocumentConflictError) {
          // Catch changes whose SSE event was delayed or lost, without replacing
          // the user's buffer or retrying the write against a newer version.
          const fresh = await fetchPou(pou.path).catch(() => null)
          if (fresh && currentPouRef.current?.path === pou.path) setExternalDisk(fresh)
        }
        throw error
      }
      const latestExternal = externalChangeRef.current
      if (currentPouRef.current?.path === pou.path) {
        setCurrentPou(withDocumentVersion({ ...pou, source: textToSave }, saved))
      }
      setExternalDisk((disk) => disk === approvedExternal || disk?.source === textToSave ? null : disk)
      return latestExternal && latestExternal !== approvedExternal && latestExternal.source !== textToSave
        ? "conflict"
        : "saved"
    })()
    saveInFlightRef.current = job
    try {
      return await job
    } finally {
      if (saveInFlightRef.current === job) saveInFlightRef.current = null
    }
  }, [settleExternalChange])

  const saveCurrentPou = useCallback(async () => {
    try {
      await saveCurrentBuffer()
    } catch (e) {
      setError(String(e))
    }
  }, [saveCurrentBuffer])

  const createPou = useCallback(
    async (
      path: string,
      type_: PouType,
      language: PouLanguage = "st",
    ): Promise<boolean> => {
      if (!await confirmDiscard()) return false
      const navSeq = ++navSeqRef.current
      const selection = beginOpeningPou(path)
      setError(null)
      try {
        const pou = await apiCreatePou(path, type_, language)
        await refreshProject()
        if (selection !== pouSelectionRef.current) return true
        if (navSeq !== navSeqRef.current) { finishOpeningPou(); return true }
        setCurrentPou(pou)
        setSource(pou.source)
        setView("app")
        return true
      } catch (e) {
        if (selection === pouSelectionRef.current) {
          finishOpeningPou()
          setError(String(e))
        }
        return false
      }
    },
    [refreshProject, confirmDiscard, beginOpeningPou, finishOpeningPou],
  )

  const deletePou = useCallback(
    async (path: string) => {
      setError(null)
      try {
        await apiDeletePou(path)
        if (currentPouRef.current?.path === path) {
          setCurrentPou(null)
          setSource("")
        }
        await refreshProject()
      } catch (e) {
        setError(String(e))
      }
    },
    [refreshProject],
  )

  const createDevice = useCallback(
    async (name: string, protocol: Protocol): Promise<boolean> => {
      if (form.current && !await confirmDiscard("form")) return false
      const navSeq = ++navSeqRef.current
      setError(null)
      try {
        const device = await apiCreateDevice(name, protocol)
        await refreshProject()
        if (navSeq !== navSeqRef.current) return true
        setCurrentDevice(device)
        setView("device")
        return true
      } catch (e) {
        setError(String(e))
        return false
      }
    },
    [refreshProject, confirmDiscard, form],
  )

  const deleteDevice = useCallback(
    async (name: string) => {
      setError(null)
      try {
        await apiDeleteDevice(name)
        setCurrentDevice((cur) => (cur?.name === name ? null : cur))
        await refreshProject()
      } catch (e) {
        setError(String(e))
      }
    },
    [refreshProject],
  )

  const createPouFolder = useCallback(
    async (path: string): Promise<boolean> => {
      setError(null)
      try {
        await apiCreatePouFolder(path)
        await refreshProject()
        return true
      } catch (e) {
        setError(String(e))
        return false
      }
    },
    [refreshProject],
  )

  const createDeviceFolderCb = useCallback(
    async (path: string): Promise<boolean> => {
      setError(null)
      try {
        await apiCreateDeviceFolder(path)
        await refreshProject()
        return true
      } catch (e) {
        setError(String(e))
        return false
      }
    },
    [refreshProject],
  )

  // ---------------- Edge actions ----------------

  const createEdgeAction = useCallback(
    async (name: string, host: string): Promise<boolean> => {
      if (form.current && !await confirmDiscard("form")) return false
      const navSeq = ++navSeqRef.current
      setError(null)
      try {
        const edge = await apiCreateEdge(name, host)
        await refreshProject()
        if (navSeq !== navSeqRef.current) return true
        setCurrentEdge(edge)
        setView("edge")
        return true
      } catch (e) {
        setError(String(e))
        return false
      }
    },
    [refreshProject, confirmDiscard, form],
  )

  const deleteEdgeAction = useCallback(
    async (name: string) => {
      setError(null)
      try {
        await apiDeleteEdge(name)
        if (currentEdge?.name === name) setCurrentEdge(null)
        if (attached?.name === name) setAttached(null)
        await refreshProject()
      } catch (e) {
        setError(String(e))
      }
    },
    [currentEdge, attached, refreshProject],
  )

  const saveEdge = useCallback(
    async (edge: Edge) => {
      setError(null)
      try {
        const owner = currentProject()
        const saved = await apiUpdateEdge(edge.name, edge)
        if (owner !== currentProject() || owner !== displayedProjectRef.current) return
        const written = withDocumentVersion(edge, saved)
        setCurrentEdge((cur) => cur === currentEdge && cur?.name === edge.name ? written : cur)
        await refreshProject()
        return written
      } catch (e) {
        setError(String(e))
        throw e
      }
    },
    [currentEdge, refreshProject],
  )

  const createEdgeFolderAction = useCallback(
    async (path: string): Promise<boolean> => {
      setError(null)
      try {
        await apiCreateEdgeFolder(path)
        await refreshProject()
        return true
      } catch (e) {
        setError(String(e))
        return false
      }
    },
    [refreshProject],
  )

  const attachEdgeAction = useCallback(async (edge: Edge) => {
    const { name } = edge
    setError(null)
    const owner = currentProject() ?? displayedProjectRef.current
    if (!owner) return
    const revision = ++attachmentRevision.current
    const current = () => revision === attachmentRevision.current && owner === displayedProjectRef.current
    try {
      if (attached && attached.name !== name) {
        await releaseAttachment(attached)
        if (!current()) return
        setAttached(null)
      }
      // The server supersedes an earlier handshake in a single operation.
      const info = await apiAttachEdge(edge, owner)
      const next = { name, project: owner, localPort: info.local_port, id: info.attachment_id }
      if (!current()) {
        if (next.id) void releaseAttachment(next).catch(() => {})
        return
      }
      reconcileLocal.current = null
      liveFeedStore.setSnapshot(null)
      setRunning(null)
      setRunningProject(null)
      setIsRunning(false)
      setAttached(next)
    } catch (e) {
      if (current()) setError(String(e))
    }
  }, [attached])

  const detachEdgeAction = useCallback(async () => {
    if (!attached) return
    const revision = ++attachmentRevision.current
    try {
      await releaseAttachment(attached)
    } catch (e) {
      if (revision === attachmentRevision.current) setError(String(e))
    }
    if (revision !== attachmentRevision.current) return
    setAttached(null)
    setRunningProject(null)
    setRunning(null)
    setIsRunning(false)
  }, [attached])

  // ---------------- Run / Stop ----------------

  const startRevision = useRef(0)
  const run = useCallback(
    async (program?: string, file_path?: string) => {
      const revision = ++startRevision.current
      if (form.current) {
        setError("Save or reload " + form.current + " before running. Run uses the files on disk.")
        return
      }
      const owner = currentProject()
      const local = reconcileLocal.current
      if (!local || !owner || owner !== displayedProjectRef.current) {
        setError("Run cancelled. Reopen the intended local project before running.")
        return
      }
      setError(null)
      try {
        // Save the currently-open POU first if it's dirty — the runtime
        // re-reads the project from disk on compile, so unsaved edits
        // would otherwise be silently ignored.
        if (currentPou && source !== currentPou.source) {
          // Run compiles what is on disk, so this save decides what the
          // runtime executes. Never let it silently replace a version this
          // window has not seen.
          const saved = await saveCurrentBuffer()
          if (saved !== "saved") {
            if (saved === "conflict") setError("Program changed on disk while saving — review the new version before running.")
            return
          }
        }
        // A Stop, attachment or project switch while saving cancels Run.
        if (revision !== startRevision.current || local !== reconcileLocal.current ||
          owner !== currentProject() || owner !== displayedProjectRef.current) return
        if (form.current) {
          setError("The configuration changed while saving. Review it before running.")
          return
        }
        await runProgram(program, file_path)
        // A successful start may already have faulted by the time this
        // response arrives. Re-read the installed slot, including if SSE
        // is currently disconnected.
        reconcileLocal.current?.()
      } catch (e) {
        setError(String(e))
      }
    },
    [currentPou, source, saveCurrentBuffer, form],
  )

  const stop = useCallback(async () => {
    ++startRevision.current
    if (!reconcileLocal.current) return
    try {
      await stopProgram()
      reconcileLocal.current?.()
    } catch (e) {
      setError(String(e))
    }
  }, [])

  const isDirty = !!currentPou && currentPou.source !== source

  // Memoised: an inline literal would be a NEW object on every one of
  // the provider's setState calls, re-rendering all consumers whether or
  // not the fields they read changed. With the high-frequency feed moved
  // to `live-feed.ts` and the actions holding stable identities, this
  // now changes only when actual context data changes.
  const value = useMemo(
    () => ({
      project,
      projectLoading,
      availableProjects,
      projectListError,
      view,
      currentPou,
      reveal,
      setReveal,
      source,
      setSource,
      isDirty,
      externalChange,
      loadExternalChange,
      confirmDiscard,
      projectEpoch,
      currentDevice,
      currentHmi,
      currentEdge,
      attached,
      iomap,
      tasks,
      isRunning,
      stoppedRevision,
      runningProject,
      running,
      error,
      clearError,
      createProject,
      openProject,
      closeProject,
      refreshProjects,
      refreshProject,
      selectPou,
      selectDevice,
      selectHmi,
      selectEdge,
      openIoMap,
      openTasks,
      saveCurrentPou,
      createPou,
      deletePou,
      createDevice,
      deleteDevice,
      createPouFolder,
      createDeviceFolder: createDeviceFolderCb,
      createEdge: createEdgeAction,
      deleteEdge: deleteEdgeAction,
      saveEdge,
      createEdgeFolder: createEdgeFolderAction,
      attachEdge: attachEdgeAction,
      detachEdge: detachEdgeAction,
      saveTasks,
      migrateTasks,
      saveDevice,
      saveIomap,
      run,
      stop,
    }),
    [
      project,
      projectLoading,
      availableProjects,
      projectListError,
      view,
      currentPou,
      reveal,
      setReveal,
      source,
      setSource,
      isDirty,
      externalChange,
      loadExternalChange,
      confirmDiscard,
      projectEpoch,
      currentDevice,
      currentHmi,
      currentEdge,
      attached,
      iomap,
      tasks,
      isRunning,
      stoppedRevision,
      runningProject,
      running,
      error,
      clearError,
      createProject,
      openProject,
      closeProject,
      refreshProjects,
      refreshProject,
      selectPou,
      selectDevice,
      selectHmi,
      selectEdge,
      openIoMap,
      openTasks,
      saveCurrentPou,
      createPou,
      deletePou,
      createDevice,
      deleteDevice,
      createPouFolder,
      createDeviceFolderCb,
      createEdgeAction,
      deleteEdgeAction,
      saveEdge,
      createEdgeFolderAction,
      attachEdgeAction,
      detachEdgeAction,
      saveTasks,
      migrateTasks,
      saveDevice,
      saveIomap,
      run,
      stop,
    ],
  )

  return <Ctx.Provider value={value}>
    <DraftContext.Provider value={reportDraft}>{children}</DraftContext.Provider>
    {discardDialog}{externalChangeDialog}
  </Ctx.Provider>
}

export function useRuntime() {
  const ctx = useContext(Ctx)
  if (!ctx) throw new Error("useRuntime must be used inside RuntimeProvider")
  return ctx
}
