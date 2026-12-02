export type OperationTarget = {
  project: string
  group: string
  instance: string
  rules_version: string
}

export type OperationParameters = {
  values: Record<string, string>
  encoded: Record<string, number>
}

export type OperationField = {
  id: string
  label: string
  unit: string
  counts_per_unit: number
  min_encoded: number
  max_encoded: number
}

export type OperationStatus =
  | "queued" | "sent" | "accepted" | "running" | "completed"
  | "protection_stopped" | "operator_stopped" | "cancelled" | "rejected"
  | "unknown" | "stop_confirmed" | "stop_unconfirmed"

export type OperationReceipt = {
  target: OperationTarget
  operation_id: string
  kind: "commit" | "start" | "stop"
  status: OperationStatus
  origin: string
  owner: string | null
  parameter_version: number | null
  stop_sequence: number | null
  parameters: OperationParameters | null
  issued_scan: number | null
  observed_scan: number | null
  plc_readback: { accepted_version: number; encoded: Record<string, number>; run_version: number; run_state: number; stop_seen: number; stop_feedback: boolean } | null
  detail: string
}

export type OperationView = {
  api_version: 1
  target: OperationTarget
  label: string
  members: string[]
  fields: OperationField[]
  lease_ms: number
  controller: { owner: string; origin: string; remaining_ms: number } | null
  fresh: boolean
  check_epoch: number
  plc: { scan: number; accepted_version: number } | null
  accepted: { version: number; parameters: OperationParameters; commit_id: string } | null
  armed: boolean
  commit_block: string | null
  start_block: string | null
  stop_required: boolean
  pending_stop: string | null
  recent: OperationReceipt[]
}

export type OperationCheck = {
  target: OperationTarget
  check_id: string
  based_on_version: number
  checked_scan: number
  check_epoch: number
  expires_in_ms: number
  parameters: OperationParameters
  commit_block: string | null
}

export type Command =
  | { action: "acquire"; lease: string; owner: string }
  | { action: "renew" | "release"; lease: string }
  | { action: "transfer"; lease: string; next_lease: string; owner: string }
  | { action: "check"; lease: string; values: Record<string, string> }
  | { action: "commit"; lease: string; check_id: string; operation_id: string }
  | { action: "start"; lease: string; accepted_version: number; operation_id: string }
  | { action: "stop"; operation_id: string }

export type OperationFetch = (path: string, init?: RequestInit) => Promise<Response>

export class OperationError extends Error {
  constructor(public status: number, public code: string | undefined, message: string) {
    super(message)
  }
}

export function sameTarget(left: OperationTarget, right: OperationTarget): boolean {
  return left.instance === right.instance && left.rules_version === right.rules_version &&
    left.project === right.project && left.group === right.group
}

export function operationClient(transport: OperationFetch, group: string) {
  const path = `/api/runtime/operations/${encodeURIComponent(group)}`

  async function request<T>(url: string, init?: RequestInit): Promise<T> {
    const response = await transport(url, { signal: AbortSignal.timeout(1800), ...init })
    if (response.ok) return response.json() as Promise<T>
    const body = await response.text()
    let problem: { code?: string; message?: string } | undefined
    try { problem = JSON.parse(body) } catch { /* use the plain response below */ }
    throw new OperationError(response.status, problem?.code, problem?.message || body || `HTTP ${response.status}`)
  }

  return {
    status: () => request<OperationView>(path),
    command: <T extends OperationView | OperationCheck | OperationReceipt>(target: OperationTarget, command: Command) =>
      request<T>(path, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ target, command }),
      }),
    receipt: (id: string) => request<OperationReceipt>(`${path}/receipts/${encodeURIComponent(id)}`),
  }
}
