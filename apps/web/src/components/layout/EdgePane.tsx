import { Table } from "@/components/ui/table"
import {
  Activity,
  AlertCircle,
  CheckCircle2,
  Cpu,
  Gauge,
  Link2,
  Link2Off,
  Loader2,
  Network,
  Pause,
  Pin,
  PinOff,
  Play,
  RefreshCw,
  Rocket,
  Save,
  ScrollText,
  StepForward,
} from "@/components/ui/icons"
import { useCallback, useEffect, useRef, useState } from "react"

import { ScanOverruns, useScanOverruns } from "./ScanOverruns"
import { StatusBadge } from "@/components/ui/badge"
import { Button } from "@/components/ui/button"
import { EnumSelect } from "@/components/ui/enum-select"
import { ErrorBox } from "@/components/ui/error-box"
import { Field } from "@/components/ui/field"
import { Input } from "@/components/ui/input"
import { NumberCell } from "@/components/ui/number-cell"
import { canWriteMonitorType, monitorWriteValue } from "./monitor-values"
import { encodeForWrite } from "@/lib/write-encoding"
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs"
import { PaneHeader } from "@/components/ui/pane-header"
import { EmptyState } from "@/components/ui/empty-state"
import { Label } from "@/components/ui/label"
import {
  deployEdge,
  discoverEdge,
  edgeRuntimeOp,
  fetchEdgeLogs,
  fetchEdge,
  fetchEdgeStatus,
  fetchEdgeSystem,
  probeEdge,
  type DeviceReport,
  type EdgeStatus,
  type EdgeSystem,
} from "@/lib/api"
import { deployOutcome } from "@/lib/deploy-outcome"
import { useRuntime } from "@/state/runtime"
import { DocumentReloadButton, type SaveDocument, useDocumentDraft } from "@/lib/use-document-draft"
import type { DeployReport } from "@/types/generated/DeployReport"
import type { Edge } from "@/types/generated/Edge"
import type { EdgeProbe } from "@/types/generated/EdgeProbe"
import { outputLatchMessage } from "@/lib/output-latch"
import { edgeReach } from "@/lib/edge-reach"

type EdgeTab = "config" | "logs" | "discover" | "system" | "debug"

export function EdgePane() {
  const {
    currentEdge,
    attached,
    saveEdge,
    attachEdge,
    detachEdge,
  } = useRuntime()

  if (!currentEdge) {
    return (
      <main className="ia2-pane">
        <PaneHeader title="Edges" description="Deploy and monitor remote controllers" />
        <EmptyState title="Select an edge" description="Choose an edge in the project tree to configure its connection or inspect its runtime." />
      </main>
    )
  }

  return (
    <main className="ia2-pane">
      <Editor
        key={currentEdge.name}
        edge={currentEdge}
        attached={attached?.name === currentEdge.name}
        onSave={saveEdge}
        onAttach={() => attachEdge(currentEdge)}
        onDetach={detachEdge}
      />
    </main>
  )
}

