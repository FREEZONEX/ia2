import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react"
import { Button } from "@/components/ui/button"
import { Dialog, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog"
import { clampNotice, confirmSummary, resolveActionWrite, type ResolvedWrite } from "@/lib/hmi-action"
import { canHostAction } from "@/lib/hmi-actions"
import { lookupVar, resolveOn } from "@/lib/hmi-binding"
import { findNode } from "@/lib/hmi-document"
import { liveFeedStore } from "@/state/live-feed"
import type { HmiAction } from "@/types/generated/HmiAction"
import type { HmiNode } from "@/types/generated/HmiNode"
import type { CanvasMode } from "./canvas-viewport"
import type { HmiHost, HmiRuntimeState } from "./host"
import { derivePanelHealth } from "./panel-health"
import type { LoadedHmi } from "./use-hmi-document"

/** `derivePanelHealth`'s failed-poll count for a one-shot read that just
 *  returned. The comms-lost verdict belongs to the alarm bar's repeated poll;
 *  a status we are holding in our hand cannot be unreachable. */
const STATUS_READ_JUST_SUCCEEDED = 0

/** Does any of this node's actions reach the plant? `nav` does not — it stays
 *  usable when writes are blocked, the same way it stays usable offline. */
export function nodeWrites(node: HmiNode): boolean {
  return Object.values(node.action).some((a) => a != null && a.kind !== "nav")
}

/** Refusal text for stale live data, naming the budget actually in force.
 *  That budget widens to cover a slow-cycle project's own scan cadence, so
 *  stating a bare "2 seconds" would be a lie on exactly the projects where
 *  the number matters. */
const staleFeedReason = (): string =>
  `No advancing live data within ${
    Math.round(liveFeedStore.getActionBudgetMs() / 100) / 10
  }s — action not sent`

type PendingConfirm = {
  nodeId: string
  action: HmiAction
  /** Resolved at request time — Confirm sends exactly this. */
  write: ResolvedWrite
  loaded: LoadedHmi
  path: string
  host: HmiHost
  viewGeneration: number
  runId?: string
  feedGeneration: number
  freshnessGeneration: number
  onDispatched?: () => void
  reportError: (message: string) => void
}

export type RequestHmiAction = (
  nodeId: string, action: HmiAction, value?: number, onDispatched?: () => void, sheet?: symbol,
) => void
export type HmiActionError = { nodeId: string; message: string; sheet?: symbol }

type ActionContext = {
  host: HmiHost
  path: string
  mode: CanvasMode
  loaded: LoadedHmi | null
  loadError: string | null
  isCurrentRevision: (revision: number) => boolean
}

export function useHmiActions(context: ActionContext) {
  const { host, path, mode, loaded } = context
  const [pending, setPending] = useState<PendingConfirm | null>(null)
  const [actionError, setActionError] = useState<HmiActionError | null>(null)
  useEffect(() => { setPending(null) }, [mode, path])

  // A status request can outlive the screen that started it. Recheck the
  // committed render, including a reload that has started but not finished.
  const actionContext = useRef(context)
  // A return to the same view cannot restore a check started before leaving it.
  const viewGeneration = useRef(0)
  useLayoutEffect(() => { viewGeneration.current++ }, [host, path, mode])
  // Published after commit, not during render: a render React throws away
  // (StrictMode's double pass, an interrupted concurrent render) would
  // otherwise leave this pointing at state that was never on screen.
  //
  // Publish the context before paint so a newly visible control immediately
  // uses its own document.
  useLayoutEffect(() => {
    actionContext.current = context
  })
  const mounted = useRef(false)
  const writing = useRef(false)
  useEffect(() => {
    mounted.current = true
    return () => { mounted.current = false }
  }, [])

  const checkWrite = useCallback((request: PendingConfirm) => {
    // First: a host that cannot deliver a write at all. Checked ahead of the
    // live-state gates so the operator gets the real reason rather than a
    // freshness message about a runtime this write would never reach.
    if (request.host.writesBlocked) throw new Error(request.host.writesBlocked)
    const current = actionContext.current
    if (!mounted.current || current.mode !== "operate" || current.host !== request.host ||
        viewGeneration.current !== request.viewGeneration ||
        current.path !== request.path || current.loaded !== request.loaded || current.loadError ||
        !current.isCurrentRevision(request.loaded.revision)) {
      throw new Error("Screen changed — request the action again")
    }
    if (request.feedGeneration !== liveFeedStore.getGeneration()) {
      throw new Error("Live connection or run changed — request the action again")
    }
    const fresh = liveFeedStore.getFreshSnapshot()
    if (!fresh) throw new Error(staleFeedReason())
    if (request.freshnessGeneration !== liveFeedStore.getFreshnessGeneration()) {
      throw new Error("Live data was interrupted — request the action again")
    }
    const node = findNode(request.loaded.doc.root, request.nodeId)
    if (!node || !canHostAction(node.type)) throw new Error("Control unavailable — action not sent")
    const enabled = node.bind["enable"]
    if (enabled !== undefined && !resolveOn(fresh, enabled)) {
      throw new Error("Control is no longer enabled — action not sent")
    }
    const variable = lookupVar(fresh, request.write.variable)
    if (variable?.access && variable.access !== "write") throw new Error("Variable no longer accepts writes")
    if (!variable || variable.type_name !== request.write.typeName) {
      throw new Error("Live variable or type changed — request the action again")
    }
  }, [])

  // Keep the value/type shown in the card; recheck permission to dispatch it.
  // Pulse reset remains one runtime-side request, never a browser timer.
  const performWrite = useCallback(async (request: PendingConfirm) => {
    if (writing.current) {
      request.reportError("Another action is awaiting a response — action not sent")
      return
    }
    writing.current = true
    let timer: ReturnType<typeof setTimeout> | undefined
    let status: HmiRuntimeState | undefined
    try {
      checkWrite(request)
      status = await Promise.race([
        request.host.runtimeState(),
        new Promise<never>((_, reject) => {
          timer = setTimeout(() => reject(new Error("Runtime status timed out — action not sent")), 2000)
        }),
      ])
      // Device health is deliberately NOT part of this gate. It is not a
      // property of the runtime, it is a property of ONE device, and the
      // panel cannot tell which device carries this variable — the edge
      // panel has no iomap at all. Blanket-refusing on any unhealthy device
      // took away every control, Stop included, because some unrelated
      // island dropped. The runtime scopes it to the mapping and reports
      // the caveat below; everything else here is genuinely runtime-wide.
      const state = status
      // Alarm blindness is a banner, not a gate, for the same reason: it
      // would take away every control, Stop included, at the moment an
      // operator most needs one. A feed that has really stopped is already
      // refused by the snapshot-freshness check below.
      const health = derivePanelHealth(
        { ...state, unhealthyDevices: [], alarmsBlind: null },
        STATUS_READ_JUST_SUCCEEDED,
      )
      if (health.kind !== "running") throw new Error(`${health.text} — action not sent`)
      checkWrite(request)
      const undelivered = await request.host.write(
        request.write.variable,
        request.write.value,
        request.write.typeName,
        request.action.kind === "pulse" ? request.action.ms : undefined,
        request.runId,
      )
      if (mounted.current) request.onDispatched?.()
      // A write that landed in the program but not on the bus is not a
      // failure and not a success — say exactly that, and never retry.
      if (undelivered && mounted.current) request.reportError(undelivered)
    } catch (e) {
      if (mounted.current) request.reportError(String(e))
    } finally {
      clearTimeout(timer)
      writing.current = false
      // Learn the cadence from this read — an IDE screen without an alarmbar
      // has no other poll — but only AFTER the decision. Moving the budget
      // between the two checkWrite calls would judge one action on two
      // different windows.
      if (status && mounted.current && actionContext.current.host === request.host) {
        liveFeedStore.setScanPeriodMs(status.scanPeriodMs, request.feedGeneration)
      }
    }
  }, [checkWrite])

  const requestAction = useCallback<RequestHmiAction>(
    (nodeId, action, value, onDispatched, sheet) => {
      if (mode !== "operate") return
      setActionError(null)
      // Retain the originating sheet through confirmation and asynchronous replies.
      const reportError = (message: string) => setActionError({ nodeId, message, sheet })
      if (action.kind === "nav") {
        try {
          host.nav(action.target)
        } catch (e) {
          reportError(String(e))
        }
        return
      }
      if (host.writesBlocked) {
        reportError(host.writesBlocked)
        return
      }
      const fresh = liveFeedStore.getFreshSnapshot()
      if (!fresh) {
        reportError(staleFeedReason())
        return
      }
      const res = resolveActionWrite(fresh, action, value)
      if (!res.ok) {
        reportError(res.reason)
        return
      }
      if (!loaded) return
      const request: PendingConfirm = {
        nodeId, action, write: res.write, loaded, path, host,
        viewGeneration: viewGeneration.current,
        runId: fresh.run_id,
        feedGeneration: liveFeedStore.getGeneration(),
        freshnessGeneration: liveFeedStore.getFreshnessGeneration(),
        onDispatched, reportError,
      }
      try {
        checkWrite(request)
      } catch (e) {
        reportError(String(e))
        return
      }
      const needsConfirm =
        "confirm" in action ? action.confirm : true
      if (needsConfirm) {
        setPending(request)
      } else {
        // A clamped no-confirm entry still writes — but never silently.
        const notice = clampNotice(res.write)
        if (notice) reportError(notice)
        void performWrite(request)
      }
    },
    [mode, host, loaded, path, checkWrite, performWrite],
  )

  const cancel = () => setPending(null)
  const confirm = () => {
    if (mode !== "operate" || !pending) return
    setPending(null)
    void performWrite(pending)
  }
  return { pending: mode === "operate" ? pending : null, actionError, requestAction, cancel, confirm }
}

export function HmiConfirmDialog({
  pending,
  onCancel,
  onConfirm,
}: {
  pending: PendingConfirm
  onCancel: () => void
  onConfirm: () => void
}) {
  const summary = confirmSummary(pending.action, pending.write)
  // The card interrupts the operator's flow, so their keyboard must
  // land IN it: focus starts on Cancel (the safe answer — Enter never
  // fires a plant write by accident) and Escape dismisses.
  const cancelRef = useRef<HTMLButtonElement | null>(null)
  const triggerRef = useRef(document.activeElement)
  return (
    <Dialog open onOpenChange={open => { if (!open) onCancel() }}>
      <DialogContent showCloseButton={false} className="sm:max-w-sm"
        onOpenAutoFocus={event => { event.preventDefault(); cancelRef.current?.focus() }}
        onCloseAutoFocus={event => {
          event.preventDefault()
          const trigger = triggerRef.current
          if (trigger instanceof HTMLElement && trigger.isConnected) trigger.focus()
        }}>
        <DialogTitle>Confirm action</DialogTitle>
        <DialogDescription className="break-words font-mono text-sm text-foreground">{summary}</DialogDescription>
        <div className="flex justify-end gap-2">
          <Button ref={cancelRef} variant="outline" className="min-h-11" onClick={onCancel}>Cancel</Button>
          <Button className="min-h-11" onClick={onConfirm}>Confirm</Button>
        </div>
      </DialogContent>
    </Dialog>
  )
}
