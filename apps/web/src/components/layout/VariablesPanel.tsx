import { ArrowRight, Search } from "@/components/ui/icons"
import { useEffect, useState } from "react"

import { Button } from "@/components/ui/button"
import { EmptyState } from "@/components/ui/empty-state"
import { Input } from "@/components/ui/input"
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table"
import { fetchPouVariables } from "@/lib/api"
import { useRuntime } from "@/state/runtime"
import type { Mapping } from "@/types/generated/Mapping"
import type { VariableInfo } from "@/types/generated/VariableInfo"

/**
 * Variables tab in ProgramPane. Lists every variable declared in the
 * current POU, with its iomap bindings rendered as clickable pills. Clicking
 * a pill jumps to the device editor and selects the bound device so the
 * user can see/edit the channel without re-navigating.
 *
 * Read-only — actual binding edits happen in the IO Mapping pane or in the
 * Device editor's "Linked to" column.
 */
export function VariablesPanel() {
  const { currentPou, iomap, project, selectDevice } = useRuntime()
  const [vars, setVars] = useState<VariableInfo[]>([])
  const [query, setQuery] = useState("")
  const [retry, setRetry] = useState(0)
  const [loading, setLoading] = useState(false)
  const [error, setError] = useState<string | null>(null)

  // Refetch whenever the POU changes — variable lists are cheap to recompute
  // and reflect the saved source returned by the server.
  useEffect(() => {
    if (!currentPou) {
      setVars([])
      return
    }
    let cancelled = false
    setLoading(true)
    setError(null)
    fetchPouVariables(currentPou.path)
      .then((vs) => {
        if (!cancelled) setVars(vs)
      })
      .catch((e) => {
        if (!cancelled) { setVars([]); setError(String(e)) }
      })
      .finally(() => {
        if (!cancelled) setLoading(false)
      })
    return () => {
      cancelled = true
    }
  }, [currentPou, retry])

  // Build a map: variable name → mappings within the current POU.
  const bindingsByVar = new Map<string, Mapping[]>()
  if (currentPou) {
    for (const m of iomap.mappings) {
      if (m.application !== currentPou.path) continue
      const arr = bindingsByVar.get(m.variable) ?? []
      arr.push(m)
      bindingsByVar.set(m.variable, arr)
    }
  }

  // Devices known to the project — we shade unknown-device bindings (stale
  // mappings) so the user can spot misalignment with the device tree.
  const knownDevices = new Set(project?.devices.map((d) => d.name) ?? [])

  const needle = query.trim().toLowerCase()
  const visible = vars.filter(v => [v.name, v.type_name, v.direction].some(value => value.toLowerCase().includes(needle)))
  return <section aria-label="Declared variables" className="flex h-full min-h-0 flex-col">
    <div className="flex shrink-0 flex-wrap items-center gap-3 px-4 py-3 md:px-6">
      <Input aria-label="Filter declarations" placeholder="Filter by name, type or scope" icon={<Search className="size-4" />}
        wrapClassName="w-72" value={query} onChange={e => setQuery(e.target.value)} />
      {!loading && !error && <span className="text-xs text-muted-foreground">{visible.length} of {vars.length}</span>}
    </div>
    {loading ? <p role="status" className="px-6 py-3 text-sm">Loading declarations…</p>
      : error ? <div role="alert" className="flex items-center gap-3 px-6 text-sm text-destructive">{error}
        <Button variant="outline" size="sm" onClick={() => setRetry(v => v + 1)}>Retry</Button></div>
      : visible.length === 0 ? <EmptyState title={vars.length ? "No matching variables" : "No variables declared"}
        description={vars.length ? "Try another name, type or scope." : "Declarations in the saved source appear here."} />
      : <div className="min-h-0 flex-1 overflow-auto px-4 md:px-6">
        <Table className="ia2-table min-w-[480px]"><TableHeader><TableRow>
          <TableHead>Variable</TableHead><TableHead>Type</TableHead><TableHead>Scope</TableHead><TableHead>I/O binding</TableHead>
        </TableRow></TableHeader>
        <TableBody>{visible.map(v => <TableRow key={v.name}>
          <th scope="row" className="font-mono font-medium">{v.name}</th>
          <TableCell className="font-mono">{v.type_name}</TableCell><TableCell>{v.direction}</TableCell>
          <TableCell>{bindingsByVar.has(v.name) ? <div className="flex flex-wrap gap-1">
            {bindingsByVar.get(v.name)!.map((m, i) => <Button key={i} variant="ghost" size="xs" disabled={!knownDevices.has(m.device)}
              title={knownDevices.has(m.device) ? `Open ${m.device}` : `Device "${m.device}" not in project`}
              onClick={() => void selectDevice(m.device)}><ArrowRight />{m.device}.{m.channel}</Button>)}
          </div> : <span aria-label="Unbound" className="text-muted-foreground">—</span>}</TableCell>
        </TableRow>)}</TableBody></Table>
      </div>}
  </section>
}
