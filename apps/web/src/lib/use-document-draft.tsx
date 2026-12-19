import { useCallback, useContext, useEffect, useLayoutEffect, useRef, useState, type SetStateAction } from "react"
import { Button } from "@/components/ui/button"
import { documentVersion, withDocumentVersion } from "@/lib/api"
import { DraftContext, useUnloadWarning } from "./use-discard-changes"

const sameContent = (a: object, b: object) => a === b || JSON.stringify(a) === JSON.stringify(b)

/** Keep a dirty form and the version it was edited from together. A background
 * GET may refresh the incoming document, never a dirty draft's base. */
export function useDocumentDraft<T extends object>(incoming: T, identity: string, label = "this form") {
  const [state, setState] = useState({ base: incoming, draft: incoming, identity, acknowledged: incoming })
  const currentIdentity = useRef(identity)
  currentIdentity.current = identity
  const incomingRef = useRef(incoming)
  incomingRef.current = incoming
  const reloadSeqRef = useRef(0)
  const lastSave = useRef(0)
  const submitted = useRef<T | null>(null)
  useEffect(() => {
    const saved = submitted.current
    const ownSave = saved !== null && sameContent(saved, incoming)
    if (ownSave) submitted.current = null
    setState((current) => {
      // A save acknowledges the exact version that was sent. Keep any
      // typing since then, but base its next save on this acknowledgement.
      // A change notification can arrive before the PUT response. Preserve
      // the live draft's rows even when they still match what we sent.
      if (ownSave && current.identity === identity && documentVersion(saved) === documentVersion(current.base)) {
        return { base: incoming, draft: withDocumentVersion(current.draft, incoming), identity, acknowledged: incoming }
      }
      if (current.identity !== identity || sameContent(current.draft, current.base) ||
          sameContent(current.draft, incoming)) {
        return { base: incoming, draft: incoming, identity, acknowledged: incoming }
      }
      return current
    })
  }, [incoming, identity])
  const dirty = !sameContent(state.draft, state.base)
  const conflict = dirty && incoming !== state.acknowledged && (
    documentVersion(incoming) !== documentVersion(state.base) || !sameContent(incoming, state.base)
  )
  useUnloadWarning(dirty)
  const report = useContext(DraftContext)
  useLayoutEffect(() => {
    if (!dirty || !report) return
    report(label)
    return () => report(null)
  }, [dirty, report, label, state.draft])
  const setDraft = (next: SetStateAction<T>) => {
    reloadSeqRef.current++
    setState((current) => ({
      ...current, draft: typeof next === "function" ? next(current.draft) : next,
    }))
  }
  const save = useCallback(async (persist: (next: T) => Promise<void>) => {
    lastSave.current = ++reloadSeqRef.current
    submitted.current = state.draft
    try {
      await persist(state.draft)
    } catch (error) {
      if (submitted.current === state.draft) submitted.current = null
      throw error
    }
  }, [state.draft])
  const reload = async (load: () => Promise<T>) => {
    if (dirty && !window.confirm("Discard local changes and reload the latest document from disk?")) return
    const seq = ++reloadSeqRef.current
    const fresh = await load()
    if (currentIdentity.current !== identity || seq < lastSave.current) return
    if (seq !== reloadSeqRef.current) throw new Error("The form changed while loading. Your edits were kept.")
    submitted.current = null
    setState({ base: fresh, draft: fresh, identity, acknowledged: incomingRef.current })
  }
  return { draft: state.draft, setDraft, dirty, conflict, save, reload }
}

export function DocumentReloadButton({ reload, conflict = false, saving }: {
  saving: boolean
  reload: () => Promise<void>
  conflict?: boolean
}) {
  const [pending, setPending] = useState(false)
  const [error, setError] = useState<string | null>(null)
  useEffect(() => { if (saving) setError(null) }, [saving])
  return <>
    <Button size="sm" variant="outline" disabled={pending || saving} onClick={async () => {
      setPending(true)
      setError(null)
      try { await reload() } catch (e) { setError(e instanceof Error ? e.message : String(e)) } finally { setPending(false) }
    }} title="Reload from disk (asks before discarding local changes)">
      {conflict ? "Changed on disk · Reload" : "Reload from disk"}
    </Button>
    {error && <span role="alert" className="text-destructive">{error}</span>}
  </>
}
