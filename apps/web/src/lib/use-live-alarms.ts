import { useEffect, useMemo, useState } from "react"
import type { AlarmState } from "@/types/generated/AlarmState"

type Source = {
  alarms(runId?: string): Promise<AlarmState[]>
  ackAlarm(id: string, runId?: string): Promise<AlarmState>
}

type View = {
  alarms: AlarmState[]
  pollError: string | null
  ackError: string | null
  acking: string | null
  ack(id: string): void
}
const empty: View = { alarms: [], pollError: null, ackError: null, acking: null, ack() {} }

/** A new host, project or run invalidates the list and its ACK handler
 *  together, before the next render can offer a stale ACK. */
export function useLiveAlarms(source: Source | null, runId?: string, project?: string): View {
  const target = useMemo(() => ({ source, runId, project }), [source, runId, project])
  const [view, setView] = useState<View & { target: typeof target }>()
  useEffect(() => {
    const { source, runId } = target
    if (!source) return
    let disposed = false
    let revision = 0
    let timer: ReturnType<typeof setTimeout> | undefined
    let current: View = { ...empty, ack }
    function update(patch: Partial<View>) {
      if (disposed) return
      current = { ...current, ...patch }
      setView({ ...current, target })
    }
    async function ack(id: string) {
      if (disposed || !source || current.acking !== null) return
      revision++
      update({ acking: id, ackError: null })
      try {
        const result = await source.ackAlarm(id, runId)
        update({ alarms: current.alarms.map(a => a.id === id ? result : a) })
      } catch (error) {
        update({ ackError: `Acknowledge failed: ${String(error)}` })
      } finally {
        update({ acking: null })
      }
    }
    const poll = async () => {
      // A response that predates an ACK could otherwise bring the
      // previous unacknowledged state back on screen.
      const started = revision
      if (current.acking === null) {
        try {
          const alarms = await source.alarms(runId)
          if (started === revision) update({ alarms, pollError: null })
        } catch (error) {
          if (started === revision) update({ pollError: `Alarm status unavailable: ${String(error)}` })
        }
      }
      if (!disposed) timer = setTimeout(poll, 2000)
    }
    void poll()
    return () => {
      disposed = true
      clearTimeout(timer)
    }
  }, [target])
  return view?.target === target ? view : empty
}