function Editor({
  edge,
  attached,
  onSave,
  onAttach,
  onDetach,
}: {
  edge: Edge
  attached: boolean
  onSave: SaveDocument<Edge>
  onAttach: () => Promise<void>
  onDetach: () => Promise<void>
}) {
  const { draft, setDraft, dirty, conflict, reload, save: saveDraft } = useDocumentDraft(edge, edge.name, "the edge configuration")
  const [tab, setTab] = useState<EdgeTab>("config")
  const [probe, setProbe] = useState<EdgeProbe | null>(null)
  const [probing, setProbing] = useState(false)
  const [deploying, setDeploying] = useState(false)
  const [saving, setSaving] = useState(false)
  const [attachmentPending, setAttachmentPending] = useState(false)
  const [deployLog, setDeployLog] = useState<DeployReport | null>(null)
  const [deployError, setDeployError] = useState<string | null>(null)
  const mountedRef = useRef(true)
  const inFlight = useRef<AbortController | null>(null)
  useEffect(() => {
    mountedRef.current = true
    return () => {
      mountedRef.current = false
      inFlight.current?.abort()
    }
  }, [])

  const probeNow = useCallback(async (interactive = true) => {
    if (!interactive && inFlight.current) return
    inFlight.current?.abort()
    const request = new AbortController()
    inFlight.current = request
    if (interactive) setProbing(true)
    try {
      const next = await probeEdge(edge.name, request.signal)
      if (!request.signal.aborted) setProbe(next)
    } catch (e) {
      if (request.signal.aborted) return
      setProbe({
        reachable: false,
        scan_count: null,
        uptime_secs: null,
        runtime_version: null,
        fieldbus_healthy: null,
        unhealthy_devices: [],
        watchdog_tripped: null,
        latch_reason: null,
        failsafe_status: null,
        fault: null,
        snapshot_tap: null,
        supervision: null,
        error: String(e),
      })
    } finally {
      if (inFlight.current === request) {
        inFlight.current = null
        if (!request.signal.aborted) setProbing(false)
      }
    }
  }, [edge.name])

  // An attachment event or a notes edit can produce a fresh Edge object
  // with the same target. Keep its probe until the endpoint itself changes.
  useEffect(() => {
    setProbe(null)
    setDeployLog(null)
    setDeployError(null)
    void probeNow()
    const timer = setInterval(() => void probeNow(false), 10_000)
    return () => {
      clearInterval(timer)
      inFlight.current?.abort()
    }
  }, [probeNow, edge.host, edge.ssh_port, edge.ssh_user, edge.runtime_port])

  const handleSave = useCallback(async () => {
    if (saving || !dirty) return
    setSaving(true)
    try {
      await saveDraft(onSave)
    } catch {
      /* provider displays the error */
    } finally {
      setSaving(false)
    }
  }, [saving, dirty, onSave, saveDraft])

  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (!(event.metaKey || event.ctrlKey) || event.key.toLowerCase() !== "s") return
      if (document.querySelector('[role="dialog"], [role="alertdialog"]')) return
      if ((event.target as Element | null)?.closest?.('[aria-label="Monitor"]')) return
      event.preventDefault()
      if (dirty) void handleSave()
    }
    window.addEventListener("keydown", onKey, true)
    return () => window.removeEventListener("keydown", onKey, true)
  }, [dirty, handleSave])

  const update = (patch: Partial<Edge>) => setDraft({ ...draft, ...patch })

  const changeAttachment = async () => {
    if (attachmentPending) return
    setAttachmentPending(true)
    try {
      if (attached) await onDetach()
      else await onAttach()
    } finally {
      if (mountedRef.current) setAttachmentPending(false)
    }
  }

  const deploy = async () => {
    if (!confirm(
      `Deploy this project to ${edge.host}?\n` +
        `The runtime will be restarted; the previous version is kept for rollback.`,
    )) {
      return
    }
    setDeploying(true)
    setDeployError(null)
    setDeployLog(null)
    try {
      const report = await deployEdge(edge)
      if (!mountedRef.current) return
      setDeployLog(report)
      // Re-probe so the user sees the new uptime + scan count climb.
      await probeNow()
    } catch (e) {
      if (mountedRef.current) setDeployError(String(e))
    } finally {
      if (mountedRef.current) setDeploying(false)
    }
  }

  return (
    <>
      <PaneHeader
        title={<span title={edge.name}>{edge.name}</span>}
        description={<span className="font-mono" title={edge.host}>{edge.host}</span>}
        meta={<><ReachBadge probe={probe} probing={probing} />{dirty && <span className="text-warn">Unsaved changes</span>}</>}
        actions={<>
          <DocumentReloadButton saving={saving} reload={() => reload(() => fetchEdge(edge.name))} conflict={conflict} />
          <Button size="sm" disabled={!dirty || saving} aria-busy={saving} onClick={() => void handleSave()}><Save className="size-4" />{saving ? "Saving…" : "Save changes"}</Button></>}
      />

      <Tabs value={tab} onValueChange={value => setTab(value as EdgeTab)}>
        <EdgeTabs />

      <TabsContent value="config" className="space-y-6 overflow-auto px-4 py-4 md:px-6">
        <section>
          <div className="mb-3 text-xs font-medium text-muted-foreground">
            Connection
          </div>
          <div className="ia2-field-grid">
            <Field label="SSH host / alias">
              <Input
                value={draft.host}
                onChange={(e) => update({ host: e.target.value })}
                placeholder="line1.lan or production-line-1"
              />
            </Field>
            <Field label="SSH port">
              <NumberCell
                min={1}
                max={65535}
                fallback={22}
                value={draft.ssh_port}
                onChange={(n) => update({ ssh_port: n })}
              />
            </Field>
            <Field label="SSH user (optional)">
              <Input
                value={draft.ssh_user}
                placeholder="(default — from ~/.ssh/config)"
                onChange={(e) => update({ ssh_user: e.target.value })}
              />
            </Field>
            <Field label="Runtime port (loopback on edge)">
              <NumberCell
                min={1}
                max={65535}
                fallback={13001}
                value={draft.runtime_port}
                onChange={(n) => update({ runtime_port: n })}
              />
            </Field>
            <Field label="Install dir on edge">
              <Input
                value={draft.install_dir}
                onChange={(e) => update({ install_dir: e.target.value })}
              />
            </Field>
          </div>
          <p className="mt-3 max-w-2xl text-xs text-muted-foreground">
            What runs on this edge is the project's <span className="font-mono">tasks.toml</span>{" "}
            (every PROGRAM instance declared there, on its bound task) — not a
            single POU. Edit the Tasks pane to change the schedule.
          </p>
        </section>

        <section>
          <Label htmlFor="edge-notes" className="text-xs text-muted-foreground">
            Notes
          </Label>
          <textarea
            id="edge-notes"
            value={draft.notes}
            onChange={(e) => update({ notes: e.target.value })}
            placeholder="Free-form: production line 1, hardware revision, on-site contacts…"
            rows={3}
            className="mt-1.5 block w-full max-w-2xl resize-y rounded-md border border-border bg-background px-2 py-1.5 text-[13px] placeholder:text-muted-foreground"
          />
        </section>

        <section>
          <div className="mb-3 text-xs font-medium text-muted-foreground">
            Actions
          </div>
          <div className="flex flex-wrap gap-2">
            <Button size="sm" variant="outline" onClick={() => void probeNow()} disabled={probing}>
              {probing ? (
                <Loader2 className="mr-1.5 size-3 animate-spin" />
              ) : (
                <Activity className="mr-1.5 size-3" />
              )}
              Probe now
            </Button>
            <Button
              size="sm"
              variant="default"
              onClick={deploy}
              disabled={deploying || dirty}
              title={
                dirty
                  ? "Save changes before deploying"
                  : "Bundle the project (+ runtime binary if locally built) and push to the edge"
              }
            >
              {deploying ? (
                <Loader2 className="mr-1.5 size-3 animate-spin" />
              ) : (
                <Rocket className="mr-1.5 size-3" />
              )}
              Deploy
            </Button>
            {attached ? (
              <Button
                size="sm"
                variant="outline"
                onClick={() => void changeAttachment()}
                disabled={attachmentPending}
                className="border-highlight/40 text-highlight"
              >
                <Link2Off className="mr-1.5 size-3" />
                {attachmentPending ? "Detaching…" : "Detach"}
              </Button>
            ) : (
              <Button
                size="sm"
                variant="outline"
                onClick={() => void changeAttachment()}
                disabled={dirty || probe?.reachable !== true || attachmentPending}
                title={
                  dirty ? "Save changes before attaching" : probe?.reachable
                    ? "Open SSH port-forward and stream live variables from the edge runtime"
                    : "Edge unreachable — probe first"
                }
              >
                <Link2 className="mr-1.5 size-3" />
                {attachmentPending ? "Attaching…" : "Attach"}
              </Button>
            )}
          </div>
        </section>

        <section>
          <div className="mb-3 text-xs font-medium text-muted-foreground">
            Runtime status
          </div>
          {probe ? (
            <StatusGrid probe={probe} />
          ) : (
            <p className="text-xs text-muted-foreground">
              Probing… (or click <span className="font-mono">Probe now</span>)
            </p>
          )}
          {attached && (
            <div className="mt-3 inline-flex items-center gap-1.5 rounded-md border border-highlight/30 bg-highlight/10 px-2 py-1 text-[12px] text-highlight">
              <Link2 className="size-3" />
              IDE is attached — Monitor and Variables panes are now showing
              live data from this edge.
            </div>
          )}
        </section>

        {(deployLog || deployError) && (
          <section>
            <div className="mb-2 text-xs font-medium text-muted-foreground">
              Last deploy
            </div>
            {deployError ? (
              <ErrorBox className="max-w-full p-3 text-xs">{deployError}</ErrorBox>
            ) : deployLog ? (
              <div>
                <DeployVerdict report={deployLog} />
                <pre className="max-h-64 max-w-full overflow-auto rounded-md border border-border bg-muted/40 p-3 text-xs text-muted-foreground">
                  {deployLog.log}
                </pre>
              </div>
            ) : null}
          </section>
        )}
      </TabsContent>
      <TabsContent value="logs" className="flex flex-col"><LogsPanel name={edge.name} /></TabsContent>
      <TabsContent value="discover" className="flex flex-col"><DiscoverPanel name={edge.name} /></TabsContent>
      <TabsContent value="system" className="flex flex-col"><SystemPanel name={edge.name} /></TabsContent>
      <TabsContent value="debug" className="flex flex-col"><DebugPanel key={edge.name} name={edge.name} /></TabsContent>
      </Tabs>
    </>
  )
}

