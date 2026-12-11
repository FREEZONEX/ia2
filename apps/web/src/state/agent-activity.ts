/**
 * Agent-takeover state bus.
 *
 * Sourced from the server's `AgentActivity` SSE events. Holds:
 *   - `active`     — is at least one agent session currently mid-flight
 *   - `command`    — what the latest agent announced ("pou create")
 *   - `session`    — stable id for one CLI process; used to tell
 *                    apart "one agent doing many commands" vs many
 *   - `recent`     — small ring of recent commands for the activity log
 *   - `localOverride` — when the user clicks "Take over", we ignore
 *                       agent activity for `OVERRIDE_MS` so the UI
 *                       doesn't keep snapping back. Best-effort, local
 *                       only — agents that genuinely care should
 *                       throttle themselves.
 *
 * Why a custom store and not React state in a provider: the takeover
 * overlay lives at app root and the per-pane consumers each want a
 * cheap subscription. A plain singleton with `useSyncExternalStore`
 * gives us O(1) reads in any component without prop-drilling and
 * without re-render storms.
 */

import { useSyncExternalStore } from "react"

export type AgentActivityState = {
  active: boolean
  command: string | null
  session: string | null
  /** Label of an explicit takeover session ("rebuilding tank
   * controller"). Set by `/api/agent/session/start`; takes
   * precedence over `command` in the IDE banner. `null` when the
   * activity is just a transient heartbeat. */
  sessionLabel: string | null
  /** Wall-clock ms at which we last received an event. */
  lastEventAt: number
  /**
   * Most recent commands the agent ran, newest first. We keep a small
   * tail so the user can read "what happened" without scrolling. Cap
   * at 8 — anything older shows up in the toast bus stream anyway.
   */
  recent: Array<{ command: string; ts: number }>
  /** ms-since-epoch until which we suppress the takeover overlay. */
  overrideUntil: number
}

const OVERRIDE_MS = 8_000

const initialState: AgentActivityState = {
  active: false,
  command: null,
  session: null,
  sessionLabel: null,
  lastEventAt: 0,
  recent: [],
  overrideUntil: 0,
}

type Listener = () => void

class AgentActivityStore {
  private state: AgentActivityState = initialState
  private listeners = new Set<Listener>()
  private overrideTimer: ReturnType<typeof setTimeout> | null = null

  getSnapshot = (): AgentActivityState => this.state

  subscribe = (listener: Listener): (() => void) => {
    this.listeners.add(listener)
    return () => {
      this.listeners.delete(listener)
    }
  }

  ingest(event: {
    active: boolean
    command?: string | null
    session?: string | null
    session_label?: string | null
  }): void {
    const now = Date.now()
    const command = event.command ?? null
    const session = event.session ?? null
    const sessionLabel = event.session_label ?? null
    // What goes into the "recent" tail: if a session is open, the
    // label IS the visible activity (it doesn't change per-command);
    // otherwise the per-command label is what the user sees.
    const recent =
      event.active && (sessionLabel || command)
        ? this.appendRecent(sessionLabel ?? command!, now)
        : this.state.recent
    this.state = {
      ...this.state,
      active: event.active,
      command,
      session,
      sessionLabel,
      lastEventAt: now,
      recent,
    }
    this.fire()
  }

  /** Clear live activity when the server SSE connection drops so a stale
   *  banner cannot remain stuck after a backend restart. */
  clear(): void {
    if (!this.state.active && !this.state.session && !this.state.command) return
    if (this.overrideTimer !== null) {
      clearTimeout(this.overrideTimer)
      this.overrideTimer = null
    }
    this.state = {
      ...this.state,
      active: false,
      command: null,
      session: null,
      sessionLabel: null,
      overrideUntil: 0,
    }
    this.fire()
  }

  /** User clicked "Take over" — hide the overlay for OVERRIDE_MS and
   *  schedule a repaint when the window expires even if no SSE arrives. */
  requestUserOverride(): void {
    if (this.overrideTimer !== null) clearTimeout(this.overrideTimer)
    this.state = {
      ...this.state,
      overrideUntil: Date.now() + OVERRIDE_MS,
    }
    this.fire()
    this.overrideTimer = setTimeout(() => {
      this.overrideTimer = null
      this.state = { ...this.state, overrideUntil: 0 }
      this.fire()
    }, OVERRIDE_MS + 50)
  }

  private appendRecent(command: string, ts: number): AgentActivityState["recent"] {
    // De-dupe consecutive identical commands so a burst of one
    // command doesn't fill the ring.
    const head = this.state.recent[0]
    if (head?.command === command && ts - head.ts < 800) {
      return this.state.recent
    }
    return [{ command, ts }, ...this.state.recent].slice(0, 8)
  }

  private fire(): void {
    this.listeners.forEach((l) => l())
  }
}

export const agentActivityStore = new AgentActivityStore()

/**
 * Banner activity text, derived strictly from the event payload. The
 * server labels every writer itself — `cs <command>` for heartbeat
 * announcements, `<op> — <origin> (self-declared)` / `<op>
 * (unattributed)` / `<op> — cs (no session)` for auto-attributed
 * writers — so the web renders labels verbatim and never invents a
 * `cs` prefix (ADR-0002: truthfulness on every surface; the old
 * hardcoded prefix claimed `cs` wrote things it never did).
 *
 * Most recent signal wins: an external writer's flash (`command`)
 * overrides the session label until the server's watchdog reverts it.
 */
export function activityLabel(
  s: Pick<AgentActivityState, "command" | "sessionLabel" | "recent">,
): string {
  return s.command ?? s.sessionLabel ?? s.recent[0]?.command ?? "working"
}

/**
 * React hook. Returns the effective takeover state — `active` is
 * `true` only when the server says so AND the user's override window
 * has expired. The raw `agentActive` is also exposed for the banner
 * which wants to show even during override (the user shouldn't lose
 * sight of the fact an agent is running).
 */
export function useAgentActivity(): AgentActivityState & {
  effectivelyActive: boolean
  overrideActive: boolean
} {
  const state = useSyncExternalStore(
    agentActivityStore.subscribe,
    agentActivityStore.getSnapshot,
    agentActivityStore.getSnapshot,
  )
  const overrideActive = state.overrideUntil > Date.now()
  return {
    ...state,
    overrideActive,
    effectivelyActive: state.active && !overrideActive,
  }
}
