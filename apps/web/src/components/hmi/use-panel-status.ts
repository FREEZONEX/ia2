import { useCallback, useSyncExternalStore } from "react"
import { deviceProblems } from "@/lib/device-health"
import { liveFeedStore } from "@/state/live-feed"
import type { HmiHost, HmiRuntimeState } from "./host"
import { derivePanelHealth } from "./panel-health"

type Reading = { state: HmiRuntimeState | null; failedPolls: number; lastRunId?: string }
const waiting: Reading = { state: null, failedPolls: 0 }
const recheckMs = 200

// The header and all alarm bars on one host share a single read. Only
// display data is shared. A confirmed action still requests fresh status.
function watch(host: HmiHost) {
  const listeners = new Set<() => void>()
  let reading = waiting
  let disposed = false
  let busy = false
  let changed = false
  let earliest = 0
  let timer: ReturnType<typeof setTimeout> | undefined
  const interval = host.alarmSummaryOnly ? 10_000 : 2000

  function publish(next: Reading) {
    // Opening the live stream invalidates the health badge while we recheck
    // status. Keep the last identity for run-scoped reads during that gap.
    reading = { ...next, lastRunId: next.state ? next.state.runId ?? undefined : reading.lastRunId }
    listeners.forEach(notify => notify())
  }

  function schedule(idleMs = interval) {
    clearTimeout(timer)
    const delay = changed ? Math.max(0, earliest - performance.now()) : idleMs
    timer = setTimeout(read, delay)
  }

  async function read() {
    busy = true
    changed = false
    // Coalesce flapping links, even when several devices change together.
    earliest = performance.now() + recheckMs
    let nextPollMs = interval
    const generation = liveFeedStore.getGeneration()
    try {
      const state = await host.runtimeState()
      if (disposed || generation !== liveFeedStore.getGeneration()) return
      if (changed) {
        // A newer event superseded this reply. Keep a standing warning,
        // but don't leave a healthy indication up during sustained changes.
        if (derivePanelHealth(reading.state, reading.failedPolls).kind === "running") publish(waiting)
        return
      }
      liveFeedStore.setScanPeriodMs(state.scanPeriodMs, generation)
      // A brief fault can appear only in status, between two healthy
      // snapshots. Give the runtime time after the reply to update
      // its diagnostics. A slow response must not consume that wait.
      // A new live event still takes precedence in schedule().
      if (!host.alarmSummaryOnly) {
        const reported = JSON.stringify(state.unhealthyDevices ?? [])
        if (reported !== snapshotProblems
          && reported !== JSON.stringify(reading.state?.unhealthyDevices ?? [])) {
          nextPollMs = recheckMs
        }
      }
      publish({ state, failedPolls: 0 })
    } catch {
      if (disposed || generation !== liveFeedStore.getGeneration()) return
      earliest = performance.now() + interval
      publish({ state: reading.state, failedPolls: reading.failedPolls + 1 })
    } finally {
      busy = false
      if (!disposed) schedule(nextPollMs)
    }
  }

  // A snapshot is a hint to recheck status. It cannot clear a fault or
  // confirm a write. Compare only visible conditions, never poll counters.
  function problems() {
    return JSON.stringify(deviceProblems(liveFeedStore.getSnapshot()?.device_health))
  }
  let snapshotProblems = problems()
  let observedGeneration = liveFeedStore.getGeneration()
  function observe() {
    const next = problems()
    const current = liveFeedStore.getGeneration()
    if (snapshotProblems === next && observedGeneration === current) return
    snapshotProblems = next
    if (observedGeneration !== current) {
      observedGeneration = current
      publish({ state: null, failedPolls: reading.failedPolls })
    }
    changed = true
    if (!busy) schedule()
  }

  // Attached edge summaries use SSH and must keep their slow cadence.
  const unsubscribe = host.alarmSummaryOnly ? [] : [
    liveFeedStore.subscribeSnapshot(observe),
    liveFeedStore.subscribeConnected(observe),
  ]
  void read()
  return {
    get: () => reading,
    listen(notify: () => void) {
      listeners.add(notify)
      return () => {
        listeners.delete(notify)
        if (listeners.size) return
        disposed = true
        clearTimeout(timer)
        unsubscribe.forEach(stop => stop())
        feeds.delete(host)
      }
    },
  }
}

const feeds = new WeakMap<HmiHost, ReturnType<typeof watch>>()

export function usePanelStatus(host: HmiHost): Reading {
  const subscribe = useCallback((notify: () => void) => {
    let feed = feeds.get(host)
    if (!feed) {
      feed = watch(host)
      feeds.set(host, feed)
    }
    return feed.listen(notify)
  }, [host])
  return useSyncExternalStore(subscribe, () => feeds.get(host)?.get() ?? waiting)
}
