import { historyQuery, type HistoryOptions } from "./var-history"
import { encodeForWrite, runHeaders, writeNotice } from "@/lib/write-encoding"
import type { AlarmState } from "@/types/generated/AlarmState"
import type { AttachInfo } from "@/types/generated/AttachInfo"
import type { AttachmentStatus } from "@/types/generated/AttachmentStatus"
import type { CheckDiagnostic } from "@/types/generated/CheckDiagnostic"
import type { DemoSlaveSnapshot } from "@/types/generated/DemoSlaveSnapshot"
import type { DeployReport } from "@/types/generated/DeployReport"
import type { Device } from "@/types/generated/Device"
import type { Edge } from "@/types/generated/Edge"
import type { EdgeProbe } from "@/types/generated/EdgeProbe"
import type { FsListing } from "@/types/generated/FsListing"
import type { HistoryResponse } from "@/types/generated/HistoryResponse"
import type { IoMap } from "@/types/generated/IoMap"
import type { ProjectInfo } from "@/types/generated/ProjectInfo"
import type { MigrationResponse } from "@/types/generated/MigrationResponse"
import type { Pou } from "@/types/generated/Pou"
import type { PouLanguage } from "@/types/generated/PouLanguage"
import type { PouType } from "@/types/generated/PouType"
import type { OpenProjectsList } from "@/types/generated/OpenProjectsList"
import type { ProjectListing } from "@/types/generated/ProjectListing"
import type { ProjectPous } from "@/types/generated/ProjectPous"
import type { ProjectTree } from "@/types/generated/ProjectTree"
import type { OpcuaBrowseNode } from "@/types/generated/OpcuaBrowseNode"
import type { Protocol } from "@/types/generated/Protocol"
import type { RunResponse } from "@/types/generated/RunResponse"
import type { StartResponse } from "@/types/generated/StartResponse"
import type { RuntimeStatus } from "@/types/generated/RuntimeStatus"
import type { Tasks } from "@/types/generated/Tasks"
import type { VariableInfo } from "@/types/generated/VariableInfo"
import type { VarSnapshot } from "@/types/generated/VarSnapshot"
import type { WriteVariableResponse } from "@/types/generated/WriteVariableResponse"

// Metadata belongs to this particular read/draft, never to a URL cache.
// Enumerable symbols survive object spread but are omitted by JSON.stringify.
const documentVersionKey = Symbol("IA2 document version")
type Versioned = { [documentVersionKey]?: string }

export function documentVersion(document: object): string | undefined {
  return (document as Versioned)[documentVersionKey]
}

/** A successful save creates a new base; never upgrade another draft's token. */
export function withDocumentVersion<T extends object>(document: T, response: object): T {
  return { ...document, [documentVersionKey]: documentVersion(response) }
}

function matchVersion(document: object, contentType = "application/json"): HeadersInit {
  const version = documentVersion(document)
  if (!version) throw new Error("Document version unavailable. Reload from disk before saving; local changes have been kept.")
  return { "Content-Type": contentType, "If-Match": version }
}

function projectHeaders(project: string) {
  return { "X-IA2-Project": encodeURIComponent(project), "X-IA2-Project-Encoding": "percent" }
}

export class DocumentConflictError extends Error {
  constructor(label: string) {
    super(`${label} → 412: Changed on disk. Local changes have been kept. Reload and reconcile before saving again.`)
    this.name = "DocumentConflictError"
  }
}

async function jsonOrThrow<T>(res: Response, label: string): Promise<T> {
  if (!res.ok) {
    if (res.status === 412) throw new DocumentConflictError(label)
    const text = await res.text().catch(() => "")
    const failure = new Error(`${label} → ${res.status} ${text}`.trim())
    if (res.status === 409 && text === "run replaced, X-IA2-Run-Id no longer matches") {
      throw new Error("The run changed before the request arrived (409)", { cause: failure })
    }
    throw failure
  }
  const body = await res.json() as T
  const version = res.headers.get("ETag") ?? res.headers.get("X-IA2-Version")
  if (version && body !== null && typeof body === "object") {
    Object.defineProperty(body, documentVersionKey, { value: version, enumerable: true })
  }
  return body
}

