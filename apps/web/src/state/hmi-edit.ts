import { useSyncExternalStore } from "react"
import { documentVersion, fetchHmi, hmiOps, type HmiScreen } from "@/lib/api"
import type { HmiDoc } from "@/types/generated/HmiDoc"
import type { HmiOp } from "@/types/generated/HmiOp"

type Intent = {
  op: HmiOp
  // Some controls edit one property of a binding or action that the wire
  // format replaces as an object. Rebuild that operation against an
  // explicitly reviewed or locally committed document when advancing it.
  against?: (doc: HmiDoc) => HmiOp
}

type FieldInput = {
  base: HmiDoc
  nodeId: string
  original: string
  makeIntent: (text: string) => Intent | null
}

type FieldDraft = FieldInput & { text: string }
type QueuedEdit = Intent & {
  base: HmiDoc
  field?: { key: string; text: string }
}

type EditState = {
  fields: ReadonlyMap<string, FieldDraft>
  pending: QueuedEdit[]
  saving: boolean
  error: string | null
  saves: number
}

function editVersion(base: HmiDoc): string {
  const version = documentVersion(base)
  if (!version?.startsWith('"')) {
    throw new Error("Screen version unavailable. Reload from disk before applying your draft.")
  }
  return version
}

export class HmiEdits {
  private state: EditState = { fields: new Map(), pending: [], saving: false, error: null, saves: 0 }
  private listeners = new Set<() => void>()

  constructor(private screen: HmiScreen) {}

  snapshot = () => this.state

  subscribe = (listener: () => void) => {
    this.listeners.add(listener)
    return () => { this.listeners.delete(listener) }
  }

  private update(update: Partial<EditState>) {
    this.state = { ...this.state, ...update }
    this.listeners.forEach(listener => listener())
  }

  typeField(key: string, text: string, input: FieldInput) {
    const fields = new Map(this.state.fields)
    // Keep the document and conversion captured at the first keystroke.
    const original = fields.get(key) ?? input
    if (text === original.original) fields.delete(key)
    else fields.set(key, { ...original, text })
    this.update({ fields })
  }

  commitField(key: string) {
    const field = this.state.fields.get(key)
    const intent = field?.makeIntent(field.text)
    if (!field || !intent) return
    const fields = new Map(this.state.fields)
    fields.delete(key)
    this.update({ fields })
    this.enqueue(field.base, intent, { key, text: field.text })
  }

  enqueue(base: HmiDoc, intent: Intent, field?: QueuedEdit["field"]) {
    this.update({ pending: [...this.state.pending, { base, ...intent, field }] })
    if (!this.state.error) void this.save()
  }

  reapply(reviewed: HmiDoc) {
    if (this.state.error) void this.save(reviewed)
  }

  discard() {
    if (this.state.saving) return
    this.update({ fields: new Map(), pending: [], error: null })
  }

  private async save(reviewed?: HmiDoc) {
    if (this.state.saving) return
    this.update({ saving: true, error: null })
    try {
      let approved = reviewed ? this.state.pending.length : 0
      let approvedVersion = reviewed ? editVersion(reviewed) : undefined
      let ownWrite: { original: string; saved: string } | undefined
      while (this.state.pending.length) {
        const edit = this.state.pending[0]
        const original = documentVersion(edit.base)
        // Advance a queued edit only within this save sequence, using a
        // response for our own write. SSE and background reads cannot
        // confer a new version on any captured intent.
        const continuation = ownWrite?.original === original ? ownWrite?.saved : undefined
        const version = approvedVersion ?? continuation ?? editVersion(edit.base)
        let op = edit.op
        if (edit.against && version !== original) {
          const latest = reviewed && documentVersion(reviewed) === version
            ? reviewed : await fetchHmi(this.screen)
          if (documentVersion(latest) !== version) {
            throw new Error("The screen changed before the remaining draft could be applied. Reload it and review the draft.")
          }
          op = edit.against(latest)
        }
        const saved = await hmiOps(this.screen, version, [op])
        if (approved > 0) {
          approvedVersion = --approved > 0 ? saved : undefined
          ownWrite = undefined
        } else {
          ownWrite = { original: original ?? version, saved }
        }
        this.update({ pending: this.state.pending.slice(1), saves: this.state.saves + 1 })
      }
    } catch (error) {
      this.update({ error: String(error) })
    } finally {
      this.update({ saving: false })
    }
  }
}

// The workbench can unmount on navigation. Keep drafts for this IDE tab
// keyed by the project directory as well as its server selector and slug.
const editsByScreen = new Map<string, HmiEdits>()

export function hmiEditsFor(key: string, screen: HmiScreen): HmiEdits {
  let edits = editsByScreen.get(key)
  if (!edits) {
    edits = new HmiEdits(screen)
    editsByScreen.set(key, edits)
  }
  return edits
}

export function useHmiEdits(edits: HmiEdits) {
  return useSyncExternalStore(edits.subscribe, edits.snapshot)
}