function EdgeTabs() {
  const tabs: [EdgeTab, string, React.ComponentType<{ className?: string }>][] = [
    ["config", "Config", Save],
    ["logs", "Logs", ScrollText],
    ["discover", "Discover", Network],
    ["system", "System", Cpu],
    ["debug", "Debug", Gauge],
  ]
  return <TabsList aria-label="Edge views">
    {tabs.map(([id, label, Icon]) => <TabsTrigger key={id} value={id}><Icon />{label}</TabsTrigger>)}
  </TabsList>
}

/** Live edge-runtime log — polls GET /logs every 2s. */
function LogsPanel({ name }: { name: string }) {
  const [lines, setLines] = useState<string[]>([])
  const [error, setError] = useState<string | null>(null)
  const [paused, setPaused] = useState(false)
  const pausedRef = useRef(false)
  pausedRef.current = paused
  useEffect(() => {
    let cancelled = false
    let timer: ReturnType<typeof setTimeout> | null = null
    const tick = async () => {
      if (!cancelled && !pausedRef.current) {
        try {
          const r = await fetchEdgeLogs(name, 400)
          if (!cancelled) {
            setLines(r.lines)
            setError(null)
          }
        } catch (e) {
          if (!cancelled) setError(String(e))
        }
      }
      if (!cancelled) timer = setTimeout(() => void tick(), 2000)
    }
    void tick()
    return () => {
      cancelled = true
      if (timer !== null) clearTimeout(timer)
    }
  }, [name])
  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <div className="flex items-center justify-between border-b border-border px-3 py-1.5 text-xs text-muted-foreground">
        <span className="font-mono">Runtime log · updates every 2 seconds</span>
        <button
          onClick={() => setPaused((p) => !p)}
          className="rounded border border-border px-1.5 py-0.5 hover:text-foreground"
        >
          {paused ? "Resume" : "Pause"}
        </button>
      </div>
      {error && (
        <div className="border-b border-destructive/30 bg-destructive/5 px-3 py-1.5 text-xs text-destructive">
          {error}
        </div>
      )}
      <pre className="flex-1 overflow-auto whitespace-pre-wrap break-all bg-muted/20 p-3 font-mono text-xs leading-relaxed">
        {lines.length ? lines.join("\n") : "(no log lines yet)"}
      </pre>
    </div>
  )
}