// ---------- Multi-project routing --------------------------------
//
// Every window in the IDE picks its target project from the URL
// `?project=<name>` search parameter. The server-side routes take
// the project from an `X-IA2-Project` request header (with a fallback
// to "the active project" so legacy single-window flows still work).
//
// Two helpers wire this together:
//
//   - `currentProject()` reads the URL fresh each call (no module-
//     level cache; tabs that change their `?project=` via History
//     API see the new value next request).
//   - `apiFetch()` is a thin wrapper around `fetch` that attaches
//     the header when a project is known. All API functions below
//     use it instead of bare `fetch` so the routing is consistent.
//
// We deliberately do NOT prefix the URL with the project name — keeps
// URLs flat and lets the server treat the header as a per-request
// concern, not a routing concern. (URL paths still look like
// `/api/pous/main`.)

/** Read the active project's name out of the URL's `?project=` search
 * param. Returns `null` if absent — callers (and the server) fall back
 * to whatever the server is treating as "active". */
export function currentProject(): string | null {
  if (typeof window === "undefined") return null
  const params = new URLSearchParams(window.location.search)
  const name = params.get("project")
  return name && name.length > 0 ? name : null
}

/** `fetch` with the `X-IA2-Project` header injected automatically.
 * A project-bound surface can supply its own project scope.
 * Use this instead of bare `fetch` for every API call. Also declares
 * `X-IA2-Origin: gui` so the server can tell the human at the console
 * apart from unattributed writers on mutating routes (ADR-0002). */
export async function apiFetch(input: string, init?: RequestInit, project = currentProject()): Promise<Response> {
  // Merge with any caller-supplied headers; the caller wins if they
  // explicitly set X-IA2-Project (unusual, but supported).
  const headers = new Headers(init?.headers)
  if (!headers.has("X-IA2-Origin")) {
    headers.set("X-IA2-Origin", "gui")
  }
  if (project && !headers.has("X-IA2-Project")) {
    for (const [name, value] of Object.entries(projectHeaders(project))) headers.set(name, value)
  }
  return fetch(input, { ...init, headers })
}

// ---------- Project lifecycle ----------

/** Missing selection, including a close missed while the event stream was offline. */
export async function fetchProject(project = currentProject()): Promise<ProjectTree | null> {
  const res = await apiFetch(`/api/project`, undefined, project)
  if (res.status === 409) return null
  if (project && res.status === 400) {
    const { projects } = await fetchOpenProjects()
    if (!projects.some(p => p.name === project)) return null
  }
  return jsonOrThrow<ProjectTree>(res, "GET /api/project")
}

export async function fetchProjects(): Promise<ProjectListing[]> {
  return jsonOrThrow(await apiFetch(`/api/projects`), "GET /api/projects")
}

/** Browse a server-side directory for the Open-project folder picker.
 * Pass no path to start at the default projects dir. */
export async function browseFs(path?: string): Promise<FsListing> {
  const q = path ? `?path=${encodeURIComponent(path)}` : ""
  return jsonOrThrow(await apiFetch(`/api/fs/browse${q}`), `GET /api/fs/browse${q}`)
}

/** List projects currently OPEN on the server (multi-window picker
 * source). Distinct from `fetchProjects` which scans disk. */
export async function fetchOpenProjects(): Promise<OpenProjectsList> {
  return jsonOrThrow(
    await apiFetch(`/api/projects/open-list`),
    "GET /api/projects/open-list",
  )
}

export async function createProject(name: string): Promise<ProjectInfo> {
  return jsonOrThrow(
    await apiFetch(`/api/projects`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ name }),
    }),
    "POST /api/projects",
  )
}

export async function openProject(
  path: string,
  opts?: { signal?: AbortSignal },
): Promise<ProjectInfo> {
  return jsonOrThrow(
    await apiFetch(`/api/projects/open`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ path }),
      signal: opts?.signal,
    }),
    "POST /api/projects/open",
  )
}

export async function closeProject(): Promise<RunResponse> {
  return jsonOrThrow(
    await apiFetch(`/api/projects/close`, { method: "POST" }),
    "POST /api/projects/close",
  )
}

// ---------- POUs (`.st` files holding 1+ IEC declarations) ----------

export async function fetchPou(path: string, project?: string, signal?: AbortSignal): Promise<Pou> {
  return jsonOrThrow(
    await apiFetch(`/api/pous/${encodeURIComponent(path)}`, { signal }, project),
    `GET /api/pous/${path}`,
  )
}

