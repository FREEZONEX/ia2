import { useEffect, useState } from "react"
import { Check, ChevronsUpDown, FolderOpen, Moon, ExternalLink, Sun } from "@/components/ui/icons"
import { NewProjectDialog } from "@/components/dialogs/NewProjectDialog"
import { OpenProjectDialog } from "@/components/dialogs/OpenProjectDialog"
import { Button } from "@/components/ui/button"
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuLabel, DropdownMenuSeparator, DropdownMenuTrigger } from "@/components/ui/dropdown-menu"
import { fetchOpenProjects, fetchProjects } from "@/lib/api"
import { setTheme, useDarkMode } from "@/lib/dark-mode"
import { useRuntime } from "@/state/runtime"
import type { OpenProjectInfo } from "@/types/generated/OpenProjectInfo"
import type { ProjectListing } from "@/types/generated/ProjectListing"

export function Ia2Mark() {
  return <img aria-hidden="true" alt="" src="/favicon.svg" width="20" height="20" className="size-5 shrink-0" />
}

export function Appearance({ compact = false }: { compact?: boolean }) {
  const theme = useDarkMode()
  return <DropdownMenu>
    <DropdownMenuTrigger asChild>
      <Button variant="ghost" size={compact ? "icon" : "sm"} aria-label="Appearance" title="Appearance"
        className={compact ? "" : "w-full justify-start px-2"}>
        {theme === "dark" ? <Moon /> : <Sun />}{!compact && "Appearance"}
      </Button>
    </DropdownMenuTrigger>
    <DropdownMenuContent align="start" className="w-44">
      <DropdownMenuLabel>Appearance</DropdownMenuLabel>
      <DropdownMenuItem onSelect={() => setTheme("light")}><Sun />Light{theme === "light" && <Check className="ml-auto" />}</DropdownMenuItem>
      <DropdownMenuItem onSelect={() => setTheme("dark")}><Moon />Dark{theme === "dark" && <Check className="ml-auto" />}</DropdownMenuItem>
    </DropdownMenuContent>
  </DropdownMenu>
}

/** Landing and loading surfaces share the same project switcher as the IDE. */
export function WindowTitleBar() {
  return <header data-testid="workspace-header" className="ia2-workspace-header flex shrink-0 items-center justify-between border-b border-border px-4 md:px-6">
    <ProjectPicker /><Appearance compact />
  </header>
}

export function ProjectPicker({ compact = false }: { compact?: boolean }) {
  const { project, openProject, closeProject } = useRuntime()
  const [open, setOpen] = useState(false)
  const [projectDialog, setProjectDialog] = useState<"new" | "open" | null>(null)
  const [projects, setProjects] = useState<OpenProjectInfo[] | null>(null)
  const [listings, setListings] = useState<ProjectListing[]>([])
  const [busy, setBusy] = useState<string | null>(null)
  const [error, setError] = useState<string | null>(null)
  useEffect(() => {
    if (!open) return
    let active = true
    setError(null)
    void Promise.all([fetchOpenProjects(), fetchProjects()]).then(([a, b]) => {
      if (active) { setProjects(a.projects); setListings(b) }
    }).catch((e) => { if (active) setError(String(e)) })
    return () => { active = false }
  }, [open])

  const select = async (name: string, path: string) => {
    if (busy) return
    if (name === project?.name) { setOpen(false); return }
    setBusy(name)
    try { if (await openProject(path)) setOpen(false) } finally { setBusy(null) }
  }
  const projectUrl = (name: string) => {
    const url = new URL(window.location.href)
    url.searchParams.set("project", name)
    return url.toString()
  }
  const other = listings.filter((p) => !(projects ?? []).some((o) => o.path === p.path))
  return (
    <>
    <DropdownMenu open={open} onOpenChange={setOpen}>
      <DropdownMenuTrigger asChild>
        <button type="button" aria-label={`Switch project: ${project?.name ?? "Projects"}`} title="Switch project / open another window"
          className="flex min-h-10 min-w-0 max-w-full items-center gap-3 rounded-md px-1.5 text-left hover:bg-accent">
          <span data-app-brand><Ia2Mark /></span>
          {compact && <FolderOpen data-native-project-icon aria-hidden className="size-5" />}
          {!compact && <><span className="min-w-0 flex-1"><span data-app-brand className="block text-xs text-muted-foreground">IA2</span>
            <span className="block truncate text-sm font-medium">{busy ? `Opening ${busy}…` : project?.name ?? "Projects"}</span></span>
            <ChevronsUpDown aria-hidden className="size-4 shrink-0 text-muted-foreground" /></>}
        </button>
      </DropdownMenuTrigger>
      <DropdownMenuContent align="start" className="w-80 max-w-[calc(100vw-2rem)]">
        <DropdownMenuLabel>Open projects</DropdownMenuLabel>
        {error && <div role="alert" className="px-2 py-2 text-xs text-destructive">{error}</div>}
        {!projects && !error && <div className="px-2 py-2 text-xs text-muted-foreground">Loading projects…</div>}
        {projects?.map((p) => <div key={p.name} className="flex items-center gap-1">
          <DropdownMenuItem disabled={busy !== null} onSelect={(e) => { e.preventDefault(); void select(p.name, p.path) }} className="min-w-0 flex-1" title={p.path}><FolderOpen className="size-4 shrink-0" /><span className="truncate">{p.name}</span>{p.name === project?.name && <Check className="ml-auto size-4 shrink-0 text-selection-foreground" />}</DropdownMenuItem>
          <a href={projectUrl(p.name)} target="_blank" rel="noopener noreferrer" title="Open in a new window" aria-label={`Open ${p.name} in a new window`} className="grid size-8 shrink-0 place-items-center rounded text-muted-foreground hover:bg-accent hover:text-foreground"><ExternalLink className="size-4" /></a>
        </div>)}
        {other.length > 0 && <><DropdownMenuSeparator /><DropdownMenuLabel>Recent projects</DropdownMenuLabel>{other.slice(0, 6).map((p) => <DropdownMenuItem key={p.path} disabled={busy !== null} title={p.path} onSelect={(e) => { e.preventDefault(); void select(p.name, p.path) }}><FolderOpen className="size-4" /><span className="truncate">{p.name}</span></DropdownMenuItem>)}</>}
        <DropdownMenuSeparator />
        <DropdownMenuItem onSelect={() => setProjectDialog("new")}>New project…</DropdownMenuItem>
        <DropdownMenuItem onSelect={() => setProjectDialog("open")}>Open project…</DropdownMenuItem>
        {project && <DropdownMenuItem onSelect={(e) => { e.preventDefault(); setOpen(false); void closeProject() }}>Close project</DropdownMenuItem>}
      </DropdownMenuContent>
    </DropdownMenu>
    <NewProjectDialog open={projectDialog === "new"} onOpenChange={(value) => setProjectDialog(value ? "new" : null)} />
    <OpenProjectDialog open={projectDialog === "open"} onOpenChange={(value) => setProjectDialog(value ? "open" : null)} />
    </>
  )
}