/** Per-device connect status + discovered EtherCAT topology (GET /discover). */
function DiscoverPanel({ name }: { name: string }) {
  const [devs, setDevs] = useState<DeviceReport[] | null>(null)
  const [loading, setLoading] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const reqSeqRef = useRef(0)
  const load = useCallback(async () => {
    const seq = ++reqSeqRef.current
    setLoading(true)
    setError(null)
    try {
      const next = await discoverEdge(name)
      if (seq === reqSeqRef.current) setDevs(next)
    } catch (e) {
      if (seq === reqSeqRef.current) setError(String(e))
    } finally {
      if (seq === reqSeqRef.current) setLoading(false)
    }
  }, [name])
  useEffect(() => {
    void load()
    return () => {
      reqSeqRef.current++
    }
  }, [load])
  return (
    <div className="flex-1 space-y-4 overflow-auto p-4">
      <div className="flex items-center justify-between">
        <span className="text-xs text-muted-foreground">
          Bus discovery
        </span>
        <Button size="sm" variant="outline" onClick={() => void load()} disabled={loading}>
          {loading ? (
            <Loader2 className="mr-1.5 size-3 animate-spin" />
          ) : (
            <RefreshCw className="mr-1.5 size-3" />
          )}
          Scan
        </Button>
      </div>
      {error && <ErrorBox>{error}</ErrorBox>}
      {devs?.map((d) => (
        <div key={d.name} className="overflow-hidden rounded-md border border-border">
          <div className="flex items-center gap-2 border-b border-border bg-muted/30 px-3 py-2 text-[13px]">
            {d.connected ? (
              <CheckCircle2 className="size-3.5 text-highlight" />
            ) : (
              <AlertCircle className="size-3.5 text-destructive" />
            )}
            <span className="font-mono">{d.name}</span>
            <span className="rounded border border-border px-1.5 py-0.5 font-mono text-xs text-muted-foreground">
              {d.protocol}
            </span>
            {!d.connected && d.error && (
              <span
                className="truncate text-xs text-destructive"
                title={d.error}
              >
                {d.error}
              </span>
            )}
          </div>
          {d.connected &&
            (d.slaves.length ? (
              <div className="min-w-0 overflow-x-auto">
                <Table className="ia2-table w-full min-w-[640px]">
                  <thead>
                    <tr className="text-left text-xs text-muted-foreground">
                      <th className="px-3 py-1 font-medium">#</th>
                      <th className="py-1 font-medium">Name</th>
                      <th className="py-1 font-medium">Vendor</th>
                      <th className="py-1 font-medium">Product</th>
                      <th className="py-1 font-medium">In</th>
                      <th className="py-1 pr-3 font-medium">Out</th>
                    </tr>
                  </thead>
                  <tbody className="font-mono">
                    {d.slaves.map((s) => (
                      <tr key={s.index} className="border-t border-border/50">
                        <td className="px-3 py-1">{s.index}</td>
                        <td className="py-1">{s.name}</td>
                        <td className="py-1">
                          0x{s.vendor_id.toString(16).padStart(8, "0")}
                        </td>
                        <td className="py-1">
                          0x{s.product_id.toString(16).padStart(8, "0")}
                        </td>
                        <td className="py-1">{s.input_bytes}B</td>
                        <td className="py-1 pr-3">{s.output_bytes}B</td>
                      </tr>
                    ))}
                  </tbody>
                </Table>
              </div>
            ) : (
              <div className="px-3 py-2 text-xs text-muted-foreground">
                no slaves on the bus
              </div>
            ))}
        </div>
      ))}
      {devs && devs.length === 0 && (
        <div className="text-xs text-muted-foreground">no devices in project</div>
      )}
    </div>
  )
}