export async function createPou(
  path: string,
  type_: PouType,
  language: PouLanguage = "st",
): Promise<Pou> {
  return jsonOrThrow(
    await apiFetch(`/api/pous`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ path, type: type_, language }),
    }),
    "POST /api/pous",
  )
}

export async function savePou(
  path: string,
  source: string,
  base: Pou,
): Promise<RunResponse> {
  return jsonOrThrow(
    await apiFetch(`/api/pous/${encodeURIComponent(path)}`, {
      method: "PUT",
      headers: matchVersion(base, "text/plain"),
      body: source,
    }),
    `PUT /api/pous/${path}`,
  )
}

export async function deletePou(path: string): Promise<RunResponse> {
  return jsonOrThrow(
    await apiFetch(`/api/pous/${encodeURIComponent(path)}`, {
      method: "DELETE",
    }),
    `DELETE /api/pous/${path}`,
  )
}

export async function createPouFolder(path: string): Promise<RunResponse> {
  return jsonOrThrow(
    await apiFetch(`/api/pous/folders`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ path }),
    }),
    "POST /api/pous/folders",
  )
}

export async function fetchPouVariables(path: string): Promise<VariableInfo[]> {
  return jsonOrThrow(
    await apiFetch(`/api/pous/${encodeURIComponent(path)}/variables`),
    `GET /api/pous/${path}/variables`,
  )
}

// ---------- Devices ----------

export async function fetchDevice(name: string): Promise<Device> {
  return jsonOrThrow(
    await apiFetch(`/api/devices/${encodeURIComponent(name)}`),
    `GET /api/devices/${name}`,
  )
}

export async function createDevice(
  name: string,
  protocol: Protocol,
): Promise<Device> {
  return jsonOrThrow(
    await apiFetch(`/api/devices`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ name, protocol }),
    }),
    "POST /api/devices",
  )
}

export async function updateDevice(
  name: string,
  device: Device,
): Promise<RunResponse> {
  return jsonOrThrow(
    await apiFetch(`/api/devices/${encodeURIComponent(name)}`, {
      method: "PUT",
      headers: matchVersion(device),
      body: JSON.stringify(device),
    }),
    `PUT /api/devices/${name}`,
  )
}

export async function deleteDevice(name: string): Promise<RunResponse> {
  return jsonOrThrow(
    await apiFetch(`/api/devices/${encodeURIComponent(name)}`, {
      method: "DELETE",
    }),
    `DELETE /api/devices/${name}`,
  )
}

/** Live-browse one level of an OPC UA device's address space.
 *  `nodeId` empty/undefined = ObjectsFolder. */
export async function opcuaBrowse(
  name: string,
  nodeId?: string,
): Promise<OpcuaBrowseNode[]> {
  return jsonOrThrow(
    await apiFetch(`/api/devices/${encodeURIComponent(name)}/opcua-browse`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ node_id: nodeId ?? null }),
    }),
    `POST /api/devices/${name}/opcua-browse`,
  )
}

export async function createDeviceFolder(path: string): Promise<RunResponse> {
  return jsonOrThrow(
    await apiFetch(`/api/devices/folders`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ path }),
    }),
    "POST /api/devices/folders",
  )
}

// ---------- Tasks (project-level scheduling) ----------

export async function fetchTasks(): Promise<Tasks> {
  return jsonOrThrow(await apiFetch(`/api/tasks`), "GET /api/tasks")
}

export async function updateTasks(tasks: Tasks): Promise<RunResponse> {
  return jsonOrThrow(
    await apiFetch(`/api/tasks`, {
      method: "PUT",
      headers: matchVersion(tasks),
      body: JSON.stringify(tasks),
    }),
    "PUT /api/tasks",
  )
}

export async function migrateTasks(): Promise<MigrationResponse> {
  return jsonOrThrow(
    await apiFetch(`/api/project/migrate-tasks`, { method: "POST" }),
    "POST /api/project/migrate-tasks",
  )
}

export async function fetchProjectPous(): Promise<ProjectPous> {
  return jsonOrThrow(
    await apiFetch(`/api/project/pous`),
    "GET /api/project/pous",
  )
}

// ---------- IO Mapping ----------

export async function fetchIomap(): Promise<IoMap> {
  return jsonOrThrow(await apiFetch(`/api/iomap`), "GET /api/iomap")
}

export async function updateIomap(iomap: IoMap): Promise<RunResponse> {
  return jsonOrThrow(
    await apiFetch(`/api/iomap`, {
      method: "PUT",
      headers: matchVersion(iomap),
      body: JSON.stringify(iomap),
    }),
    "PUT /api/iomap",
  )
}

