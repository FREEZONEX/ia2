import { useEffect, useRef, useState } from "react"
import { fetchStoppedSnapshot } from "@/lib/api"
import type { RuntimeStatus } from "@/types/generated/RuntimeStatus"
import type { VarSnapshot } from "@/types/generated/VarSnapshot"

type Published = { project: string; runId: string; frame: VarSnapshot | null }

// Only Monitor may inspect a stopped frame. Putting it back in the shared
// feed could make historical values available to live HMI actions.
export function useStoppedSnapshot(
  project: string | undefined,
  live: VarSnapshot | null,
  running: boolean,
  runId: string | undefined,
  fault: RuntimeStatus | null,
) {
  const held = useRef<{ project: string; frame: VarSnapshot } | null>(null)
  useEffect(() => {
    if (project && live) held.current = { project, frame: live }
    else if (running || held.current?.project !== project) held.current = null
  }, [project, live, running])

  const [result, setResult] = useState<Published>()
  const stopped = !running && !live
  const count = fault?.scan_count
  const timestamp = fault?.last_snapshot_us
  useEffect(() => {
    if (!stopped || !project || !runId) {
      setResult(undefined)
      return
    }
    const frame = held.current?.project === project ? held.current.frame : null
    if (frame?.run_id === runId && (count == null ||
        (frame.scan_count === count && frame.timestamp_us === timestamp))) {
      setResult({ project, runId, frame })
      return
    }
    // No successful publication, or a normal Stop with no local sample.
    if (!count) {
      setResult(undefined)
      return
    }
    // A late reader can miss the final SSE message, or the entire run.
    const request = new AbortController()
    let retry: ReturnType<typeof setTimeout> | undefined
    const read = async () => {
      try {
        const frame = await fetchStoppedSnapshot(project, runId, request.signal)
        if (!request.signal.aborted) setResult({ project, runId, frame })
      } catch {
        if (request.signal.aborted) return
        if (retry === undefined) retry = setTimeout(read, 500)
        else setResult({ project, runId, frame: null })
      }
    }
    void read()
    return () => {
      clearTimeout(retry)
      request.abort()
    }
  }, [project, runId, stopped, count, timestamp])
  return stopped && result && result.project === project && result.runId === runId ? result.frame : undefined
}
