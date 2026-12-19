import { useEffect, useMemo, useState } from "react"
import type { AlarmState } from "@/types/generated/AlarmState"

type Source = {
  alarms(runId?: string): Promise<AlarmState[]>
  ackAlarm(id: string, runId?: string): Promise<AlarmState>
}

type View = {
  alarms: AlarmState[]
  loaded: boolean
  pollError: string | null
  ackError: string | null
  acking: string | null
  ack(id: string): void
}
const empty: View = { alarms: [], loaded: false, pollError: null, ackError: null, acking: null, ack() {} }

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
    let unconfirmed: string | null = null
    let timer: ReturnType<typeof setTimeout> | undefined
    let current: View = { ...empty, ack }
    function update(patch: Partial<View>) {
      if (disposed) return
      current = { ...current, ...patch }
      setView({ ...current, target })
    }
    async function refresh() {
      if (disposed || !source) return
      // A response that predates an ACK cannot restore a pending alarm.
      const started = revision
      try {
        const alarms = await source.alarms(runId)
        if (started !== revision) return
        if (unconfirmed && alarms.some(a => a.id === unconfirmed && a.acked)) unconfirmed = null
        update({ alarms, loaded: true, pollError: null, ackError: unconfirmed ? current.ackError : null })
      } catch (error) {
        if (started === revision) update({ pollError: `Alarm status unavailable: ${String(error)}` })
      }
    }
    async function ack(id: string) {
      if (disposed || !source || !current.loaded || current.pollError || current.acking !== null) return
      revision++
      unconfirmed = null
      update({ acking: id, ackError: null })
      try {
        const result = await source.ackAlarm(id, runId)
        update({ alarms: current.alarms.map(a => a.id === id ? result : a) })
      } catch (error) {
        // The ACK might have been applied before the reply was lost. Read
        // back before allowing another click. Never replay the command.
        unconfirmed = id
        update({ ackError: `Acknowledgement unconfirmed: ${String(error)}` })
        await refresh()
      } finally {
        update({ acking: null })
      }
    }
    const poll = async () => {
      if (current.acking === null) await refresh()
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