// ---------- Runtime ----------

export async function checkProgram(
  source: string,
  language: PouLanguage = "st",
  path?: string,
  options?: { project?: string; signal?: AbortSignal },
): Promise<CheckDiagnostic[]> {
  // ST source is plain text; LD / FBD source is JSON. Different
  // Content-Type plus a `?language=` query so the bridge knows what
  // shape to expect before running ia2-st. Without the query the
  // server defaults to ST for back-compat with older clients.
  //
  // The check runs against the whole open project (sibling files'
  // FUNCTION_BLOCKs resolve); `path` names the slug this buffer was
  // loaded from so its on-disk copy doesn't double-declare.
  const params = new URLSearchParams()
  if (language !== "st") params.set("language", language)
  if (path) params.set("path", path)
  const qs = params.toString()
  const url = qs ? `/api/check?${qs}` : `/api/check`
  const contentType =
    language === "st" ? "text/plain" : "application/json"
  return jsonOrThrow(
    await apiFetch(url, {
      method: "POST",
      headers: { "Content-Type": contentType },
      body: source,
      signal: options?.signal,
    }, options?.project),
    "POST /api/check",
  )
}

// ---------- Libraries ----------

export async function fetchLibraries(): Promise<
  import("@/types/generated/LibrarySummary").LibrarySummary[]
> {
  return jsonOrThrow(await apiFetch(`/api/library`), "GET /api/library")
}

/** Import registry blocks (empty `blocks` = the whole library).
 *  Re-importing overwrites — that's the update path. */
export async function importLibrary(
  library: string,
  blocks: string[] = [],
): Promise<import("@/types/generated/ImportLibraryResponse").ImportLibraryResponse> {
  return jsonOrThrow(
    await apiFetch(`/api/library/import`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ library, blocks }),
    }),
    "POST /api/library/import",
  )
}

export async function removeLibrary(name: string): Promise<RunResponse> {
  return jsonOrThrow(
    await apiFetch(`/api/library/${encodeURIComponent(name)}`, {
      method: "DELETE",
    }),
    `DELETE /api/library/${name}`,
  )
}

/**
 * Run a project.
 *
 * - No args → use the project's `tasks.toml` schedule (every PROGRAM
 *   instance declared there). The "production" path.
 * - `(program, file_path)` → ad-hoc one-shot: spawn a synthetic single-
 *   PROGRAM schedule on a default 100 ms task. When `file_path` is also
 *   set, the compile input is limited to that file alone — Monitor only
 *   sees the running PROGRAM's variables (no bleed from other POUs).
 */
export async function runProgram(
  program?: string,
  file_path?: string,
): Promise<StartResponse> {
  const body = program ? (file_path ? { program, file_path } : { program }) : {}
  return jsonOrThrow(
    await apiFetch(`/api/run`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(body),
    }),
    "POST /api/run",
  )
}

export async function stopProgram(): Promise<RunResponse> {
  return jsonOrThrow(
    await apiFetch(`/api/stop`, { method: "POST" }),
    "POST /api/stop",
  )
}

export function eventsUrl(): string {
  return `/api/events`
}

/** Snapshot of "what is the runtime doing right now" — same struct the
 *  agent docs / GET endpoint surface. The IDE uses this on mount and
 *  after detach to recover `running_info` (the page-reload case where
 *  no SSE `started` event will fire for an already-running program). */
export async function fetchRuntimeStatus(signal?: AbortSignal): Promise<RuntimeStatus> {
  return jsonOrThrow(
    await apiFetch(`/api/runtime/status`, { signal, cache: "no-store" }),
    "GET /api/runtime/status",
  )
}

/** A run header requires a live slot. For post-mortem inspection, scope
 * the read to the project and accept only the faulted run's cached frame. */
export async function fetchStoppedSnapshot(project: string, runId: string, signal: AbortSignal): Promise<VarSnapshot | null> {
  const response = await apiFetch("/api/runtime/snapshot", { signal, cache: "no-store" }, project)
  if (response.status === 409) return null
  const frame = await jsonOrThrow<VarSnapshot | null>(response, "GET /api/runtime/snapshot")
  return frame?.run_id === runId ? frame : null
}

// ---------- Runtime historian + alarms ----------