/** Edge interfaces / serial ports / arch (GET /system). */
function SystemPanel({ name }: { name: string }) {
  const [sys, setSys] = useState<EdgeSystem | null>(null)
  const [loading, setLoading] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const reqSeqRef = useRef(0)
  const load = useCallback(async () => {
    const seq = ++reqSeqRef.current
    setLoading(true)
    setError(null)
    try {
      const next = await fetchEdgeSystem(name)
      if (seq === reqSeqRef.current) setSys(next)
    } catch (e) {
      if (seq === reqSeqRef.current) setError(String(e))
    } finally {
      if (seq === reqSeqRef.current) setLoading(false)
    }
  }, [name])
  useEffect(() => {
    void load()
    return () => {
      reqSeqRef.current++
    }
  }, [load])
  return (
    <div className="flex-1 space-y-4 overflow-auto p-4">
      <div className="flex items-center justify-between">
        <span className="text-xs text-muted-foreground">
          System
          {sys && (
            <span className="ml-1 font-mono normal-case lowercase">
              · {sys.os}/{sys.arch}
            </span>
          )}
        </span>
        <Button size="sm" variant="outline" onClick={() => void load()} disabled={loading}>
          {loading ? (
            <Loader2 className="mr-1.5 size-3 animate-spin" />
          ) : (
            <RefreshCw className="mr-1.5 size-3" />
          )}
          Refresh
        </Button>
      </div>
      {error && <ErrorBox>{error}</ErrorBox>}
      {sys && (
        <>
          <div>
            <div className="mb-1.5 text-xs text-muted-foreground">
              Network interfaces (pick one for an EtherCAT nic)
            </div>
            <div className="overflow-hidden rounded-md border border-border">
              <div className="min-w-0 overflow-x-auto">
                <Table className="ia2-table w-full min-w-[640px]">
                  <tbody className="font-mono">
                    {sys.nics.map((n) => (
                      <tr key={n.name} className="border-b border-border/50 last:border-0">
                        <td className="px-3 py-1.5">{n.name}</td>
                        <td className="py-1.5 text-muted-foreground">{n.operstate}</td>
                        <td className="py-1.5">
                          {n.carrier ? (
                            <span className="text-highlight">
                              carrier
                            </span>
                          ) : (
                            <span className="text-muted-foreground">no-carrier</span>
                          )}
                        </td>
                        <td className="py-1.5 pr-3 text-muted-foreground">{n.mac}</td>
                      </tr>
                    ))}
                  </tbody>
                </Table>
              </div>
            </div>
          </div>
          <div>
            <div className="mb-1.5 text-xs text-muted-foreground">
              Serial ports (pick one for a Modbus RTU device)
            </div>
            {sys.serial_ports.length ? (
              <ul className="space-y-0.5 font-mono text-xs">
                {sys.serial_ports.map((p) => (
                  <li key={p} className="rounded border border-border px-2 py-1">
                    {p}
                  </li>
                ))}
              </ul>
            ) : (
              <div className="text-xs text-muted-foreground">(none detected)</div>
            )}
          </div>
        </>
      )}
    </div>
  )
}

/** Online-debug control for the edge: mode + Pause/Resume/Step + live
 *  variables with force/unforce. Drives the same server-proxy routes as
 *  `cs runtime --edge` (/api/edges/{name}/runtime/{op} + /status). */
