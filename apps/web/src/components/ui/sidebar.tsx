import { createContext, useCallback, useContext, useEffect, useRef, useState, useSyncExternalStore, type ReactNode } from "react"
import { createPortal } from "react-dom"
import { PanelLeft } from "./icons"
import { Button } from "./button"
import { Sheet, SheetContent, SheetTitle } from "./sheet"

const mobileQuery = "(max-width: 767px)"
function subscribe(listener: () => void) {
  const query = window.matchMedia(mobileQuery)
  query.addEventListener("change", listener)
  return () => query.removeEventListener("change", listener)
}

type SidebarState = {
  mobile: boolean
  expanded: boolean
  drawer: boolean
  toggle: () => void
  setDrawer: (open: boolean) => void
  trigger: React.RefObject<HTMLButtonElement | null>
}
const Context = createContext<SidebarState | null>(null)
export function useSidebar() {
  const value = useContext(Context)
  if (!value) throw new Error("Sidebar requires SidebarProvider")
  return value
}

/** Tier0's fixed desktop navigation and modal mobile Sheet share one project tree. */
export function SidebarProvider({ children }: { children: ReactNode }) {
  const mobile = useSyncExternalStore(subscribe, () => window.matchMedia(mobileQuery).matches, () => false)
  const [expanded, setExpanded] = useState(() => {
    try { return localStorage.getItem("ia2.navigation.expanded") !== "false" } catch { return true }
  })
  const [drawer, setDrawer] = useState(false)
  const trigger = useRef<HTMLButtonElement>(null)
  const toggle = useCallback(() => {
    if (mobile) setDrawer(open => !open)
    else setExpanded(open => !open)
  }, [mobile])
  useEffect(() => { if (!mobile) setDrawer(false) }, [mobile])
  useEffect(() => { try { localStorage.setItem("ia2.navigation.expanded", String(expanded)) } catch { /* optional preference */ } }, [expanded])
  useEffect(() => {
    const key = (event: KeyboardEvent) => {
      if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === "b") {
        if (document.querySelector('[role="dialog"]:not([data-slot="sheet-content"]), [role="alertdialog"]')) return
        event.preventDefault()
        toggle()
      }
    }
    window.addEventListener("keydown", key)
    return () => window.removeEventListener("keydown", key)
  }, [toggle])
  return <Context.Provider value={{mobile, expanded, drawer, toggle, setDrawer, trigger}}>{children}</Context.Provider>
}

export function Sidebar({ children, rail }: { children: ReactNode; rail: ReactNode }) {
  const { mobile, expanded, drawer, setDrawer, trigger } = useSidebar()
  // Keep the resource tree and its open forms mounted as the same nodes when
  // moving between a desktop sidebar, a rail and the mobile Sheet.
  const [content] = useState(() => {
    const node = document.createElement("div")
    node.className = "flex h-full min-h-0 flex-col"
    return node
  })
  const parking = useRef<HTMLDivElement>(null)
  const attach = useCallback((slot: HTMLDivElement | null) => {
    const target = slot ?? parking.current
    if (target) target.appendChild(content)
  }, [content])

  return <>
    <div hidden ref={parking} />
    {createPortal(children, content)}
    <aside aria-label="Project explorer" hidden={mobile} data-state={expanded ? "expanded" : "collapsed"}
      className="flex h-full w-60 shrink-0 flex-col border-r border-sidebar-border bg-sidebar data-[state=collapsed]:w-16">
      {!mobile && <div className="h-full min-h-0" hidden={!expanded} ref={attach} />}
      <div hidden={expanded || mobile} className="flex h-full flex-col">{rail}</div>
    </aside>
    {mobile && <Sheet open={drawer} onOpenChange={setDrawer}>
      <SheetContent side="left" aria-describedby={undefined}
        className="w-72 max-w-[calc(100%-2rem)] gap-0 bg-sidebar p-0"
        onInteractOutside={event => { if (content.contains(event.target as Node)) event.preventDefault() }}
        onCloseAutoFocus={event => { event.preventDefault(); trigger.current?.focus() }}>
        <SheetTitle className="sr-only">Project explorer</SheetTitle>
        <div className="h-full min-h-0" ref={attach} />
      </SheetContent>
    </Sheet>}
  </>

}

export function SidebarTrigger() {
  const { mobile, expanded, drawer, toggle, trigger } = useSidebar()
  const open = mobile ? drawer : expanded
  return <Button ref={trigger} variant="ghost" size="icon-sm" onClick={toggle} aria-expanded={open}
    aria-label={open ? "Hide project explorer" : "Show project explorer"} title={open ? "Collapse explorer" : "Open explorer"}>
    <PanelLeft />
  </Button>
}