/** Downsampled history for one or more variables. Timestamps share the
 *  live snapshot's time base (scan-relative micros), so seeded points
 *  land on the same axis the SSE feed pushes onto — see
 *  `historyToSamples` / `seedTimedBuffer`. `stepMs` picks the bucket
 *  size (1000 = the native 1 Hz store); `fromUs`/`toUs` default to 0,
 *  which the runtime reads as "the whole retained window". */
export async function fetchRuntimeHistory(
  vars: string[],
  opts: HistoryOptions = {},
): Promise<HistoryResponse> {
  return jsonOrThrow(
    await apiFetch(`/api/runtime/history?${historyQuery(vars, opts)}`, {
      headers: runHeaders(opts.runId), signal: opts.signal, cache: "no-store",
    }),
    "GET /api/runtime/history",
  )
}

/** Current alarm states, sorted standing-first by the runtime. */
export async function fetchRuntimeAlarms(runId?: string): Promise<AlarmState[]> {
  return jsonOrThrow(
    await apiFetch(`/api/runtime/alarms`, {
      headers: runHeaders(runId), cache: "no-store", signal: AbortSignal.timeout(4000),
    }),
    "GET /api/runtime/alarms",
  )
}

/** Acknowledge one alarm; returns its updated state (404 = unknown id). */
export async function ackRuntimeAlarm(id: string, runId?: string): Promise<AlarmState> {
  return jsonOrThrow(
    await apiFetch(`/api/runtime/alarms/${encodeURIComponent(id)}/ack`, {
      method: "POST",
      signal: AbortSignal.timeout(8000),
      headers: runHeaders(runId),
    }),
    `POST /api/runtime/alarms/${id}/ack`,
  )
}

/** Write one value using the declared IEC type.
 *  Pass the originating run ID through even if a new run is now visible. */
export async function writeVariable(
  name: string,
  value: number | bigint,
  typeName: string = "",
  pulseMs?: number,
  runId?: string,
): Promise<string | null> {
  const encoded = encodeForWrite(value, typeName)
  const res: WriteVariableResponse = await jsonOrThrow(
    await apiFetch(`/api/runtime/variables/${encodeURIComponent(name)}`, {
      method: "POST",
      headers: { ...runHeaders(runId), "Content-Type": "application/json" },
      body: JSON.stringify(
        pulseMs != null ? { value: encoded, pulse_ms: pulseMs } : { value: encoded },
      ),
    }),
    `POST /api/runtime/variables/${name}`,
  )
  // Applied, but the runtime says this variable's own device cannot carry
  // it out right now. Pass the caveat up; never retry.
  return writeNotice(res, encoded, typeName)
}

// ---------- Runtime debug controls ----------

/** Halt the scan loop. The program does not advance and no new outputs are
 *  pushed, but devices keep the last values they were sent: this is a debug
 *  stop, not a safe state. Variable writes still update the VM while paused;
 *  force commands register overrides that apply on the next scan. */
export async function pauseRuntime(runId?: string): Promise<void> {
  await jsonOrThrow(
    await apiFetch(`/api/runtime/pause`, { method: "POST", headers: runHeaders(runId) }),
    "POST /api/runtime/pause",
  )
}

/** Resume continuous scanning. */
export async function resumeRuntime(runId?: string): Promise<void> {
  await jsonOrThrow(
    await apiFetch(`/api/runtime/resume`, { method: "POST", headers: runHeaders(runId) }),
    "POST /api/runtime/resume",
  )
}

/** Run `cycles` scan rounds then auto-pause (default 1). */
export async function stepRuntime(cycles: number = 1, runId?: string): Promise<void> {
  await jsonOrThrow(
    await apiFetch(`/api/runtime/step`, {
      method: "POST",
      headers: { ...runHeaders(runId), "Content-Type": "application/json" },
      body: JSON.stringify({ cycles }),
    }),
    "POST /api/runtime/step",
  )
}

/** Pin a variable to a value across scans (force). The type-aware
 *  encoding is the same as writeVariable. */
export async function forceVariable(
  name: string,
  value: number | bigint,
  typeName: string = "",
  runId?: string,
): Promise<void> {
  const encoded = encodeForWrite(value, typeName)
  await jsonOrThrow(
    await apiFetch(`/api/runtime/forces/${encodeURIComponent(name)}`, {
      method: "POST",
      headers: { ...runHeaders(runId), "Content-Type": "application/json" },
      body: JSON.stringify({ value: encoded }),
    }),
    `POST /api/runtime/forces/${name}`,
  )
}

