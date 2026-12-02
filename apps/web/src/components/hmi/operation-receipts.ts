import { sameTarget, type OperationReceipt, type OperationTarget } from "./operation-client"

export type ReceiptWatch = {
  id: string
  target: OperationTarget
  receipt?: OperationReceipt
  lookupError?: "unavailable" | "unreachable"
}

type Attempt = ReceiptWatch & { sequence: number; transportError?: string }
export type OrdinaryAttempt = Attempt & { action: "commit" | "start" }
export type StopAttempt = Attempt & { action: "stop"; checkEpoch: number }
export type ReceiptWatches = {
  ordinary: OrdinaryAttempt | null
  stop: StopAttempt | null
  query: ReceiptWatch | null
}
export const emptyWatches: ReceiptWatches = { ordinary: null, stop: null, query: null }

export function receiptUuid(input: string): string {
  const id = input.startsWith("urn:uuid:") ? input.slice(9)
    : input.startsWith("{") && input.endsWith("}") ? input.slice(1, -1) : input
  if (/^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/i.test(id)) return id.toLowerCase()
  if (id === input && /^[0-9a-f]{32}$/i.test(id)) {
    return [id.slice(0, 8), id.slice(8, 12), id.slice(12, 16), id.slice(16, 20), id.slice(20)].join("-").toLowerCase()
  }
  return input
}

export function watchesReceipt(watch: ReceiptWatch, receipt: OperationReceipt): boolean {
  return watch.id === receipt.operation_id && sameTarget(watch.target, receipt.target) &&
    (!("action" in watch) || watch.action === receipt.kind)
}

// A POST reply, a status window and an individual GET can arrive in either order.
// In v1 a receipt only advances from queued to sent, optionally running, and then a final outcome.
function progress(receipt: OperationReceipt): number {
  if (receipt.status === "queued") return 0
  if (receipt.status === "sent") return 1
  if (receipt.status === "running") return 2
  return 3
}

export function receiptFinal(receipt?: OperationReceipt): boolean {
  return !!receipt && progress(receipt) === 3
}

function latestReceipt(known: OperationReceipt | undefined, incoming: OperationReceipt): OperationReceipt {
  if (!known || progress(incoming) > progress(known)) return incoming
  if (known.status === incoming.status &&
    (incoming.observed_scan ?? incoming.issued_scan ?? -1) > (known.observed_scan ?? known.issued_scan ?? -1)) return incoming
  return known
}

export function updateWatches(watches: ReceiptWatches, receipts: readonly OperationReceipt[]): ReceiptWatches {
  function update<T extends ReceiptWatch>(watch: T | null): T | null {
    if (!watch) return null
    const incoming = receipts.find((receipt) => watchesReceipt(watch, receipt))
    if (!incoming) return watch
    const receipt = latestReceipt(watch.receipt, incoming)
    return receipt === watch.receipt && !watch.lookupError ? watch : { ...watch, receipt, lookupError: undefined }
  }

  const ordinary = update(watches.ordinary)
  const stop = update(watches.stop)
  const query = update(watches.query)
  return ordinary === watches.ordinary && stop === watches.stop && query === watches.query
    ? watches : { ordinary, stop, query }
}

export function watchedReceipt(watches: ReceiptWatches, receipt: OperationReceipt): OperationReceipt {
  let latest = receipt
  for (const watch of Object.values(watches)) {
    if (watch?.receipt && watchesReceipt(watch, receipt)) latest = latestReceipt(watch.receipt, latest)
  }
  return latest
}
