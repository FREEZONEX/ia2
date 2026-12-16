import { createContext, useCallback, useEffect, useRef, useState, type RefObject } from "react"
import { Button } from "@/components/ui/button"
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "@/components/ui/dialog"

/** Only the central pane owns a transient form. The source buffer survives
 * switching panes, so only switching programs/projects discards it. */
export const DraftContext = createContext<((label: string | null) => void) | null>(null)

export function useUnloadWarning(dirty: boolean) {
  useEffect(() => {
    if (!dirty) return
    const beforeUnload = (event: BeforeUnloadEvent) => {
      event.preventDefault()
      event.returnValue = ""
    }
    window.addEventListener("beforeunload", beforeUnload)
    return () => window.removeEventListener("beforeunload", beforeUnload)
  }, [dirty])
}

export function useDiscardChanges(dirty: boolean, navigation?: RefObject<number>) {
  const dirtyRef = useRef(dirty)
  dirtyRef.current = dirty
  const form = useRef<string | null>(null)
  const reportDraft = useCallback((label: string | null) => {
    form.current = label
    // A user may edit while the next document is still loading.
    if (label && navigation) navigation.current++
  }, [navigation])
  const resolver = useRef<((allowed: boolean) => void) | null>(null)
  const [subject, setSubject] = useState("")
  const confirmDiscard = useCallback((scope: "all" | "form" = "all"): Promise<boolean> => {
    if (resolver.current) return Promise.resolve(false)
    const program = scope === "all" && dirtyRef.current
    const drafts = [program && "the open program", form.current].filter(Boolean)
    if (!drafts.length) return Promise.resolve(true)
    return new Promise((resolve) => { resolver.current = resolve; setSubject(drafts.join(" and ")) })
  }, [])
  const finish = useCallback((allowed: boolean) => {
    const resolve = resolver.current
    resolver.current = null
    setSubject("")
    resolve?.(allowed)
  }, [])
  useUnloadWarning(dirty)
  useEffect(() => {
    return () => {
      resolver.current?.(false)
      resolver.current = null
    }
  }, [])
  const discardDialog = <Dialog open={!!subject} onOpenChange={(value) => { if (!value) finish(false) }}>
    <DialogContent>
      <DialogHeader>
        <DialogTitle>Unsaved changes</DialogTitle>
        <DialogDescription>Discard edits to {subject}? Keep editing to review or save them.</DialogDescription>
      </DialogHeader>
      <DialogFooter>
        <Button variant="outline" onClick={() => finish(false)} autoFocus>Keep editing</Button>
        <Button onClick={() => finish(true)}>Discard changes</Button>
      </DialogFooter>
    </DialogContent>
  </Dialog>
  return { confirmDiscard, discardDialog, reportDraft, form }
}
