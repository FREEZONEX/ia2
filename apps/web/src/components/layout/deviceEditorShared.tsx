import { Link2, Save, X } from "@/components/ui/icons"
import { useCallback, useEffect, useMemo, useState } from "react"

import { Button } from "@/components/ui/button"
import { EnumSelect } from "@/components/ui/enum-select"
import { Input } from "@/components/ui/input"
import { PaneHeader } from "@/components/ui/pane-header"
import { ErrorBox } from "@/components/ui/error-box"
import { fetchDevice } from "@/lib/api"
import { DocumentReloadButton, useDocumentDraft } from "@/lib/use-document-draft"
import type { Device } from "@/types/generated/Device"
import type { Direction } from "@/types/generated/Direction"
import type { IoMap } from "@/types/generated/IoMap"
import type { Mapping } from "@/types/generated/Mapping"
import type { VariableInfo } from "@/types/generated/VariableInfo"
import { PlcReading } from "./IoFeedback"
import { mappedSlot } from "./ioWiring"

// ============================================================
//  Shared plumbing for the per-protocol device editors
// ============================================================

/** Bundled props the Linked-to column needs from the runtime. Passed down
 * to every protocol editor so each channel row can render the same
 * LinkedToCell. */
export type LinkProps = {
  deviceName: string
  iomap: IoMap
  saveIomap: (next: IoMap) => Promise<void>
  apps: string[]
  varsByApp: Record<string, VariableInfo[]>
}

/** Common shape of every protocol editor: the device to edit, a save
 * callback, and the linked-to plumbing. */
export type DeviceEditorProps = {
  device: Device
  onSave: (device: Device) => Promise<void>
  link: LinkProps
}

/**
 * Draft/dirty scaffold shared by all protocol editors: retain the document
 * version with local edits, refresh only clean forms, and derive `dirty` by
 * value comparison. Each editor keeps its own one-line `update` (typed to
 * its narrowed variant) because `Device` is a discriminated union — a
 * union-wide `Partial<Device>` would only expose the keys common to every
 * protocol.
 */
export function useDeviceDraft(device: Device) {
  const state = useDocumentDraft(device, device.name, "device " + device.name)
  return { ...state, reload: () => state.reload(() => fetchDevice(device.name)) }
}

/** The name + protocol + modified badges + Save button strip atop each
 * editor. `protocol` is the display label ("modbus" / "ethercat" /
 * "opc ua"). */
export function DeviceSaveBar({
  name,
  protocol,
  dirty,
  onSave,
  reload,
  conflict,
  validation,
  validationActions,
}: {
  name: string
  protocol: string
  dirty: boolean
  onSave: () => Promise<void>
  reload: () => Promise<void>
  conflict: boolean
  validation?: string
  validationActions?: React.ReactNode
}) {
  const [saving, setSaving] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const save = useCallback(async () => {
    if (saving || !dirty || validation) return
    setSaving(true)
    setError(null)
    try {
      await onSave()
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e))
    } finally {
      setSaving(false)
    }
  }, [saving, dirty, onSave, validation])

  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (!(event.metaKey || event.ctrlKey) || event.key.toLowerCase() !== "s") return
      if (document.querySelector('[role="dialog"], [role="alertdialog"]')) return
      if ((event.target as Element | null)?.closest?.('[aria-label="Monitor"]')) return
      event.preventDefault()
      if (dirty) void save()
    }
    window.addEventListener("keydown", onKey, true)
    return () => window.removeEventListener("keydown", onKey, true)
  }, [dirty, save])
  return (
    <>
      <PaneHeader
        title={<span title={name}>{name}</span>}
        description={protocol}
        meta={dirty ? <span className="text-warn">Unsaved changes</span> : undefined}
        actions={
          <>
            <DocumentReloadButton saving={saving} reload={reload} conflict={conflict} />
            <Button size="sm" onClick={() => void save()} disabled={!dirty || saving || !!validation} aria-busy={saving}>
              <Save className="size-4" />
              {saving ? "Saving…" : "Save changes"}
            </Button>
          </>
        }
      />
      {(validation || error) && (
        <div role="alert" className="mx-4 mb-2 flex min-h-0 flex-wrap items-center gap-2 overflow-auto">
          <ErrorBox className="max-h-20 min-w-0 flex-[1_1_14rem] whitespace-pre-wrap wrap-anywhere">
            {validation || error}
          </ErrorBox>
          {validation && validationActions}
        </div>
      )}
    </>
  )
}

