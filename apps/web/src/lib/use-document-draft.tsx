import { useCallback, useContext, useEffect, useLayoutEffect, useRef, useState, type SetStateAction } from "react"
import { Button } from "@/components/ui/button"
import { documentVersion, withDocumentVersion } from "@/lib/api"
import { DraftContext, useUnloadWarning } from "./use-discard-changes"

const sameContent = (a: object, b: object) => a === b || JSON.stringify(a) === JSON.stringify(b)

/** Return the submitted document with the version issued by PUT. A save
 * that no longer belongs to the open project has no result for this form. */
export type SaveDocument<T> = (next: T) => Promise<T | void>

/** Keep a dirty form and the version it was edited from together. A background
 * GET may refresh the incoming document, never a dirty draft's base. */
export function useDocumentDraft<T extends object>(incoming: T, identity: string, label = "this form") {
  const [state, setState] = useState({ base: incoming, draft: incoming, identity, acknowledged: incoming })
  const [saving, setSaving] = useState(false)
  const currentIdentity = useRef(identity)
  currentIdentity.current = identity
  const incomingRef = useRef(incoming)
  incomingRef.current = incoming
  const reloadSeqRef = useRef(0)
  const lastSave = useRef(0)
  const dirty = saving || !sameContent(state.draft, state.base)
  useLayoutEffect(() => {
    // GET and PUT can land in the same render. A GET may omit optional
    // fields (e.g. rs485: null), so it cannot identify our own write.
    // Reconsider a deferred refresh when the user undoes the last edit.
    if (saving) return
    setState((current) => {
      if (current.identity === identity && current.acknowledged === incoming) return current
      if (current.identity !== identity || sameContent(current.draft, current.base) ||
          sameContent(current.draft, incoming)) {
        return { base: incoming, draft: incoming, identity, acknowledged: incoming }
      }
      return current
    })
  }, [incoming, identity, saving, dirty])
  const version = documentVersion(state.base)
  const conflict = !saving && dirty && incoming !== state.acknowledged &&
    (version ? documentVersion(incoming) !== version : !sameContent(incoming, state.base))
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
  const save = useCallback(async (persist: SaveDocument<T>) => {
    const seq = ++reloadSeqRef.current
    lastSave.current = seq
    setSaving(true)
    try {
      const saved = await persist(state.draft)
      if (!saved || seq !== lastSave.current) return
      // Only the submitted values became the new base. Keep edits made
      // during the request, including an edit back to the previous value.
      setState((current) => current.identity !== state.identity ? current : {
        ...current,
        base: saved,
        draft: current.draft === state.draft ? saved : withDocumentVersion(current.draft, saved),
      })
    } finally {
      if (seq === lastSave.current) setSaving(false)
    }
  }, [state.draft, state.identity])
  const reload = async (load: () => Promise<T>) => {
    if (dirty && !window.confirm("Discard local changes and reload the latest document from disk?")) return
    const seq = ++reloadSeqRef.current
    const fresh = await load()
    if (currentIdentity.current !== identity || seq < lastSave.current) return
    if (seq !== reloadSeqRef.current) throw new Error("The form changed while loading. Your edits were kept.")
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