function DebugPanel({ name }: { name: string }) {
  const [status, setStatus] = useState<EdgeStatus | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [busy, setBusy] = useState(false)
  const [forceVar, setForceVar] = useState("")
  const [forceVal, setForceVal] = useState("")

  const { observation, observe } = useScanOverruns()
  const issuedPoll = useRef(0)
  const appliedPoll = useRef(0)
  const currentRun = useRef<string | undefined>(undefined)
  const refresh = useCallback(async () => {
    const poll = ++issuedPoll.current
    try {
      const next = await fetchEdgeStatus(name)
      if (poll <= appliedPoll.current) return
      appliedPoll.current = poll
      if (next.run_id !== currentRun.current) {
        currentRun.current = next.run_id
        setForceVar("")
        setForceVal("")
      }
      setStatus(next)
      observe(next, `${name}/${next.run_id ?? next.runtime_id ?? next.project}`)
      setError(null)
    } catch (e) {
      if (poll <= appliedPoll.current) return
      appliedPoll.current = poll
      observe(null)
      setStatus(null)
      setError(String(e))
    }
  }, [name, observe])
  useEffect(() => {
    let cancelled = false
    let timer: ReturnType<typeof setTimeout> | null = null
    setStatus(null)
    observe(null)
    const tick = async () => {
      await refresh()
      if (!cancelled) timer = setTimeout(() => void tick(), 1500)
    }
    void tick()
    return () => {
      cancelled = true
      if (timer !== null) clearTimeout(timer)
      appliedPoll.current = ++issuedPoll.current
    }
  }, [refresh, observe])

  const opMountedRef = useRef(true)
  useEffect(() => {
    opMountedRef.current = true
    return () => {
      opMountedRef.current = false
    }
  }, [])

  const runId = status?.run_id
  const disabled = busy || !runId
  const op = async (
    o: "pause" | "resume" | "step" | "force" | "unforce",
    body?: Record<string, unknown>,
  ) => {
    if (!runId || busy) return
    setBusy(true)
    try {
      await edgeRuntimeOp(name, o, runId, body)
      if (o === "force" && opMountedRef.current && runId === currentRun.current) setForceVal("")
      if (opMountedRef.current) await refresh()
    } catch (e) {
      if (opMountedRef.current) setError(String(e))
    } finally {
      if (opMountedRef.current) setBusy(false)
    }
  }

  const mode = status?.mode?.kind ?? "—"
  const halted = mode === "paused" || mode === "step"
  const forced = new Set((status?.forces ?? []).map((f) => f.name))
  const vars = status?.last_snapshot?.vars ?? []
  const sameRun = runId && runId === status?.last_snapshot?.run_id
  const targets = sameRun ? vars.filter(v => canWriteMonitorType(v.type_name) && v.access !== "read_only" && !v.input?.stale) : []
  const target = targets.find(v => v.name === forceVar)

  return (
    <div className="flex-1 space-y-4 overflow-auto p-4">
      <div className="flex flex-wrap items-center gap-2">
        <StatusBadge
          className={
            mode === "running"
              ? "bg-highlight/15 text-highlight"
              : "bg-warn/15 text-warn"
          }
        >
          {mode}
          {status?.mode?.remaining != null ? ` ${status.mode.remaining}` : ""}
        </StatusBadge>
        <span className="text-xs text-muted-foreground">
          scan {status ? status.scan_count.toLocaleString() : "—"}
        </span>
        <ScanOverruns observation={observation} />
        {status?.deployment_version && (
          <span className="truncate font-mono text-xs text-muted-foreground" title="Loaded version">
            {status.deployment_version}
          </span>
        )}
        <div className="ml-auto flex gap-1.5">
          {halted ? (
            <Button size="sm" variant="outline" disabled={disabled} onClick={() => void op("resume")}>
              <Play className="mr-1.5 size-3" />
              Resume
            </Button>
          ) : (
            <Button size="sm" variant="outline" disabled={disabled} onClick={() => void op("pause")}>
              <Pause className="mr-1.5 size-3" />
              Pause
            </Button>
          )}
          <Button
            size="sm"
            variant="outline"
            disabled={disabled}
            onClick={() => void op("step", { cycles: 1 })}
          >
            <StepForward className="mr-1.5 size-3" />
            Step
          </Button>
        </div>
      </div>

      {error && <ErrorBox>{error}</ErrorBox>}
      {status && !runId && <ErrorBox>Read only. This edge does not report a run ID.</ErrorBox>}
      {runId && status?.last_snapshot && !sameRun && (
        <ErrorBox>Waiting for a snapshot from the current run.</ErrorBox>
      )}

      <div className="overflow-hidden rounded-md border border-border">
        <div className="min-w-0 overflow-x-auto">
          <Table className="ia2-table w-full min-w-[640px]">
            <thead>
              <tr className="text-left text-xs text-muted-foreground">
                <th className="px-3 py-1 font-medium">Variable</th>
                <th className="py-1 font-medium">Type</th>
                <th className="py-1 font-medium">Value</th>
                <th className="py-1 pr-3" />
              </tr>
            </thead>
            <tbody className="font-mono">
              {vars.length === 0 && (
                <tr>
                  <td colSpan={4} className="px-3 py-2 text-muted-foreground">
                    no variables yet (runtime not reporting a snapshot)
                  </td>
                </tr>
              )}
              {vars.map((v) => (
                <tr key={v.name} className="border-t border-border/50">
                  <td className="px-3 py-1">{v.name}</td>
                  <td className="py-1 text-muted-foreground">{v.type_name}</td>
                  <td className="py-1">
                    {v.value}
                    {forced.has(v.name) && (
                      <span className="ml-1.5 text-warn">forced</span>
                    )}
                  </td>
                  <td className="py-1 pr-3 text-right">
                    {forced.has(v.name) && (
                      <button
                        title="Unforce"
                        disabled={disabled}
                        onClick={() => void op("unforce", { name: v.name })}
                        className="text-muted-foreground hover:text-foreground"
                      >
                        <PinOff className="size-3.5" />
                      </button>
                    )}
                  </td>
                </tr>
              ))}
            </tbody>
          </Table>
        </div>
      </div>

      <div className="flex flex-wrap items-end gap-2">
        <div className="min-w-48 flex-1 space-y-1.5">
          <Label className="text-xs text-muted-foreground">
            Force a variable
          </Label>
          <EnumSelect
            value={forceVar}
            onValueChange={(name) => { setForceVar(name); setForceVal("") }}
            placeholder="Select variable…"
            options={targets.map((v) => ({
              value: v.name,
              label: `${v.name} (${v.type_name})`,
            }))}
            className="h-9 w-full"
          />
        </div>
        <Input
          disabled={disabled || !target}
          className="h-9 w-52 font-mono"
          placeholder={
            target?.type_name.toUpperCase() === "BOOL"
              ? "TRUE / FALSE"
              : "value"
          }
          value={forceVal}
          onChange={(e) => setForceVal(e.target.value)}
        />
        <Button
          size="sm"
          disabled={disabled || !target || forceVal.trim() === ""}
          onClick={() => {
            if (!target) return
            const typeName = target.type_name
            try {
              const raw = forceVal.trim()
              const numeric =
                typeName.toUpperCase() === "BOOL"
                  ? /^(true|1|on)$/i.test(raw)
                    ? 1
                    : /^(false|0|off)$/i.test(raw)
                      ? 0
                      : (() => {
                          throw new Error("BOOL force expects TRUE/FALSE or 1/0")
                        })()
                  : monitorWriteValue(raw, typeName)
              const encoded = encodeForWrite(numeric, typeName)
              void op("force", { name: forceVar, value: encoded })
            } catch (e) {
              setError(String(e))
            }
          }}
        >
          <Pin className="mr-1.5 size-3" />
          Force
        </Button>
      </div>
    </div>
  )
}

