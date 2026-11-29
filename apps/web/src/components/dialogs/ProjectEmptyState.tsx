import { useState } from "react"
import { ArrowRight, Folder, FolderPlus, FolderOpen, Search } from "@/components/ui/icons"
import { Button } from "@/components/ui/button"
import { EmptyState } from "@/components/ui/empty-state"
import { Input } from "@/components/ui/input"
import { PaneHeader } from "@/components/ui/pane-header"
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table"
import { WindowTitleBar } from "@/components/layout/WindowTitleBar"
import { useRuntime } from "@/state/runtime"
import { NewProjectDialog } from "./NewProjectDialog"
import { OpenProjectDialog } from "./OpenProjectDialog"

export function ProjectEmptyState() {
  const { availableProjects, openProject, projectListError, refreshProjects } = useRuntime()
  const [opening, setOpening] = useState<string | null>(null)
  const [retrying, setRetrying] = useState(false)
  const [query, setQuery] = useState("")
  const needle = query.trim().toLowerCase()
  const matches = availableProjects.filter(p => (p.name + " " + p.path).toLowerCase().includes(needle))
  return <div className="flex h-dvh flex-col bg-background text-foreground">
    <WindowTitleBar />
    <main className="mx-auto w-full max-w-6xl flex-1 overflow-auto py-8 md:py-12">
      <PaneHeader title="Projects" actions={<>
        <OpenProjectDialog trigger={<Button variant="outline"><FolderOpen />Open project</Button>} />
        <NewProjectDialog trigger={<Button><FolderPlus />New project</Button>} />
      </>} />
      <section aria-label="Recent projects" className="mx-4 mt-6 md:mx-6">
        <div className="mb-4 flex flex-wrap items-center justify-between gap-3">
          <h2 className="font-heading text-xl font-medium">Recent projects</h2>
          {!projectListError && availableProjects.length > 0 && <Input icon={<Search className="size-4" />} wrapClassName="w-64" aria-label="Filter projects"
            placeholder="Find a project" value={query} onChange={event => setQuery(event.target.value)} />}
        </div>
        {projectListError ? <div role="alert" className="flex flex-wrap items-center gap-3 rounded-md border border-destructive/30 px-4 py-3">
          <span className="min-w-0 flex-1 break-words text-sm">Could not load projects. {projectListError}</span>
          <Button variant="outline" disabled={retrying} onClick={async () => {
            setRetrying(true)
            try { await refreshProjects() } finally { setRetrying(false) }
          }}>{retrying ? "Retrying…" : "Retry"}</Button>
        </div> : matches.length ? <div className="overflow-hidden rounded-md border border-border">
          <Table className="ia2-table table-fixed">
            <TableHeader><TableRow><TableHead className="w-full sm:w-1/3">Project</TableHead><TableHead className="hidden sm:table-cell">Location</TableHead></TableRow></TableHeader>
            <TableBody>{matches.map(p => <TableRow key={p.path}>
              <TableCell><button type="button" disabled={opening !== null} onClick={() => {
                setOpening(p.path)
                void openProject(p.path).finally(() => setOpening(null))
              }} className="group flex min-h-8 w-full items-center gap-3 text-left font-medium hover:underline disabled:opacity-50">
                <Folder className="size-4 shrink-0 text-muted-foreground" />
                <span className="min-w-0"><span className="block truncate">{opening === p.path ? `Opening ${p.name}…` : p.name}</span>
                  <span className="block truncate text-xs font-normal text-muted-foreground sm:hidden">{p.path}</span></span>
                <ArrowRight className="ml-auto size-4 shrink-0 text-muted-foreground" />
              </button></TableCell>
              <TableCell title={p.path} className="hidden truncate font-mono text-xs text-muted-foreground sm:table-cell">{p.path}</TableCell>
            </TableRow>)}</TableBody>
          </Table>
        </div> : <EmptyState icon={<Folder />} title={needle ? "No matching projects" : "No recent projects"}
          description={needle ? "Try a different name or folder." : "Open an existing project folder or create a project."}
          actions={needle ? <Button variant="outline" onClick={() => setQuery("")}>Clear search</Button> : undefined} />}
      </section>
    </main>
  </div>
}