/** Section title, optionally with a right-aligned action (an
 * "Add …" button). */
export function SectionHeader({
  title,
  action,
}: {
  title: string
  action?: React.ReactNode
}) {
  return <div className="mb-4 flex flex-wrap items-center justify-between gap-2">
    <h2 className="font-heading text-xl font-medium">{title}</h2>{action}
  </div>
}

/** Quiet placeholder shown when a channel/slave/tag table is
 * empty. */
export function EmptyBox({ children }: { children: React.ReactNode }) {
  return (
    <div className="bg-muted/40 px-4 py-6 text-[13px] leading-6 text-muted-foreground">
      {children}
    </div>
  )
}

// ============================================================
//  LinkedToCell — shared across every protocol's channel rows
// ============================================================

/** Stable string key for one Mapping → used to identify pills for removal. */
function mappingKey(m: Mapping): string {
  return `${m.application}::${m.variable}::${m.direction}`
}

export function LinkedToCell({
  channelName,
  link,
  readOnly = false,
  unsaved = false,
  fresh,
}: {
  channelName: string
  link: LinkProps
  readOnly?: boolean
  unsaved?: boolean
  fresh?: boolean
}) {
  const [adding, setAdding] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [pending, setPending] = useState(false)
  const attempt = async (operation: () => Promise<void>) => {
    if (pending || unsaved) return
    setError(null)
    setPending(true)
    try {
      await operation()
    } catch (e) {
      setError(String(e))
    } finally {
      setPending(false)
    }
  }
  const [draft, setDraft] = useState<{
    application: string
    variable: string
    direction: Direction
  }>({
    application: link.apps[0] ?? "",
    variable: "",
    direction: readOnly ? "input" : "output",
  })

  const bindings = useMemo(
    () =>
      link.iomap.mappings.filter(
        (m) => m.device === link.deviceName && m.channel === channelName,
      ),
    [link.iomap, link.deviceName, channelName],
  )

  // Variables for the currently-selected app, used for the variable input
  // datalist. Empty array if the app hasn't been fetched yet.
  const appVars = link.varsByApp[draft.application] ?? []
  const varListId = `link-vars-${link.deviceName}-${channelName}-${draft.application || "_"}`

  const remove = async (target: Mapping) => {
    const next: IoMap = {
      ...link.iomap,
      mappings: link.iomap.mappings.filter(
        (m) => m.device !== link.deviceName || mappingKey(m) !== mappingKey(target) || m.channel !== channelName,
      ),
    }
    await link.saveIomap(next)
  }

  const commit = async () => {
    const variable = draft.variable.trim()
    if (!variable || !draft.application || !channelName) return
    const direction = readOnly ? "input" : draft.direction
    const slot = mappedSlot(link.apps, draft.application, variable)
    const sameVariable = (m: Mapping) => mappedSlot(link.apps, m.application, m.variable) === slot
    const source = link.iomap.mappings.find((m) => m.direction === "input" && sameVariable(m) &&
      (m.device !== link.deviceName || m.channel !== channelName))
    if (direction === "input" && source) {
      setError(`Already reading from ${source.device}/${source.channel}. Unlink that input before changing its source.`)
      return
    }
    const writer = bindings.find((m) => m.direction === "output" && !sameVariable(m))
    if (direction === "output" && writer) {
      setError(`Already driven by ${writer.application}.${writer.variable}. Unlink it before assigning a different output.`)
      return
    }
    const newMapping: Mapping = {
      application: draft.application,
      variable,
      direction,
      device: link.deviceName,
      channel: channelName,
    }
    // De-duplicate: if an identical mapping already exists, skip the write.
    const exists = link.iomap.mappings.some(
      (m) =>
        sameVariable(m) &&
        m.direction === newMapping.direction &&
        m.device === newMapping.device &&
        m.channel === newMapping.channel,
    )
    if (!exists) {
      await link.saveIomap({
        ...link.iomap,
        mappings: [...link.iomap.mappings, newMapping],
      })
    }
    setDraft((d) => ({ ...d, variable: "" }))
    setAdding(false)
  }

  // Channels with empty names can't be bound (iomap targets by name string).
  if (!channelName) {
    return (
      <span className="text-xs italic text-muted-foreground">
        (name this channel first)
      </span>
    )
  }

  return (
    <div className="flex flex-wrap items-center gap-1">
      {bindings.map((m) => (
        <span
          key={mappingKey(m)}
          className="inline-flex min-h-7 max-w-full items-center gap-1 rounded-md bg-muted/40 px-2 py-1 text-xs font-mono"
          title={`${m.application}.${m.variable} (${m.direction === "input" ? "bus → var" : "var → bus"})`}
        >
          <span
            className={
              m.direction === "input"
                ? "text-muted-foreground"
                : "text-highlight"
            }
          >
            {m.direction === "input" ? "←" : "→"}
          </span>
          <span className="truncate max-w-[20ch]">
            {m.application}.{m.variable}
          </span>
          {fresh != null && !unsaved && (
            <span className="max-w-[18ch] truncate">
              <PlcReading application={m.application} variable={m.variable} mapping={m} fresh={fresh} />
            </span>
          )}
          <button
            type="button"
            onClick={() => void attempt(() => remove(m))}
            className="inline-flex size-6 shrink-0 items-center justify-center rounded text-muted-foreground hover:bg-accent/40 hover:text-destructive"
            disabled={pending || unsaved}
            title="Unlink"
            aria-label={`Unlink ${m.application}.${m.variable} from ${channelName}`}
          >
            <X className="size-3" />
          </button>
        </span>
      ))}
      {error && <span role="alert" className="text-xs text-destructive">{error}</span>}
      {unsaved ? (
        bindings.length === 0 && <span className="text-xs text-muted-foreground">—</span>
      ) : adding ? (
        <div className="flex flex-wrap items-center gap-2 bg-muted/40 p-2">
          <EnumSelect
            aria-label={`Instance for ${channelName}`}
            value={draft.application}
            disabled={pending}
            onValueChange={(v) => setDraft({ ...draft, application: v })}
            options={link.apps.map((a) => ({ value: a, label: a }))}
            placeholder="Instance"
            className="h-7 w-32 text-xs"
          />
          <Input
            disabled={pending}
            aria-label={`Variable for ${channelName}`}
            list={varListId}
            value={draft.variable}
            onChange={(e) => setDraft({ ...draft, variable: e.target.value })}
            onKeyDown={(e) => {
              if (e.key === "Enter") void attempt(commit)
              if (e.key === "Escape") setAdding(false)
            }}
            placeholder="variable"
            className="h-7 w-32 text-xs"
            autoFocus
          />
          <datalist id={varListId}>
            {appVars.map((v) => (
              <option key={v.name} value={v.name}>
                {v.type_name} · {v.direction}
              </option>
            ))}
          </datalist>
          <EnumSelect<Direction>
            aria-label={`Direction for ${channelName}`}
            value={readOnly ? "input" : draft.direction}
            disabled={readOnly || pending}
            onValueChange={(v) => setDraft({ ...draft, direction: v })}
            options={[
              { value: "output", label: "→ output" },
              { value: "input", label: "← input" },
            ]}
            className="h-7 w-24 text-xs"
          />
          <Button
            size="sm"
            variant="outline"
            onClick={() => void attempt(commit)}
            disabled={pending || !draft.variable.trim() || !draft.application}
            className="h-7 px-2 text-xs"
          >
            Link
          </Button>
          <button
            type="button"
            disabled={pending}
            onClick={() => setAdding(false)}
            className="inline-flex size-7 shrink-0 items-center justify-center rounded text-muted-foreground hover:bg-accent/40 hover:text-foreground"
            title="Cancel"
          >
            <X className="size-3" />
          </button>
        </div>
      ) : (
        <button
          type="button"
          onClick={() => {
            setError(null)
            setAdding(true)
            // If the previously-chosen app no longer exists, fall back.
            setDraft((d) => ({
              ...d,
              application: link.apps.includes(d.application) ? d.application : link.apps[0] ?? "",
              direction: readOnly ? "input" : d.direction,
            }))
          }}
          className="inline-flex min-h-8 items-center gap-1 rounded-md px-2 py-1 text-xs text-muted-foreground hover:bg-accent/40 hover:text-foreground"
          title="Link this channel to a POU variable"
        >
          <Link2 className="size-3" />
          {bindings.length ? <span className="sr-only">Link variable</span> : "Link variable"}
        </button>
      )}
    </div>
  )
}