/** The headline of the last deploy: live, installed but not running, or
 *  failed — see `deployOutcome` — plus the report's warning. */
function DeployVerdict({ report }: { report: DeployReport }) {
  const outcome = deployOutcome(report)
  return (
    <div className="mb-1 flex flex-col gap-1 text-[12px]">
      {outcome.kind === "live" ? (
        <div className="inline-flex items-center gap-1.5 text-highlight">
          <CheckCircle2 className="size-3.5" />
          <span>
            Version <span className="font-mono">{outcome.version}</span> live
            {outcome.detail && <span className="text-muted-foreground"> — {outcome.detail}</span>}
          </span>
        </div>
      ) : outcome.kind === "unconfirmed" ? (
        <div className="inline-flex items-center gap-1.5 text-warn">
          <AlertCircle className="size-3.5" />
          <span>
            Version <span className="font-mono">{outcome.version}</span> installed;
            program state unconfirmed: {outcome.detail}. Check runtime and plant state
            before restarting or rolling back.
          </span>
        </div>
      ) : outcome.kind === "unprotected" ? (
        <ErrorBox className="max-w-full whitespace-pre-wrap break-words p-2 text-xs">
          Version <span className="font-mono">{outcome.version}</span> is installed and
          current, but the alarm-supervision policy the project declares is not in force on
          this edge: {outcome.detail}. Inspect runtime and plant state before restarting or
          rolling back — the log names the previous version.
        </ErrorBox>
      ) : outcome.kind === "unmonitored" ? (
        <ErrorBox className="max-w-full whitespace-pre-wrap break-words p-2 text-xs">
          Version <span className="font-mono">{outcome.version}</span> is installed and
          current, but the runtime is not recording history or evaluating alarms:{" "}
          {outcome.detail}. Inspect runtime and plant state before restarting or rolling
          back — the log names the previous version.
        </ErrorBox>
      ) : outcome.kind === "not_running" ? (
        <ErrorBox className="max-w-full whitespace-pre-wrap break-words p-2 text-xs">
          Version <span className="font-mono">{outcome.version}</span> is installed and
          current, but continuous operation failed: {outcome.detail}. Inspect runtime and
          plant state before restarting or rolling back — the log names the previous version.
        </ErrorBox>
      ) : (
        <ErrorBox className="max-w-full whitespace-pre-wrap p-2 text-xs">
          Deploy failed — read the log below.
        </ErrorBox>
      )}
      {report.warning && (
        <div className="inline-flex items-center gap-1.5 text-warn">
          <AlertCircle className="size-3.5" />
          {report.warning}
        </div>
      )}
    </div>
  )
}

