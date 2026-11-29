import { Clock, MonitorDot, Network, Search } from "@/components/ui/icons"
import { Button } from "@/components/ui/button"
import { Sidebar, useSidebar } from "@/components/ui/sidebar"
import { shortcut } from "@/lib/platform"
import { useRuntime } from "@/state/runtime"
import { ProjectTree } from "./ProjectTree"
import { Appearance, ProjectPicker } from "./WindowTitleBar"

export function ProjectPane({ onSearch, onMonitor, monitorFocused, onCurrent }: {
  onSearch: () => void
  onMonitor: () => void
  monitorFocused: boolean
  onCurrent: () => void
}) {
  const { openTasks, openIoMap, view } = useRuntime()
  const { setDrawer } = useSidebar()
  const showMonitor = () => { setDrawer(false); onMonitor() }
  const rail = <>
    <div className="flex h-16 items-center justify-center"><ProjectPicker compact /></div>
    <div className="flex flex-col items-center gap-2 p-2">
      <Button variant="ghost" size="icon" aria-label="Search project" title="Find in project" onClick={onSearch}><Search /></Button>
      <Button variant="ghost" size="icon" aria-label="Tasks" title="Tasks" onClick={() => { if (view === "tasks") onCurrent(); else void openTasks() }}><Clock /></Button>
      <Button variant="ghost" size="icon" aria-label="IO Mapping" title="IO Mapping" onClick={() => { if (view === "iomap") onCurrent(); else void openIoMap() }}><Network /></Button>
    </div>
    <div className="mt-auto flex flex-col items-center gap-1 pb-3">
      <Button variant="ghost" size="icon" aria-label="Runtime monitor" title="Runtime monitor" aria-pressed={monitorFocused} onClick={showMonitor}><MonitorDot /></Button>
      <Appearance compact />
    </div>
  </>
  return <Sidebar rail={rail}>
    <div className="flex h-16 shrink-0 items-center px-3 max-md:pr-12 [&>button]:w-full"><ProjectPicker /></div>
    <div className="px-3 pb-3">
      <Button variant="outline" size="sm" aria-label="Search project" onClick={onSearch}
        className="w-full justify-start gap-2 px-2.5 font-normal text-muted-foreground">
        <Search />Find in project<kbd className="ml-auto font-sans text-xs">{shortcut("P")}</kbd>
      </Button>
    </div>
    <nav aria-label="Project resources" className="ia2-resource-nav min-h-0 flex-1 overflow-y-auto px-2 pb-4"
      onClick={event => { if ((event.target as Element).closest('[aria-current="page"]')) onCurrent() }}>
      <ProjectTree />
    </nav>
    <div className="space-y-1 border-t border-sidebar-border p-2">
      <Button variant="ghost" size="sm" aria-pressed={monitorFocused} onClick={showMonitor}
        className="w-full justify-start px-2 aria-pressed:bg-accent"><MonitorDot />Runtime monitor</Button>
      <Appearance />
    </div>
  </Sidebar>
}
