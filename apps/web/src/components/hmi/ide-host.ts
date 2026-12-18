import { deviceProblems } from "@/lib/device-health"
import {
  ackRuntimeAlarm, apiFetch, currentProject, fetchHmi, fetchRuntimeAlarms,
  fetchRuntimeHistory, fetchRuntimeStatus, writeVariable,
} from "@/lib/api"
import { outputLatchMessage, projectRuntimeError } from "@/lib/output-latch"
import type { HmiHost, HmiRuntimeState } from "./host"
import { edgeRuntimeState, type EdgeStatus } from "./panel-health"

// The attached runtime permits browser reads of /events only. The IDE's
// project-scoped /status proxy opens SSH, so share one request across all
// alarm bars and lists instead of opening a session for each node.
function edgeStatusReader(project: string, name: string) {
  let pending: Promise<HmiRuntimeState> | undefined
  let nextRead = 0
  async function read(): Promise<HmiRuntimeState> {
    const response = await apiFetch(`/api/edges/${encodeURIComponent(name)}/status?view=panel`,
      { signal: AbortSignal.timeout(9000) }, project)
    if (!response.ok) throw new Error(`Edge status unavailable (${response.status})`)
    const status: EdgeStatus & { scan_count?: number } = await response.json()
    if (!status.project || typeof status.scan_count !== "number") throw new Error("Incomplete edge status")
    if (status.project !== project) {
      return { running: false, alarm: `Edge is running ${status.project}, expected ${project}` }
    }
    const state = edgeRuntimeState(status)
    const count = status.alarms_standing
    // Until the first scan, or when the alarm evaluator is down, a zero
    // counter says nothing about the plant.
    if (status.scan_count > 0 && !status.fault && !state.alarmsBlind &&
        count != null && Number.isSafeInteger(count) && count >= 0) {
      state.alarmsStanding = count
    }
    return state
  }
  return () => {
    if (!pending || performance.now() >= nextRead) {
      nextRead = performance.now() + 10_000
      pending = read()
    }
    return pending
  }
}

export function ideHmiHost(
  screen: { project: string; path: string },
  nav: HmiHost["nav"],
  edge: string | undefined,
  otherProject: string | null,
): HmiHost {
  const common = { fetchDoc: () => fetchHmi(screen), nav }
  if (edge !== undefined || otherProject) {
    const reason = edge !== undefined ? `Remote edge ${edge} · Read only` : `Runtime belongs to ${otherProject}`
    const unavailable = async (): Promise<never> => { throw new Error(reason) }
    return {
      ...common,
      writesBlocked: reason,
      alarmSummaryOnly: true,
      runtimeState: edge ? edgeStatusReader(screen.project, edge)
        : async () => ({ running: false, alarm: reason }),
      history: unavailable,
      alarms: unavailable,
      ackAlarm: unavailable,
      write: unavailable,
    }
  }

  // A project switch can change the URL (and therefore API routing) before
  // React has retired this screen. Reject the old screen's actions then.
  const checkProject = () => {
    if (currentProject() !== screen.project) throw new Error("Project changed · reopen this screen")
  }
  return {
    ...common,
    operationFetch: (input, init) => apiFetch(input, init, screen.project),
    write: async (...args) => {
      checkProject()
      return writeVariable(...args)
    },
    runtimeState: async () => {
      checkProject()
      const s = await fetchRuntimeStatus(AbortSignal.timeout(4000))
      if (s.running_project && s.running_project !== screen.project) {
        return { running: false, alarm: `Running in ${s.running_project}` }
      }
      const latch = outputLatchMessage(s)
      return {
        runId: s.run_id,
        running: s.running && !latch,
        retainProblem: s.retain?.attention ?? null,
        alarm: [projectRuntimeError(s), latch].filter(Boolean).join(". ") || null,
        mode: s.mode?.kind,
        scanPeriodMs: s.scan_period_ms,
        unhealthyDevices: deviceProblems(s.device_health),
      }
    },
    history: async (vars, opts) => {
      checkProject()
      return fetchRuntimeHistory(vars, opts)
    },
    alarms: async runId => {
      checkProject()
      return fetchRuntimeAlarms(runId)
    },
    ackAlarm: async (id, runId) => {
      checkProject()
      return ackRuntimeAlarm(id, runId)
    },
  }
}