function ReachBadge({
  probe,
  probing,
}: {
  probe: EdgeProbe | null
  probing: boolean
}) {
  if (probing) {
    return (
      <StatusBadge className="bg-muted/50 text-muted-foreground">
        <Loader2 className="size-3 animate-spin" />
        probing
      </StatusBadge>
    )
  }
  if (!probe) {
    return (
      <StatusBadge className="bg-muted/50 text-muted-foreground">
        unknown
      </StatusBadge>
    )
  }
  const reach = edgeReach(probe)
  switch (reach.kind) {
    case "running":
      return (
        <StatusBadge className="bg-highlight/15 text-highlight" title={reach.detail}>
          <CheckCircle2 className="size-3" />
          running
        </StatusBadge>
      )
    case "degraded":
      return (
        <StatusBadge className="bg-warn/15 text-warn" title={reach.detail}>
          <AlertCircle className="size-3" />
          degraded
        </StatusBadge>
      )
    case "faulted":
    case "locked":
    case "unreachable":
      return (
        <StatusBadge className="bg-destructive/15 text-destructive" title={reach.detail}>
          <AlertCircle className="size-3" />
          {reach.kind === "locked" ? "output phase inhibited" : reach.kind}
        </StatusBadge>
      )
  }
}

function StatusGrid({ probe }: { probe: EdgeProbe }) {
  const latch = outputLatchMessage(probe)
  return (
    <dl className="ia2-field-grid text-[13px]">
      <Stat
        label="Uptime"
        value={
          probe.uptime_secs == null
            ? "—"
            : formatDuration(Number(probe.uptime_secs))
        }
      />
      <Stat
        label="Scan count"
        value={
          probe.scan_count == null ? "—" : Number(probe.scan_count).toLocaleString()
        }
      />
      <Stat label="Runtime version" value={probe.runtime_version ?? "—"} />
      {probe.snapshot_dropped != null && (
        <Stat
          label="Skipped snapshots"
          value={Number(probe.snapshot_dropped).toLocaleString()}
        />
      )}
      {probe.history_persist_dropped != null && (
        <Stat
          label="History rows lost on disk"
          value={Number(probe.history_persist_dropped).toLocaleString()}
        />
      )}
      {!probe.reachable && probe.error && (
        <div className="col-span-full">
          <ErrorBox>{probe.error}</ErrorBox>
        </div>
      )}
      {probe.reachable && probe.fault && (
        <div className="col-span-full">
          <ErrorBox>Program stopped: {probe.fault}</ErrorBox>
        </div>
      )}
      {probe.reachable && latch && (
        <div className="col-span-full">
          <ErrorBox>{latch}</ErrorBox>
        </div>
      )}
    </dl>
  )
}

function Stat({ label, value }: { label: string; value: React.ReactNode }) {
  return (
    <div className="min-w-0 border-b border-border py-3">
      <dt className="text-xs text-muted-foreground">
        {label}
      </dt>
      <dd className="mt-1 break-words font-mono text-[13px] tabular-nums">{value}</dd>
    </div>
  )
}

function formatDuration(secs: number): string {
  if (!Number.isFinite(secs) || secs < 0) return "—"
  const h = Math.floor(secs / 3600)
  const m = Math.floor((secs % 3600) / 60)
  const s = Math.floor(secs % 60)
  if (h > 0) return `${h}h ${m}m`
  if (m > 0) return `${m}m ${s}s`
  return `${s}s`
}
