import { Check, ChevronRight, Copy, Search, X } from "@/components/ui/icons"
import { useEffect, useState, useRef } from "react"
import { Group, Panel, Separator, usePanelRef, type Layout } from "react-resizable-panels"
import { SidebarProvider, SidebarTrigger, useSidebar } from "@/components/ui/sidebar"
import { Button } from "@/components/ui/button"
import { ErrorBoundary } from "@/components/ui/error-boundary"
import { ProjectEmptyState } from "@/components/dialogs/ProjectEmptyState"
import { RuntimeProvider, useRuntime } from "@/state/runtime"
import { AgentStatusBar } from "./AgentStatusBar"
import { DevicePane } from "./DevicePane"
import { EdgePane } from "./EdgePane"
import { HmiPane } from "./HmiPane"
import { IoMapPane } from "./IoMapPane"
import { MonitorPane } from "./MonitorPane"
import { ProgramPane } from "./ProgramPane"
import { ProjectPane } from "./ProjectPane"
import { QuickOpen } from "./QuickOpen"
import { SystemIndication } from "./SystemIndication"
import { TasksPane } from "./TasksPane"
import { WindowTitleBar } from "./WindowTitleBar"

export function Workbench() {
  return <RuntimeProvider><Shell /><GlobalErrorToast /></RuntimeProvider>
}

function GlobalErrorToast() {
  const { error, clearError } = useRuntime()
  const [paused, setPaused] = useState(false)
  const [copied, setCopied] = useState(false)
  useEffect(() => {
    setCopied(false)
  }, [error])
  useEffect(() => {
    if (!error || paused) return
    const t = window.setTimeout(clearError, 8000)
    return () => window.clearTimeout(t)
  }, [error, paused, clearError])
  if (!error) return null
  return (
    <div
      role="alert"
      onMouseEnter={() => setPaused(true)}
      onMouseLeave={() => setPaused(false)}
      // z-[100] keeps the toast above modal dialog overlays (Radix uses
      // z-50) — a create dialog stays open on failure, so its error must
      // float over the dimming overlay, not behind it.
      className="fixed bottom-4 right-4 z-[100] flex max-w-md items-start gap-2 rounded-md border border-destructive/30 bg-popover px-4 py-3 text-[13px] text-destructive shadow-lg"
    >
      <span className="min-w-0 flex-1 whitespace-pre-wrap break-words">
        {error}
      </span>
      <div className="-mt-0.5 -mr-1 flex shrink-0 items-center gap-0.5">
        <button
          type="button"
          onClick={() => {
            void navigator.clipboard?.writeText(error).then(() => {
              setCopied(true)
              window.setTimeout(() => setCopied(false), 1800)
            })
          }}
          aria-label="Copy error message"
          title={copied ? "Copied" : "Copy error"}
          className="rounded p-0.5 text-destructive/70 hover:bg-destructive/10 hover:text-destructive"
        >
          {copied ? <Check className="size-3.5" /> : <Copy className="size-3.5" />}
        </button>
        <button
          type="button"
          onClick={clearError}
          aria-label="Dismiss error"
          className="rounded p-0.5 text-destructive/70 hover:bg-destructive/10 hover:text-destructive"
        >
          <X className="size-3.5" />
        </button>
      </div>
    </div>
  )
}


const dockLayoutKey = "ia2.shell.v.v4"

function readDockLayout(): Layout | undefined {
  try {
    const value = JSON.parse(localStorage.getItem(dockLayoutKey) ?? "null")
    if (value && Object.keys(value).length === 2 && [value.editor, value.monitor].every(size =>
      typeof size === "number" && Number.isFinite(size) && size >= 0 && size <= 100)
      && Math.abs(value.editor + value.monitor - 100) < 0.1) return value
  } catch { /* Start with the automatic dock when a preference is unavailable. */ }
}

function Shell() {
  const { project, projectLoading } = useRuntime()
  if (projectLoading) return <div className="flex h-dvh flex-col bg-background"><WindowTitleBar /><div role="status" className="px-6 py-8 text-sm text-muted-foreground">Loading workspace…</div></div>
  if (!project) return <ProjectEmptyState />
  return <SidebarProvider><Workspace /></SidebarProvider>
}

const area = { app: "Programs", device: "Devices", edge: "Edge runtimes", hmi: "HMI screens", iomap: "IO Mapping", tasks: "Tasks" }

