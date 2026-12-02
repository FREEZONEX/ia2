import { useEffect, useMemo, useRef, useState } from "react"

import { Button } from "@/components/ui/button"
import { Input } from "@/components/ui/input"

import {
  OperationError,
  operationClient,
  sameTarget,
  type Command,
  type OperationCheck,
  type OperationFetch,
  type OperationParameters,
  type OperationReceipt,
  type OperationStatus,
  type OperationTarget,
  type OperationView,
} from "./operation-client"

const label: Record<OperationStatus, string> = {
  queued: "Queued",
  sent: "Sent · waiting for PLC",
  accepted: "PLC accepted",
  running: "Running",
  completed: "Completed",
  protection_stopped: "Protection stopped",
  operator_stopped: "Operator stopped",
  cancelled: "Cancelled before dispatch",
  rejected: "Rejected",
  unknown: "Result unknown",
  stop_confirmed: "Stop confirmed",
  stop_unconfirmed: "Stop unconfirmed",
}

function uuid(): string {
  const bytes = crypto.getRandomValues(new Uint8Array(16))
  bytes[6] = (bytes[6] & 15) | 64
  bytes[8] = (bytes[8] & 63) | 128
  const hex = Array.from(bytes, (b) => b.toString(16).padStart(2, "0")).join("")
  return `${hex.slice(0, 8)}-${hex.slice(8, 12)}-${hex.slice(12, 16)}-${hex.slice(16, 20)}-${hex.slice(20)}`
}

function pending(receipt?: OperationReceipt): boolean {
  return !receipt || receipt.status === "queued" || receipt.status === "sent"
}

type Attempt = { id: string; action: "commit" | "start" | "stop"; transportError?: string }

export function OperationPanel({ group, transport, blocked }: {
  group: string
  transport?: OperationFetch
  blocked?: string | null
}) {
  if (blocked || !transport) {
    return <p role="status" className="rounded-md border bg-card p-4">{blocked || "Operation controls are unavailable on this panel."}</p>
  }
  return <OperationControls group={group} transport={transport} />
}

