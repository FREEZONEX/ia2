import type { FailsafeStatus } from "@/types/generated/FailsafeStatus"
import type { RunTeardown } from "@/types/generated/RunTeardown"
import type { RuntimeStatus } from "@/types/generated/RuntimeStatus"

type OutputLatchStatus = {
  teardown?: RunTeardown
  watchdog_tripped?: boolean | null
  latch_reason?: string | null
  failsafe_status?: FailsafeStatus | null
}

// last_error follows the global slot. A VM trap in a different project
// does not describe this screen. Device cleanup still concerns the host.
export function projectRuntimeError(status: RuntimeStatus): string | null {
  const stopped = status.teardown
  if (stopped && status.project && stopped.project !== status.project) {
    return stopped.error ? `Shutdown in ${stopped.project}: ${stopped.error}` : null
  }
  return status.last_error
}

/** A successful adapter call says nothing about a frame or physical output. */
export function failsafeDetail(report: FailsafeStatus | null | undefined): string {
  if (!report) return "Failsafe acknowledgement unavailable; output state is unconfirmed."
  const parts: string[] = []
  if (report.pending.length > 0) parts.push(`Pending: ${report.pending.join(", ")}`)
  if (report.unconfirmed.length > 0) {
    parts.push(`Unconfirmed: ${report.unconfirmed.map(({ device, error }) => `${device} (${error})`).join("; ")}`)
  }
  if (report.acknowledged.length > 0) {
    parts.push(`Adapter acknowledgements: ${report.acknowledged.join(", ")}`)
  }
  if (parts.length === 0) parts.push("No device acknowledgements in the report")
  return `${parts.join(". ")}. Adapter acknowledgements do not confirm wire or physical outputs.`
}

/** `watchdog_tripped` inhibits the normal output phase; it is not confirmation.
 *  Also surface a report during a skewed poll that has not seen the latch yet. */
export function outputLatchMessage(status: OutputLatchStatus): string | null {
  const stopped = status.teardown
  if (stopped?.pending) return `Waiting for device shutdown in ${stopped.project}`
  if (stopped?.watchdog_tripped) {
    const reason = stopped.latch_reason ?? "unknown reason"
    return `Outputs were inhibited before shutdown in ${stopped.project} (${reason}). ${failsafeDetail(stopped.failsafe_status)}`
  }
  if (stopped?.error) {
    // last_error already includes the failed adapter and the reason.
    return `Verify the physical outputs of ${stopped.project} independently.`
  }
  if (!status.watchdog_tripped && !status.failsafe_status) return null
  const reason = status.watchdog_tripped
    ? status.latch_reason
      ? `Normal output phase inhibited — ${status.latch_reason}`
      : "Watchdog tripped — normal output phase inhibited"
    : "Failsafe report"
  return `${reason}. ${failsafeDetail(status.failsafe_status)}`
}
