import { Button } from "@/components/ui/button"
import { EmptyState } from "@/components/ui/empty-state"
import { useConnected, useLastSnapshot, useSnapshotFresh } from "@/state/live-feed"
import type { HmiDoc } from "@/types/generated/HmiDoc"
import { HmiConfirmDialog, useHmiActions } from "./HmiCanvasActions"
import { HmiCanvasLayout, type BeginHmiMove, type BeginHmiResize } from "./HmiCanvasLayout"
import type { CanvasMode } from "./canvas-viewport"
import { useHmiHost } from "./host"
import { useHmiDocument } from "./use-hmi-document"
import { useHmiHistory } from "./use-hmi-history"

export type { CanvasMode } from "./canvas-viewport"

/** Shared by the IDE and standalone panel. Their HmiHost supplies all I/O. */
export function HmiCanvas({
  path, project, mode, selected, onSelect, onDocLoaded, refreshToken, beginMove, beginResize,
}: {
  path: string
  project?: string
  mode: CanvasMode
  selected: string | null
  onSelect: (id: string | null) => void
  onDocLoaded?: (doc: HmiDoc | null) => void
  refreshToken?: number
  beginMove?: BeginHmiMove
  beginResize?: BeginHmiResize
}) {
  const host = useHmiHost()
  const { loaded, loadError, load, isCurrentRevision, spawn } =
    useHmiDocument(host, path, project, onDocLoaded, refreshToken)
  const doc = loaded?.doc ?? null
  const snapshot = useLastSnapshot()
  const connected = useConnected()
  const snapshotFresh = useSnapshotFresh()
  const history = useHmiHistory(host, doc, snapshot)
  const { pending, actionError, requestAction, cancel, confirm } =
    useHmiActions({ host, path, mode, loaded, loadError, isCurrentRevision })

  const fallback = loadError
    ? <EmptyState title="Screen unavailable" description={loadError}
        actions={<Button variant="outline" onClick={() => void load()}>Retry</Button>} />
    : !doc ? <EmptyState title="Loading screen…" /> : null

  return (
    <div className="relative flex h-full min-h-0 min-w-0 flex-col bg-muted">
      <HmiCanvasLayout
        doc={doc} path={path} mode={mode} selected={selected} onSelect={onSelect}
        beginMove={beginMove} beginResize={beginResize} snapshot={snapshot} snapshotFresh={snapshotFresh}
        connected={connected} spawn={spawn} history={history}
        requestAction={requestAction} fallback={fallback} actionError={actionError}
      />
      {!fallback && pending && <HmiConfirmDialog pending={pending} onCancel={cancel} onConfirm={confirm} />}
      {!fallback && actionError && (
        <div role="alert" className="shrink-0 border-t border-destructive/30 bg-background px-4 py-2 text-xs text-destructive">
          {actionError.message}
        </div>
      )}
    </div>
  )
}