function OperationControls({ group, transport }: { group: string; transport: OperationFetch }) {
  const client = useMemo(() => operationClient(transport, group), [transport, group])
  const target = useRef<OperationTarget | null>(null)
  const ticket = useRef(0)
  const busy = useRef(false)
  const stopSending = useRef(false)
  const [view, setView] = useState<OperationView | null>(null)
  const [disconnected, setDisconnected] = useState(false)
  const [lease, setLease] = useState<string | null>(null)
  const [owner, setOwner] = useState("Operator panel")
  const [handoff, setHandoff] = useState("")
  const [recipient, setRecipient] = useState("")
  const [draft, setDraft] = useState<Record<string, string>>({})
  const [check, setCheck] = useState<OperationCheck | null>(null)
  const [working, setWorking] = useState(false)
  const [failure, setFailure] = useState<string | null>(null)
  const [linkError, setLinkError] = useState<string | null>(null)
  const [ordinary, setOrdinary] = useState<Attempt | null>(null)
  const [stop, setStop] = useState<Attempt | null>(null)
  const [receiptId, setReceiptId] = useState("")
  const [found, setFound] = useState<OperationReceipt | null>(null)

  useEffect(() => {
    let disposed = false
    let timer: ReturnType<typeof setTimeout>
    async function poll() {
      try {
        const next = await client.status()
        if (disposed) return
        if (next.api_version !== 1) throw new Error("Unsupported operation API version.")
        if (target.current && !sameTarget(target.current, next.target)) {
          ticket.current++
          setDraft({})
          setCheck(null)
          setLease(null)
          setOrdinary(null)
          setStop(null)
          setFound(null)
          setFailure("Runtime changed. Review saved receipts and take control again.")
        }
        target.current = next.target
        setView(next)
        setDisconnected(false)
        setLinkError(null)
        setCheck((previous) => previous && next.plc?.accepted_version === previous.based_on_version && next.check_epoch === previous.check_epoch ? previous : null)
      } catch (error) {
        if (disposed) return
        ticket.current++
        setDisconnected(true)
        setCheck(null)
        setLease(null)
        setLinkError(error instanceof Error ? error.message : String(error))
      }
      if (!disposed) timer = setTimeout(poll, 300)
    }
    void poll()
    return () => {
      disposed = true
      ticket.current++
      clearTimeout(timer)
      target.current = null
    }
  }, [client])

  const leasePeriod = view?.lease_ms
  useEffect(() => {
    if (!lease || !leasePeriod) return
    let disposed = false
    let timer: ReturnType<typeof setTimeout>
    const delay = Math.max(100, Math.floor(leasePeriod / 3))
    async function renew(token: string) {
      const current = target.current
      if (!current || disposed) return
      try {
        await client.command(current, { action: "renew", lease: token })
      } catch {
        if (disposed) return
        ticket.current++
        setLease(null)
        setCheck(null)
        setFailure("Control session lost. Review the operation receipt before taking control again.")
        return
      }
      if (!disposed) timer = setTimeout(() => void renew(token), delay)
    }
    timer = setTimeout(() => void renew(lease), delay)
    return () => { disposed = true; clearTimeout(timer) }
  }, [client, lease, leasePeriod])

  useEffect(() => {
    if (!check) return
    const timer = setTimeout(() => setCheck(null), check.expires_in_ms)
    return () => clearTimeout(timer)
  }, [check])

  function invalidateCheck() {
    ticket.current++
    setCheck(null)
  }

  function active(version: number, requestedTarget: OperationTarget) {
    return version === ticket.current && target.current !== null && sameTarget(target.current, requestedTarget)
  }

  async function send(command: Command) {
    const current = target.current
    if (!current || busy.current || disconnected) return
    const request = ++ticket.current
    busy.current = true
    setWorking(true)
    setFailure(null)
    const attempt = command.action === "start" || command.action === "commit"
      ? { action: command.action, id: command.operation_id } as const : null
    if (attempt) setOrdinary(attempt)
    if (command.action === "commit") setCheck(null)

    try {
      if (command.action === "check") {
        setCheck(null)
        const checked = await client.command<OperationCheck>(current, command)
        if (active(request, current)) setCheck(checked)
      } else {
        await client.command(current, command)
        if (!active(request, current)) return
        if (command.action === "acquire" || command.action === "renew") {
          setLease(command.lease)
        } else if (command.action === "release" || command.action === "transfer") {
          setLease(null)
          setCheck(null)
        }
      }
    } catch (error) {
      if (!active(request, current)) return
      if (error instanceof OperationError && error.status < 500) {
        if (attempt) setOrdinary(null)
        setFailure(error.message)
        if (error.code === "lease_required") {
          setLease(null)
          setCheck(null)
        }
      } else {
        setLease(null)
        setCheck(null)
        if (attempt) {
          setOrdinary({ ...attempt, transportError: "No response from the runtime." })
        } else {
          setFailure("Operation link lost. Review the current controller before continuing.")
        }
      }
    } finally {
      busy.current = false
      setWorking(false)
    }
  }

  async function requestStop() {
    const current = target.current
    if (!current || stopSending.current) return
    stopSending.current = true
    invalidateCheck()
    setFailure(null)
    const attempt = { action: "stop", id: uuid() } as const
    setStop(attempt)
    try {
      await client.command<OperationReceipt>(current, { action: "stop", operation_id: attempt.id })
    } catch (error) {
      if (!target.current || !sameTarget(target.current, current)) return
      if (error instanceof OperationError && error.code === "stop_pending") {
        setStop(null)
        setFailure(error.message)
      } else {
        setStop({ ...attempt, transportError: error instanceof OperationError ? error.message : "No response from the runtime." })
      }
    } finally {
      stopSending.current = false
    }
  }

  async function findReceipt() {
    const current = target.current
    if (!current || !receiptId.trim()) return
    setFound(null)
    setFailure(null)
    try {
      const receipt = await client.receipt(receiptId.trim())
      if (target.current && sameTarget(target.current, current) && sameTarget(receipt.target, current)) {
        setFound(receipt)
      }
    } catch (error) {
      if (target.current && sameTarget(target.current, current)) {
        setFailure(error instanceof Error ? error.message : String(error))
      }
    }
  }

  if (!view) return <p role="status" className="rounded-md border bg-card p-4">{linkError || "Waiting for operation status…"}</p>

  const currentStop = view.recent.find((r) => r.kind === "stop")
  const localStop = stop && view.recent.find((r) => r.operation_id === stop.id)
  const stopping = !!view.pending_stop || (!!stop && pending(localStop || undefined))
  const localOrdinary = ordinary && view.recent.find((r) => r.operation_id === ordinary.id)
  const waiting = !!ordinary && pending(localOrdinary || undefined)
  const latestRun = view.recent.find((r) => r.kind === "start" && r.status === "running")
  const canSend = !disconnected && !working && (!waiting || localStop?.status === "stop_confirmed") && !stopping
  const checked = check && sameTarget(check.target, view.target) && check.based_on_version === view.plc?.accepted_version && check.check_epoch === view.check_epoch ? check : null
  const statusMessage = failure || (linkError && `Runtime unreachable. ${linkError}`)
  const notices = [
    statusMessage,
    stop && !localStop
      ? stop.transportError ? `Stop unconfirmed · ${stop.id}. ${stop.transportError}` : `Stop requested · ${stop.id}`
      : null,
    waiting && ordinary
      ? ordinary.transportError && !localOrdinary
        ? `Result unknown for ${ordinary.action} ${ordinary.id}. Find its receipt before retrying.`
        : `Waiting for ${ordinary.action} receipt · ${ordinary.id}`
      : null,
    view.stop_required ? "Stop confirmation required before another operation." : null,
  ].filter(Boolean)

  return (
    <section aria-label={view.label} className="flex h-full min-h-0 flex-col gap-4 overflow-y-auto rounded-md border border-border bg-card p-4 text-sm">
      <header className="sticky top-0 z-10 flex flex-wrap items-start justify-between gap-3 bg-card pb-1">
        <div className="min-w-0">
          <h2 className="text-lg font-semibold">{view.label}</h2>
          {view.members.length > 0 && <p className="text-muted-foreground">{view.members.join(" · ")}</p>}
          <p className="break-all text-xs text-muted-foreground" title={view.target.instance}>
            {view.target.project} · Runtime {view.target.instance.slice(0, 8)}
          </p>
        </div>
        <Button type="button" variant="destructive" className="min-h-11" onClick={() => void requestStop()}>
          Stop
        </Button>
      </header>

      <div className="flex flex-wrap items-center gap-2">
        <p className="mr-auto" aria-live="polite">
          {view.controller ? `Control: ${view.controller.owner}${lease ? " (this panel)" : ""}` : "Control available"}
        </p>
        {lease
          ? <Button type="button" variant="outline" disabled={working || disconnected} onClick={() => void send({ action: "release", lease })}>Release control</Button>
          : <>
              <Input aria-label="Controller label" className="w-44" value={owner} onChange={(e) => setOwner(e.target.value)} />
              <Button type="button" variant="outline" disabled={working || disconnected || !!view.controller || !owner.trim()}
                onClick={() => void send({ action: "acquire", lease: uuid(), owner: owner.trim() })}>Take control</Button>
            </>}
      </div>

      <div className="grid gap-4 lg:grid-cols-2">
        <fieldset className="min-w-0 space-y-2 rounded-md border p-3">
          <legend className="px-1 font-semibold">Draft parameters</legend>
          {view.fields.map((field) => (
            <label className="grid grid-cols-[minmax(6rem,1fr)_minmax(4rem,1fr)_3rem] items-center gap-2" key={field.id}>
              <span>{field.label}</span>
              <Input
                type="text" inputMode="decimal" value={draft[field.id] ?? ""} autoComplete="off"
                onChange={(e) => { invalidateCheck(); setDraft({ ...draft, [field.id]: e.target.value }) }}
                onKeyDown={(e) => { if (e.key === "Enter") { e.preventDefault(); e.currentTarget.blur() } }}
              />
              <span className="text-muted-foreground">{field.unit}</span>
            </label>
          ))}
          <div className="flex flex-wrap gap-2">
            <Button type="button" variant="outline" disabled={!lease || !canSend}
              onClick={() => lease && void send({ action: "check", lease, values: draft })}>Check parameters</Button>
            <Button type="button" disabled={!lease || !canSend || !checked || !!view.commit_block}
              onClick={() => lease && checked && void send({ action: "commit", lease, check_id: checked.check_id, operation_id: uuid() })}>Submit parameters</Button>
          </div>
          {checked && (
            <div role="status">
              <p>Check passed · PLC version {checked.based_on_version}, scan {checked.checked_scan}</p>
              <ParameterValues view={view} parameters={checked.parameters} />
            </div>
          )}
          {!view.stop_required && view.commit_block && <p className="text-muted-foreground">{view.commit_block}</p>}
        </fieldset>

        <div className="min-w-0 space-y-2 rounded-md border p-3">
          <h3 className="font-semibold">PLC accepted parameters</h3>
          {view.accepted ? (
            <div data-accepted-version={view.accepted.version}>
              <p>Version {view.accepted.version}{!view.fresh ? " · last verified" : ""}</p>
              <ParameterValues view={view} parameters={view.accepted.parameters} />
            </div>
          ) : <p className="text-muted-foreground">
            {view.plc && view.plc.accepted_version > 0
              ? `PLC reports version ${view.plc.accepted_version}. No matching submission receipt.`
              : "Waiting for a verified submission."}
          </p>}
          <Button type="button" className="min-h-11" disabled={!lease || !canSend || !!view.start_block || !view.armed || !view.accepted}
            onClick={() => lease && view.accepted && void send({
              action: "start", lease, accepted_version: view.accepted.version, operation_id: uuid(),
            })}>Start</Button>
          {!view.stop_required && !latestRun && view.start_block && <p className="text-muted-foreground">{view.start_block}</p>}
          {latestRun && (
            <div>
              <p className="font-medium">Running · active version {latestRun.parameter_version}</p>
              {latestRun.parameters && <ParameterValues view={view} parameters={latestRun.parameters} />}
            </div>
          )}
        </div>
      </div>

      {currentStop && <ReceiptLine receipt={currentStop} />}
      {notices.length > 0 && <div role="status" className="space-y-1 break-words text-warn">{notices.map((notice) => <p key={notice}>{notice}</p>)}</div>}

      <details open>
        <summary className="cursor-pointer font-medium">Operation receipts</summary>
        <ul className="mt-2 space-y-1">
          {view.recent.filter((r) => r.kind !== "stop").slice(0, 4).map((r) => <li key={r.operation_id}><ReceiptLine receipt={r} /></li>)}
        </ul>
        <form className="mt-2 flex flex-wrap items-center gap-2" onSubmit={(e) => { e.preventDefault(); void findReceipt() }}>
          <Input aria-label="Operation ID" className="max-w-80" value={receiptId} onChange={(e) => setReceiptId(e.target.value)} />
          <Button type="submit" size="sm" variant="outline" disabled={!receiptId.trim()}>Find receipt</Button>
        </form>
        {found && <div aria-label="Queried receipt" className="mt-2"><ReceiptLine receipt={found} /></div>}
      </details>

      <details>
        <summary className="cursor-pointer font-medium">Control handoff</summary>
        <div className="mt-2 flex flex-wrap items-center gap-2">
          <Input aria-label="Handoff UUID" className="max-w-80" value={handoff} onChange={(e) => setHandoff(e.target.value)} />
          {lease ? <>
            <Input aria-label="Recipient label" className="w-40" value={recipient} onChange={(e) => setRecipient(e.target.value)} />
            <Button type="button" variant="outline" disabled={!handoff.trim() || !recipient.trim() || !canSend}
              onClick={() => void send({ action: "transfer", lease, next_lease: handoff.trim(), owner: recipient.trim() })}>Transfer control</Button>
          </> : <>
            <Button type="button" variant="outline" onClick={() => setHandoff(uuid())}>Generate handoff UUID</Button>
            <Button type="button" variant="outline" disabled={!handoff.trim() || working || disconnected}
              onClick={() => void send({ action: "renew", lease: handoff.trim() })}>Receive control</Button>
          </>}
        </div>
      </details>
    </section>
  )
}