function Workspace() {
  const { project, view, currentPou, currentDevice, currentEdge, currentHmi, isRunning } = useRuntime()
  const { mobile, setDrawer } = useSidebar()
  const [focused, setFocused] = useState(false)
  const path = [project?.name, view, view === "app" ? currentPou?.path : view === "device" ? currentDevice?.name : view === "edge" ? currentEdge?.name : view === "hmi" ? currentHmi : ""].join("/")
  const previousPath = useRef(path)
  useEffect(() => {
    if (previousPath.current !== path) {
      previousPath.current = path
      setDrawer(false)
      setFocused(false)
    }
  }, [path, setDrawer])
  const [savedLayout] = useState(readDockLayout)
  const manualDock = useRef(!!savedLayout)
  const openedOnRun = useRef(false)
  const monitorPanel = usePanelRef()
  const [monitorCollapsed, setMonitorCollapsed] = useState(false)
  const [quickOpen, setQuickOpen] = useState(false)
  const returnToEditor = () => { setFocused(false); setDrawer(false) }
  useEffect(() => {
    if (manualDock.current || openedOnRun.current) return
    const frame = requestAnimationFrame(() => {
      if (manualDock.current) return
      if (isRunning) { monitorPanel.current?.expand(); openedOnRun.current = true }
      else monitorPanel.current?.collapse()
    })
    return () => cancelAnimationFrame(frame)
  }, [isRunning, monitorPanel])
  const saveDockSize = (layout: Layout) => {
    if (manualDock.current) {
      try { localStorage.setItem(dockLayoutKey, JSON.stringify(layout)) } catch { /* optional preference */ }
    }
  }
  const toggleMonitor = () => {
    manualDock.current = true
    // Honor the visible button while the panel reports an automatic resize.
    if (monitorCollapsed) monitorPanel.current?.expand()
    else monitorPanel.current?.collapse()
  }
  useEffect(() => {
    const key = (e: KeyboardEvent) => {
      if ((e.metaKey || e.ctrlKey) && ["p", "k"].includes(e.key.toLowerCase())) {
        if (document.querySelector('[role="dialog"]:not([data-slot="sheet-content"]), [role="alertdialog"]')) return
        e.preventDefault()
        setQuickOpen(true)
      }
    }
    window.addEventListener("keydown", key)
    return () => window.removeEventListener("keydown", key)
  }, [])
  const center = view === "device" ? <DevicePane /> : view === "edge" ? <EdgePane /> : view === "hmi" ? <HmiPane /> : view === "iomap" ? <IoMapPane /> : view === "tasks" ? <TasksPane /> : <ProgramPane active={!focused} />
  return (
    <div data-testid="workbench" className="flex h-dvh w-full min-w-0 overflow-hidden bg-background text-foreground">
      <ProjectPane onSearch={() => setQuickOpen(true)} onMonitor={() => setFocused(value => !value)}
        monitorFocused={focused} onCurrent={returnToEditor} />
      <div className="flex min-h-0 min-w-0 flex-1 flex-col">
        <header data-testid="workspace-header" className="ia2-workspace-header flex shrink-0 items-center gap-3 px-4 md:px-6">
          <SidebarTrigger />
          <div aria-label="Workspace location" className="flex min-w-0 items-center gap-2 text-sm">
            <span className="truncate text-muted-foreground">{project?.name}</span><ChevronRight className="size-3 shrink-0 text-muted-foreground" />
            <span className="truncate">{focused ? "Runtime monitor" : area[view ?? "app"]}</span>
          </div>
          {mobile && <Button className="ml-auto" variant="ghost" size="icon-sm" aria-label="Search project" onClick={() => setQuickOpen(true)}><Search /></Button>}
        </header>
        <div className="ia2-split relative min-h-0 flex-1" data-focused={focused}>
          <Group orientation="vertical" defaultLayout={savedLayout ?? { editor: 65, monitor: 35 }} onLayoutChanged={saveDockSize} className="h-full min-h-0 min-w-0">
            <Panel id="editor" minSize="160px">
              <div className="h-full" inert={focused} aria-hidden={focused}>
                <ErrorBoundary label={area[view ?? "app"]} resetKey={path}>
                  {center}
                </ErrorBoundary>
              </div>
            </Panel>
            <Gutter onResizeStart={() => { manualDock.current = true }} />
            <Panel id="monitor" panelRef={monitorPanel} minSize="210px" maxSize="65%" collapsible collapsedSize="40px" onResize={(size) => setMonitorCollapsed(size.inPixels < 60)}>
              <ErrorBoundary label="Monitor" resetKey={project?.name ?? ""}>
                <MonitorPane collapsed={!focused && monitorCollapsed} onToggleCollapse={toggleMonitor} focused={focused} onFocus={() => setFocused(value => !value)} />
              </ErrorBoundary>
            </Panel>
          </Group>
        </div>
        <SystemIndication onShowEditor={returnToEditor} />
        <AgentStatusBar />
      </div>
      <QuickOpen onChooseResource={returnToEditor} open={quickOpen} onClose={() => setQuickOpen(false)} />
    </div>
  )
}

function Gutter({onResizeStart}: {onResizeStart: () => void}) {
  return <Separator onPointerDownCapture={onResizeStart} onKeyDownCapture={event => { if (["ArrowUp", "ArrowDown", "Home", "End", "Enter"].includes(event.key)) onResizeStart() }} aria-label="Resize monitor" className="relative h-px shrink-0 cursor-row-resize bg-border hover:bg-ring focus-visible:bg-ring"><span aria-hidden className="absolute -top-1 left-0 z-10 h-2 w-full" /></Separator>
}