/** Release a forced variable. Idempotent — no-op if not currently forced. */
export async function unforceVariable(name: string, runId?: string): Promise<void> {
  await jsonOrThrow(
    await apiFetch(`/api/runtime/forces/${encodeURIComponent(name)}`, {
      method: "DELETE",
      headers: runHeaders(runId),
    }),
    `DELETE /api/runtime/forces/${name}`,
  )
}

// encodeForWrite lives in `lib/write-encoding.ts` — shared with the
// standalone HMI panel, which writes through the edge runtime instead
// of this API layer.

export async function fetchDemoSlaveSnapshot(): Promise<DemoSlaveSnapshot> {
  return jsonOrThrow(await apiFetch(`/api/_demo/slave`), "GET /api/_demo/slave")
}

// ---------- Edges ----------

export async function fetchEdge(name: string): Promise<Edge> {
  return jsonOrThrow(
    await apiFetch(`/api/edges/${encodeURIComponent(name)}`),
    `GET /api/edges/${name}`,
  )
}

export async function createEdge(name: string, host: string): Promise<Edge> {
  return jsonOrThrow(
    await apiFetch(`/api/edges`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ name, host }),
    }),
    "POST /api/edges",
  )
}

export async function updateEdge(name: string, edge: Edge): Promise<RunResponse> {
  return jsonOrThrow(
    await apiFetch(`/api/edges/${encodeURIComponent(name)}`, {
      method: "PUT",
      headers: matchVersion(edge),
      body: JSON.stringify(edge),
    }),
    `PUT /api/edges/${name}`,
  )
}

export async function deleteEdge(name: string): Promise<RunResponse> {
  return jsonOrThrow(
    await apiFetch(`/api/edges/${encodeURIComponent(name)}`, { method: "DELETE" }),
    `DELETE /api/edges/${name}`,
  )
}

export async function createEdgeFolder(path: string): Promise<RunResponse> {
  return jsonOrThrow(
    await apiFetch(`/api/edges/folders`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ path }),
    }),
    "POST /api/edges/folders",
  )
}

export async function probeEdge(name: string, signal?: AbortSignal): Promise<EdgeProbe> {
  return jsonOrThrow(
    await apiFetch(`/api/edges/${encodeURIComponent(name)}/probe`, { signal }),
    `GET /api/edges/${name}/probe`,
  )
}

export async function deployEdge(edge: Edge): Promise<DeployReport> {
  const { name } = edge
  return jsonOrThrow(
    await apiFetch(`/api/edges/${encodeURIComponent(name)}/deploy`, {
      method: "POST",
      headers: matchVersion(edge),
    }),
    `POST /api/edges/${name}/deploy`,
  )
}

export async function attachEdge(edge: Edge, project = currentProject()): Promise<AttachInfo> {
  const { name } = edge
  return jsonOrThrow(
    await apiFetch(`/api/edges/${encodeURIComponent(name)}/attach`, {
      method: "POST",
      headers: matchVersion(edge),
    }, project),
    `POST /api/edges/${name}/attach`,
  )
}

export async function detachEdge(name: string, project = currentProject(), id?: string): Promise<RunResponse> {
  const guard = id ? `?attachment_id=${encodeURIComponent(id)}` : ""
  return jsonOrThrow(
    await apiFetch(`/api/edges/${encodeURIComponent(name)}/detach${guard}`, {
      method: "POST",
    }, project),
    `POST /api/edges/${name}/detach`,
  )
}

// --- Edge introspection: logs / discover / system ---
// Lightweight inline types (mirror the runtime's wire shapes). These could
// be replaced by ts-rs-generated bindings later.

export interface EdgeLogs {
  lines: string[]
}

/** Recent edge-runtime log lines (discovery, bus health, connect errors). */
export async function fetchEdgeLogs(name: string, tail = 300): Promise<EdgeLogs> {
  return jsonOrThrow(
    await apiFetch(`/api/edges/${encodeURIComponent(name)}/logs?tail=${tail}`),
    `GET /api/edges/${name}/logs`,
  )
}

export interface DiscoveredSlave {
  index: number
  name: string
  vendor_id: number
  product_id: number
  input_bytes: number
  output_bytes: number
}

export interface DeviceReport {
  name: string
  protocol: string
  connected: boolean
  error: string | null
  slaves: DiscoveredSlave[]
}