function ParameterValues({ view, parameters }: { view: OperationView; parameters: OperationParameters }) {
  return (
    <dl className="flex flex-wrap gap-x-3 gap-y-1 text-xs">
      {view.fields.map((field) => (
        <div className="flex gap-1" key={field.id}>
          <dt className="text-muted-foreground">{field.label}</dt>
          <dd className="font-mono">{parameters.values[field.id]} {field.unit}</dd>
        </div>
      ))}
    </dl>
  )
}

function ReceiptLine({ receipt }: { receipt: OperationReceipt }) {
  return (
    <div data-operation-id={receipt.operation_id} data-operation-status={receipt.status} className="break-words rounded border border-border px-2 py-1.5">
      <p className="font-medium" title={receipt.detail}>
        {receipt.status === "stop_confirmed" || receipt.status === "stop_unconfirmed"
          ? label[receipt.status]
          : `${receipt.kind === "commit" ? "Submit" : receipt.kind === "start" ? "Start" : "Stop"} · ${label[receipt.status]}`}
        {receipt.parameter_version !== null && ` · v${receipt.parameter_version}`}
      </p>
      <p className="break-all font-mono text-xs text-muted-foreground">{receipt.operation_id} · {receipt.origin}</p>
      {["rejected", "unknown", "stop_unconfirmed"].includes(receipt.status) && <p className="text-warn">{receipt.detail}</p>}
    </div>
  )
}