/** Per-device connect status + discovered EtherCAT topology. */
export async function discoverEdge(name: string): Promise<DeviceReport[]> {
  return jsonOrThrow(
    await apiFetch(`/api/edges/${encodeURIComponent(name)}/discover`),
    `GET /api/edges/${name}/discover`,
  )
}

export interface EdgeNic {
  name: string
  mac: string
  operstate: string
  carrier: boolean
}

export interface EdgeSystem {
  arch: string
  os: string
  nics: EdgeNic[]
  serial_ports: string[]
}

/** Edge interfaces / serial ports / arch — for authoring device configs. */
export async function fetchEdgeSystem(name: string): Promise<EdgeSystem> {
  return jsonOrThrow(
    await apiFetch(`/api/edges/${encodeURIComponent(name)}/system`),
    `GET /api/edges/${name}/system`,
  )
}

export interface EdgeRuntimeMode {
  kind: string
  remaining?: number
}
export interface EdgeForce {
  name: string
  value: import("@/types/generated/DebugValue").DebugValue
}
export type EdgeSnapshotVar = Pick<import("@/types/generated/VarValue").VarValue, "name" | "type_name" | "value" | "access" | "input">
export interface EdgeStatus {
  deployment_version?: string | null
  run_id?: string
  runtime_id?: string
  scan_overruns?: number
  project: string
  scan_count: number
  uptime_secs: number
  mode?: EdgeRuntimeMode | null
  forces: EdgeForce[]
  last_snapshot: { run_id?: string; scan_count: number; vars: EdgeSnapshotVar[] } | null
}

/** Edge runtime status: debug mode + forces + last snapshot (live vars). */
export async function fetchEdgeStatus(name: string): Promise<EdgeStatus> {
  return jsonOrThrow(
    await apiFetch(`/api/edges/${encodeURIComponent(name)}/status`),
    `GET /api/edges/${name}/status`,
  )
}

/** Online-debug control op (pause/resume/step/write/force/unforce). */
export async function edgeRuntimeOp(
  name: string,
  op: "pause" | "resume" | "step" | "write" | "force" | "unforce",
  runId: string,
  body?: Record<string, unknown>,
): Promise<unknown> {
  return jsonOrThrow(
    await apiFetch(`/api/edges/${encodeURIComponent(name)}/runtime/${op}`, {
      method: "POST",
      headers: { ...runHeaders(runId), "Content-Type": "application/json" },
      body: JSON.stringify(body ?? {}),
    }),
    `POST /api/edges/${name}/runtime/${op}`,
  )
}

export async function fetchAttachment(name: string, project = currentProject()): Promise<AttachmentStatus> {
  return jsonOrThrow(
    await apiFetch(`/api/edges/${encodeURIComponent(name)}/attachment`, undefined, project),
    `GET /api/edges/${name}/attachment`,
  )
}

// ============================================================
//  HMI screens
// ============================================================

import type { HmiDoc } from "@/types/generated/HmiDoc"
import type { HmiIssue } from "@/types/generated/HmiIssue"
import type { HmiListEntry } from "@/types/generated/HmiListEntry"
import type { HmiOp } from "@/types/generated/HmiOp"
import type { HmiOpsResponse } from "@/types/generated/HmiOpsResponse"
import type { HmiSymbolInfo } from "@/types/generated/HmiSymbolInfo"

export async function fetchHmis(): Promise<HmiListEntry[]> {
  return jsonOrThrow(await apiFetch(`/api/hmi`), "GET /api/hmi")
}

export type HmiScreen = { project: string; path: string }

export async function fetchHmi({ project, path }: HmiScreen): Promise<HmiDoc> {
  return jsonOrThrow(
    await apiFetch(`/api/hmi/${encodeURIComponent(path)}`, { headers: projectHeaders(project) }),
    "GET /api/hmi/{path}",
  )
}

export async function createHmi(
  path: string,
  title?: string,
): Promise<HmiDoc> {
  return jsonOrThrow(
    await apiFetch(`/api/hmi`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ path, title }),
    }),
    "POST /api/hmi",
  )
}

export async function deleteHmi(path: string): Promise<void> {
  await jsonOrThrow(
    await apiFetch(`/api/hmi/${encodeURIComponent(path)}`, {
      method: "DELETE",
    }),
    "DELETE /api/hmi/{path}",
  )
}

export async function hmiOps(
  { project, path }: HmiScreen,
  version: string,
  ops: HmiOp[],
): Promise<string> {
  const response = await apiFetch(`/api/hmi/${encodeURIComponent(path)}/ops`, {
    method: "POST",
    headers: { ...projectHeaders(project), "Content-Type": "application/json", "If-Match": version },
    body: JSON.stringify({ ops }),
  })
  await jsonOrThrow<HmiOpsResponse>(response, "POST /api/hmi/{path}/ops")
  const saved = response.headers.get("X-IA2-Version")
  if (!saved) throw new Error("The server accepted the edit without a saved screen version. Reload and check which edits were saved.")
  return saved
}

export async function generateHmi(
  path: string,
  opts?: { force?: boolean; title?: string; project?: string; base?: HmiDoc },
): Promise<HmiDoc> {
  const { project, base, ...body } = opts ?? {}
  return jsonOrThrow(
    await apiFetch(
      `/api/hmi/${encodeURIComponent(path)}/generate`,
      {
        method: "POST",
        headers: {
          ...(base ? matchVersion(base) : { "Content-Type": "application/json" }),
          ...(project ? projectHeaders(project) : {}),
        },
        body: JSON.stringify(body),
      },
      project,
    ),
    "POST /api/hmi/{path}/generate",
  )
}

export async function checkHmi({ project, path }: HmiScreen): Promise<HmiIssue[]> {
  return jsonOrThrow(
    await apiFetch(`/api/hmi/${encodeURIComponent(path)}/check`, { headers: projectHeaders(project) }),
    "GET /api/hmi/{path}/check",
  )
}

export async function fetchHmiSymbols(): Promise<HmiSymbolInfo[]> {
  return jsonOrThrow(await apiFetch(`/api/hmi-symbols`), "GET /api/hmi-symbols")
}

import type { ProjectVariables } from "@/types/generated/ProjectVariables"

/** Every variable declared in any POU, with its file + direction — the
 *  HMI editor's binding autocomplete source. */
export async function fetchProjectVariables(project: string): Promise<ProjectVariables> {
  return jsonOrThrow(
    await apiFetch(`/api/project/variables`, { headers: projectHeaders(project) }),
    "GET /api/project/variables",
  )
}

// Engineering observations are stored evidence, never an implicit hardware start.
export type EngineeringScope = { project: string; edge?: string }
function engineeringPath(scope: EngineeringScope): string {
  return scope.edge
    ? `/api/edges/${encodeURIComponent(scope.edge)}/engineering-state`
    : "/api/runtime/engineering-state"
}
function engineeringHeaders(scope: EngineeringScope): HeadersInit {
  return { ...projectHeaders(scope.project), "Content-Type": "application/json" }
}
export async function fetchEngineeringHistory(scope: EngineeringScope, signal?: AbortSignal): Promise<import("@/types/generated/EngineeringHistory").EngineeringHistory> {
  const path = engineeringPath(scope)
  return jsonOrThrow(await apiFetch(path, { headers: engineeringHeaders(scope), signal }), `GET ${path}`)
}
export async function refreshEngineeringState(scope: EngineeringScope, target: import("@/types/generated/EngineeringTarget").EngineeringTarget, signal?: AbortSignal): Promise<import("@/types/generated/EngineeringRefresh").EngineeringRefresh> {
  const path = `${engineeringPath(scope)}/refresh`
  return jsonOrThrow(await apiFetch(path, { method: "POST", headers: engineeringHeaders(scope), body: JSON.stringify(target), signal }), `POST ${path}`)
}

export async function fetchServerHealth(): Promise<import("@/types/generated/HealthStatus").HealthStatus> {
  return jsonOrThrow(await apiFetch(`/api/health`), "GET /api/health")
}

export async function probeModbusDevice(
  device: Device,
  req: import("@/types/generated/ModbusProbeApiRequest").ModbusProbeApiRequest = {},
  signal?: AbortSignal,
): Promise<import("@/types/generated/ModbusProbeApiResponse").ModbusProbeApiResponse> {
  return jsonOrThrow(
    await apiFetch(`/api/devices/${encodeURIComponent(device.name)}/modbus-probe`, {
      method: "POST",
      headers: matchVersion(device),
      signal,
      body: JSON.stringify(req),
    }),
    "POST /api/devices/{name}/modbus-probe",
  )
}
