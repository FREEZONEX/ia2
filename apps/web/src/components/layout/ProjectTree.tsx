import { useMemo, useState } from "react"
import {
  Clock,
  Cable,
  ChevronDown,
  ChevronRight,
  Cpu,
  FileCode2,
  Folder,
  FolderOpen,
  FolderPlus,
  Library,
  Network,
  Plus,
  Server,
} from "@/components/ui/icons"

import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog"
import { Button } from "@/components/ui/button"
import { ImportLibraryDialog } from "@/components/dialogs/ImportLibraryDialog"
import { NewDeviceDialog } from "@/components/dialogs/NewDeviceDialog"
import { NewEdgeDialog } from "@/components/dialogs/NewEdgeDialog"
import { NewFolderDialog } from "@/components/dialogs/NewFolderDialog"
import { NewPouDialog } from "@/components/dialogs/NewPouDialog"
import { importLibrary, removeLibrary } from "@/lib/api"
import {
  ContextMenu,
  ContextMenuContent,
  ContextMenuItem,
  ContextMenuSeparator,
  ContextMenuTrigger,
} from "@/components/ui/context-menu"
import { cn } from "@/lib/utils"
import { buildTree, type TreeNode } from "@/lib/project-tree"
import { useRuntime } from "@/state/runtime"
import { HmiSection } from "./HmiSection"
import type { PouType } from "@/types/generated/PouType"
import type { PouFile } from "@/types/generated/PouFile"
import type { Device } from "@/types/generated/Device"
import type { Edge } from "@/types/generated/Edge"
import type { Protocol } from "@/types/generated/Protocol"

export function ProjectTree() {
  const {
    project,
    view,
    currentPou,
    currentDevice,
    currentEdge,
    attached,
    selectPou,
    selectDevice,
    selectEdge,
    openIoMap,
    openTasks,
    deletePou,
    deleteDevice,
    deleteEdge,
  } = useRuntime()

  // Section open/close. Persists across re-renders so toggling a sibling
  // folder doesn't collapse the section.
  const [appsOpen, setAppsOpen] = useState(true)
  const [librariesExpanded, setLibrariesOpen] = useState<boolean | null>(null)
  const [devicesExpanded, setDevicesOpen] = useState<boolean | null>(null)
  const [edgesExpanded, setEdgesOpen] = useState<boolean | null>(null)
  const [importDialogOpen, setImportDialogOpen] = useState(false)

  // Folder open-state keyed by `section/path` so each section is independent.
  const [openFolders, setOpenFolders] = useState<Record<string, boolean>>({})
  const toggleFolder = (key: string) =>
    setOpenFolders((prev) => ({ ...prev, [key]: !(prev[key] ?? true) }))

  // Controlled NewFolder / NewPou / NewDevice dialogs — opened from the
  // folder context menu with a known parent path.
  const [folderDialog, setFolderDialog] = useState<{
    section: "applications" | "devices" | "edges"
    parent: string
  } | null>(null)
  const [pouDialog, setPouDialog] = useState<{ parent: string } | null>(null)
  const [deviceDialog, setDeviceDialog] = useState<{ parent: string } | null>(
    null,
  )
  const [edgeDialog, setEdgeDialog] = useState<{ parent: string } | null>(null)
  const [confirmAction, setConfirmAction] = useState<{
    title: string
    description: string
    confirmLabel: string
    run: () => Promise<void>
  } | null>(null)
  const [confirmBusy, setConfirmBusy] = useState(false)
  const [treeNotice, setTreeNotice] = useState<string | null>(null)

  // Imported library blocks live under the reserved `lib/<library>/`
  // POU subtree. They're project POUs as far as compile/deploy are
  // concerned, but the tree presents them as a separate read-only
  // "Libraries" section so they don't drown the user's own programs.
  const { ownPous, ownPouFolders, libraryGroups } = useMemo(() => {
    const pous = project?.pous ?? []
    const folders = project?.pou_folders ?? []
    const own = pous.filter((p) => !p.path.startsWith("lib/"))
    const groups = new Map<string, PouFile[]>()
    for (const p of pous) {
      if (!p.path.startsWith("lib/")) continue
      const lib = p.path.split("/")[1] ?? ""
      if (!groups.has(lib)) groups.set(lib, [])
      groups.get(lib)!.push(p)
    }
    for (const blocks of groups.values()) {
      blocks.sort((a, b) => a.path.localeCompare(b.path))
    }
    return {
      ownPous: own,
      ownPouFolders: folders.filter(
        (f) => f !== "lib" && !f.startsWith("lib/"),
      ),
      libraryGroups: [...groups.entries()].sort(([a], [b]) =>
        a.localeCompare(b),
      ),
    }
  }, [project])

  const pouTree = useMemo(
    () =>
      project
        ? buildTree<PouFile>(ownPous, ownPouFolders, (p) => p.path)
        : [],
    [project, ownPous, ownPouFolders],
  )

  const deviceTree = useMemo(
    () =>
      project
        ? buildTree<Device>(project.devices, project.device_folders, (d) => d.name)
        : [],
    [project],
  )

  const edgeTree = useMemo(
    () =>
      project
        ? buildTree<Edge>(project.edges, project.edge_folders, (e) => e.name)
        : [],
    [project],
  )

  const librariesOpen = librariesExpanded ?? (libraryGroups.length > 0)
  const devicesOpen = devicesExpanded ?? (deviceTree.length > 0)
  const edgesOpen = edgesExpanded ?? (edgeTree.length > 0)
  if (!project) return null

  return (
    <div className="text-sm">
      <h2 className="ia2-nav-group">Logic</h2>
      <SectionHeader
        label="POUs"
        open={appsOpen}
        count={ownPous.length}
        onToggle={() => setAppsOpen(!appsOpen)}
        action={
          <SectionActions
            onAddItem={() => setPouDialog({ parent: "" })}
            onAddFolder={() =>
              setFolderDialog({ section: "applications", parent: "" })
            }
            itemTitle="New POU"
            folderTitle="New folder"
          />
        }
      />
      {appsOpen && (
        <TreeChildren
          nodes={pouTree}
          depth={0}
          renderItem={(node) => (
            <PouItem
              node={node}
              active={view === "app" && currentPou?.path === node.path}
              onOpen={() => selectPou(node.path)}
              onDelete={() => {
                const label = pouDisplayLabel(node.path, node.item)
                setConfirmAction({
                  title: "Delete POU",
                  description: `Delete POU file "${label}"? This removes the file from the project.`,
                  confirmLabel: "Delete",
                  run: () => deletePou(node.path),
                })
              }}
            />
          )}
          folderContextMenu={(folder) => (
            <>
              <ContextMenuItem
                onSelect={() => setPouDialog({ parent: folder.path })}
              >
                New POU here…
              </ContextMenuItem>
              <ContextMenuItem
                onSelect={() =>
                  setFolderDialog({
                    section: "applications",
                    parent: folder.path,
                  })
                }
              >
                New folder here…
              </ContextMenuItem>
            </>
          )}
          openFolders={openFolders}
          toggleFolder={toggleFolder}
          section="apps"
          emptyHint={
            ownPous.length === 0 && ownPouFolders.length === 0
              ? "No POUs yet — click + to create one."
              : null
          }
        />
      )}

      <SectionHeader
        label="Libraries"
        open={librariesOpen}
        count={libraryGroups.length}
        onToggle={() => setLibrariesOpen(!librariesOpen)}
        action={
          <button
            type="button"
            title="Import library blocks…"
            aria-label="Import library blocks"
            onClick={(e) => {
              e.stopPropagation()
              setImportDialogOpen(true)
            }}
            className="flex size-7 shrink-0 items-center justify-center rounded text-muted-foreground hover:bg-accent hover:text-foreground focus-visible:outline-2 focus-visible:outline-offset-[-2px] focus-visible:outline-ring"
          >
            <Plus className="size-3.5" />
          </button>
        }
      />
      {librariesOpen && (
        <>
          {libraryGroups.length === 0 && (
            <div
              className="px-2 py-2 text-xs leading-relaxed text-muted-foreground"
              style={{ paddingLeft: pad(1) }}
            >
              No libraries imported — click + to browse.
            </div>
          )}
          {libraryGroups.map(([lib, blocks]) => (
            <LibraryGroup
              key={lib}
              name={lib}
              blocks={blocks}
              open={openFolders[`libs/${lib}`] ?? true}
              onToggle={() => toggleFolder(`libs/${lib}`)}
              activePath={view === "app" ? currentPou?.path ?? null : null}
              onOpenBlock={(path) => selectPou(path)}
              onUpdate={() => {
                setTreeNotice(null)
                void importLibrary(lib).catch((e) =>
                  setTreeNotice(`Update "${lib}" failed: ${String(e)}`),
                )
              }}
              onRemove={() => {
                setConfirmAction({
                  title: `Remove library "${lib}"`,
                  description: `Remove ${blocks.length} block file(s) from this project? POUs that call its blocks will stop compiling until you re-import.`,
                  confirmLabel: "Remove library",
                  run: async () => {
                    await removeLibrary(lib)
                  },
                })
              }}
            />
          ))}
        </>
      )}

      <SingletonSectionHeader
        label="Tasks"
        count={`${project.tasks.tasks.length}·${project.tasks.programs.length}`}
        countTitle={`${project.tasks.tasks.length} tasks · ${project.tasks.programs.length} program bindings`}
        active={view === "tasks"}
        onOpen={() => void openTasks()}
      />

      <h2 className="ia2-nav-group">Field connections</h2>
      <SectionHeader
        label="Devices"
        open={devicesOpen}
        count={project.devices.length}
        onToggle={() => setDevicesOpen(!devicesOpen)}
        action={
          <SectionActions
            onAddItem={() => setDeviceDialog({ parent: "" })}
            onAddFolder={() =>
              setFolderDialog({ section: "devices", parent: "" })
            }
            itemTitle="New device"
            folderTitle="New folder"
          />
        }
      />
      {devicesOpen && (
        <TreeChildren
          nodes={deviceTree}
          depth={0}
          renderItem={(node) => (
            <DeviceItem
              node={node}
              active={
                view === "device" && currentDevice?.name === node.path
              }
              onOpen={() => selectDevice(node.path)}
              onDelete={() => {
                setConfirmAction({
                  title: "Delete device",
                  description: `Delete device "${node.path}"? Any IO mappings referencing it will need to be updated.`,
                  confirmLabel: "Delete",
                  run: () => deleteDevice(node.path),
                })
              }}
            />
          )}
          folderContextMenu={(folder) => (
            <>
              <ContextMenuItem
                onSelect={() => setDeviceDialog({ parent: folder.path })}
              >
                New device here…
              </ContextMenuItem>
              <ContextMenuItem
                onSelect={() =>
                  setFolderDialog({
                    section: "devices",
                    parent: folder.path,
                  })
                }
              >
                New folder here…
              </ContextMenuItem>
            </>
          )}
          openFolders={openFolders}
          toggleFolder={toggleFolder}
          section="devices"
          emptyHint={
            project.devices.length === 0 && project.device_folders.length === 0
              ? "No devices yet — click + to add one."
              : null
          }
        />
      )}

      <SingletonSectionHeader
        label="IO Mapping"
        count={project.iomap.mappings.length}
        countTitle={`${project.iomap.mappings.length} variable ↔ channel bindings`}
        active={view === "iomap"}
        onOpen={() => void openIoMap()}
      />

      <h2 className="ia2-nav-group">Runtime &amp; panels</h2>
      <SectionHeader
        label="Edges"
        open={edgesOpen}
        count={project.edges.length}
        onToggle={() => setEdgesOpen(!edgesOpen)}
        action={
          <SectionActions
            onAddItem={() => setEdgeDialog({ parent: "" })}
            onAddFolder={() =>
              setFolderDialog({ section: "edges", parent: "" })
            }
            itemTitle="New edge"
            folderTitle="New folder"
          />
        }
      />
      {edgesOpen && (
        <TreeChildren
          nodes={edgeTree}
          depth={0}
          renderItem={(node) => (
            <EdgeItem
              node={node}
              active={view === "edge" && currentEdge?.name === node.path}
              attached={attached?.name === node.path}
              onOpen={() => selectEdge(node.path)}
              onDelete={() => {
                setConfirmAction({
                  title: "Delete edge",
                  description: `Delete edge target "${node.path}"?`,
                  confirmLabel: "Delete",
                  run: () => deleteEdge(node.path),
                })
              }}
            />
          )}
          folderContextMenu={(folder) => (
            <>
              <ContextMenuItem
                onSelect={() => setEdgeDialog({ parent: folder.path })}
              >
                New edge here…
              </ContextMenuItem>
              <ContextMenuItem
                onSelect={() =>
                  setFolderDialog({ section: "edges", parent: folder.path })
                }
              >
                New folder here…
              </ContextMenuItem>
            </>
          )}
          openFolders={openFolders}
          toggleFolder={toggleFolder}
          section="edges"
          emptyHint={
            project.edges.length === 0 && project.edge_folders.length === 0
              ? "No edges yet — click + to add a deploy target."
              : null
          }
        />
      )}

      <HmiSection />

      {/* Controlled dialogs popped open by folder context menus. */}
      {folderDialog && (
        <NewFolderDialog
          open
          onOpenChange={(o) => {
            if (!o) setFolderDialog(null)
          }}
          section={folderDialog.section}
          parent={folderDialog.parent}
        />
      )}
      {pouDialog && (
        <NewPouDialog
          open
          onOpenChange={(o) => {
            if (!o) setPouDialog(null)
          }}
          parent={pouDialog.parent}
        />
      )}
      {deviceDialog && (
        <NewDeviceDialog
          open
          onOpenChange={(o) => {
            if (!o) setDeviceDialog(null)
          }}
          parent={deviceDialog.parent}
        />
      )}
      {edgeDialog && (
        <NewEdgeDialog
          open
          onOpenChange={(o) => {
            if (!o) setEdgeDialog(null)
          }}
          parent={edgeDialog.parent}
        />
      )}
      {importDialogOpen && (
        <ImportLibraryDialog
          open
          onOpenChange={(o) => {
            if (!o) setImportDialogOpen(false)
          }}
        />
      )}
      {treeNotice && (
        <div
          role="alert"
          className="mx-2 mt-2 rounded border border-destructive/30 bg-destructive/10 px-2.5 py-1.5 text-xs text-destructive"
        >
          <div className="flex items-start justify-between gap-2">
            <span className="break-words">{treeNotice}</span>
            <button
              type="button"
              onClick={() => setTreeNotice(null)}
              className="shrink-0 underline underline-offset-2"
            >
              Dismiss
            </button>
          </div>
        </div>
      )}
      <Dialog
        open={confirmAction !== null}
        onOpenChange={(o) => {
          if (!o && !confirmBusy) setConfirmAction(null)
        }}
      >
        <DialogContent className="sm:max-w-md">
          <DialogHeader>
            <DialogTitle className="text-[15px]">{confirmAction?.title}</DialogTitle>
            <DialogDescription>{confirmAction?.description}</DialogDescription>
          </DialogHeader>
          <DialogFooter>
            <Button
              type="button"
              variant="outline"
              size="sm"
              disabled={confirmBusy}
              onClick={() => setConfirmAction(null)}
            >
              Cancel
            </Button>
            <Button
              type="button"
              variant="destructive"
              size="sm"
              disabled={confirmBusy}
              onClick={() => {
                if (!confirmAction) return
                const action = confirmAction
                setConfirmBusy(true)
                setTreeNotice(null)
                void action
                  .run()
                  .then(() => setConfirmAction(null))
                  .catch((e) => {
                    setConfirmAction(null)
                    setTreeNotice(String(e))
                  })
                  .finally(() => setConfirmBusy(false))
              }}
            >
              {confirmBusy ? "Working…" : confirmAction?.confirmLabel ?? "Delete"}
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </div>
  )
}

function pouDisplayLabel(path: string, item: PouFile): string {
  const lang = item.declarations[0]?.language?.toLowerCase()
  if (lang === "ld") return `${path}.ld.json`
  if (lang === "fbd") return `${path}.fbd.json`
  if (lang === "sfc") return `${path}.sfc.json`
  if (lang === "st") return `${path}.st`
  return path
}

/// One imported library in the Libraries section: a folder-style header
/// row (name + block count) with Update / Remove in its context menu,
/// and the block files as read-only POU rows beneath.
function LibraryGroup({
  name,
  blocks,
  open,
  onToggle,
  activePath,
  onOpenBlock,
  onUpdate,
  onRemove,
}: {
  name: string
  blocks: PouFile[]
  open: boolean
  onToggle: () => void
  activePath: string | null
  onOpenBlock: (path: string) => void
  onUpdate: () => void
  onRemove: () => void
}) {
  return (
    <div>
      <ContextMenu>
        <ContextMenuTrigger asChild>
          <button
            type="button"
            onClick={onToggle}
            aria-expanded={open}
            className="flex h-8 w-full min-w-0 items-center gap-1.5 pr-2 text-left text-[13px] text-muted-foreground transition-colors hover:bg-accent/50 hover:text-foreground focus-visible:outline-2 focus-visible:outline-offset-[-2px] focus-visible:outline-ring"
            style={{ paddingLeft: pad(0) }}
          >
            {open ? (
              <ChevronDown className="size-3 shrink-0" />
            ) : (
              <ChevronRight className="size-3 shrink-0" />
            )}
            <Library className="size-3.5 shrink-0 text-muted-foreground" />
            <span className="min-w-0 flex-1 truncate text-foreground" title={name}>
              {name}
            </span>
            <span className="shrink-0 text-xs text-muted-foreground">
              {blocks.length} blocks
            </span>
          </button>
        </ContextMenuTrigger>
        <ContextMenuContent>
          <ContextMenuItem onSelect={onUpdate}>
            Update (re-import all)
          </ContextMenuItem>
          <ContextMenuSeparator />
          <ContextMenuItem variant="destructive" onSelect={onRemove}>
            Remove library…
          </ContextMenuItem>
        </ContextMenuContent>
      </ContextMenu>
      {open && (
        <div>
          {blocks.map((b) => {
            const leaf = b.path.split("/").pop() ?? b.path
            return (
              <div key={b.path} style={{ paddingLeft: pad(1) }}>
                <PouItem
                  node={{ name: leaf, path: b.path, item: b }}
                  active={activePath === b.path}
                  onOpen={() => onOpenBlock(b.path)}
                  onDelete={() => {}}
                  readOnly
                />
              </div>
            )
          })}
        </div>
      )}
    </div>
  )
}

// ============================================================
//  Tree internals
// ============================================================

function TreeChildren<T>({
  nodes,
  depth,
  renderItem,
  folderContextMenu,
  openFolders,
  toggleFolder,
  section,
  emptyHint,
}: {
  nodes: TreeNode<T>[]
  depth: number
  renderItem: (node: Extract<TreeNode<T>, { kind: "item" }>) => React.ReactNode
  folderContextMenu: (
    folder: Extract<TreeNode<T>, { kind: "folder" }>,
  ) => React.ReactNode
  openFolders: Record<string, boolean>
  toggleFolder: (key: string) => void
  section: string
  emptyHint?: string | null
}) {
  if (nodes.length === 0) {
    return emptyHint ? (
      <div
        className="px-2 py-2 text-xs leading-relaxed text-muted-foreground"
        style={{ paddingLeft: pad(depth + 1) }}
      >
        {emptyHint}
      </div>
    ) : null
  }

  return (
    <>
      {nodes.map((node) => {
        if (node.kind === "folder") {
          const key = `${section}/${node.path}`
          const isOpen = openFolders[key] ?? true
          return (
            <div key={key}>
              <ContextMenu>
                <ContextMenuTrigger asChild>
                  <button
                    type="button"
                    onClick={() => toggleFolder(key)}
                    aria-expanded={isOpen}
                    className="flex h-8 w-full min-w-0 items-center gap-1.5 pr-2 text-left text-[13px] text-muted-foreground transition-colors hover:bg-accent/50 hover:text-foreground focus-visible:outline-2 focus-visible:outline-offset-[-2px] focus-visible:outline-ring"
                    style={{ paddingLeft: pad(depth) }}
                  >
                    {isOpen ? (
                      <ChevronDown className="size-3 shrink-0" />
                    ) : (
                      <ChevronRight className="size-3 shrink-0" />
                    )}
                    {isOpen ? (
                      <FolderOpen className="size-3.5 shrink-0 text-muted-foreground" />
                    ) : (
                      <Folder className="size-3.5 shrink-0 text-muted-foreground" />
                    )}
                    <span
                      className="min-w-0 flex-1 truncate text-foreground"
                      title={node.name}
                    >
                      {node.name}
                    </span>
                  </button>
                </ContextMenuTrigger>
                <ContextMenuContent>
                  {folderContextMenu(node)}
                </ContextMenuContent>
              </ContextMenu>
              {isOpen && (
                <TreeChildren
                  nodes={node.children}
                  depth={depth + 1}
                  renderItem={renderItem}
                  folderContextMenu={folderContextMenu}
                  openFolders={openFolders}
                  toggleFolder={toggleFolder}
                  section={section}
                />
              )}
            </div>
          )
        }
        return (
          <div
            key={`${section}-item-${node.path}`}
            style={{ paddingLeft: pad(depth) }}
          >
            {renderItem(node)}
          </div>
        )
      })}
    </>
  )
}

/** Pixel padding for a given tree depth — keeps icons aligned across levels. */
function pad(depth: number): number {
  return 12 + depth * 14
}

function SectionHeader({
  label,
  open,
  count,
  onToggle,
  action,
}: {
  label: string
  open: boolean
  count: number
  onToggle: () => void
  action: React.ReactNode
}) {
  const icons: Record<string, typeof Folder> = { POUs: FileCode2, Libraries: Library, Devices: Cpu, Edges: Server }
  const Icon = icons[label] ?? Folder
  return <div className="ia2-nav-row">
    <button type="button" onClick={onToggle} aria-expanded={open} className="ia2-nav-link">
      <Icon /><span className="truncate">{label}</span>
      {count > 0 && <span className="ia2-nav-count">{count}</span>}
      {open ? <ChevronDown className="ia2-disclosure" /> : <ChevronRight className="ia2-disclosure" />}
    </button>
    {action}
  </div>
}

/**
 * Section header for project-level singletons (Tasks, IO Mapping).
 * Same visual weight as `SectionHeader` so the five top-level concepts
 * (POUs / Devices / Edges / Tasks / IO Mapping) read as peers, but
 * with no toggle / "+ item" / "+ folder" — those wouldn't make sense
 * for a one-off project resource.
 *
 * The chevron slot is occupied by a spacer so the labels still line
 * up vertically with the expandable sections above.
 */
function SingletonSectionHeader({
  label,
  count,
  countTitle,
  active,
  onOpen,
}: {
  label: string
  count: number | string
  countTitle?: string
  active: boolean
  onOpen: () => void
}) {
  const Icon = label === "Tasks" ? Clock : Cable
  return <button type="button" aria-current={active ? "page" : undefined} onClick={onOpen} className="ia2-nav-link w-full">
    <Icon />{label}<span className="ia2-nav-count" title={countTitle}>{count}</span>
  </button>
}

function SectionActions({
  onAddItem,
  onAddFolder,
  itemTitle,
  folderTitle,
}: {
  onAddItem: () => void
  onAddFolder: () => void
  itemTitle: string
  folderTitle: string
}) {
  return (
    <div className="flex items-center">
      <button
        type="button"
        title={folderTitle}
        aria-label={folderTitle}
        onClick={(e) => {
          e.stopPropagation()
          onAddFolder()
        }}
        className="flex size-7 shrink-0 items-center justify-center rounded text-muted-foreground hover:bg-accent hover:text-foreground focus-visible:outline-2 focus-visible:outline-offset-[-2px] focus-visible:outline-ring"
      >
        <FolderPlus className="size-3.5" />
      </button>
      <button
        type="button"
        title={itemTitle}
        aria-label={itemTitle}
        onClick={(e) => {
          e.stopPropagation()
          onAddItem()
        }}
        className="flex size-7 shrink-0 items-center justify-center rounded text-muted-foreground hover:bg-accent hover:text-foreground focus-visible:outline-2 focus-visible:outline-offset-[-2px] focus-visible:outline-ring"
      >
        <Plus className="size-3.5" />
      </button>
    </div>
  )
}

/// A POU file in the tree. Renders as one row if the file declares
/// exactly one POU and that POU's IEC name matches the file's leaf
/// segment (the typical 1-POU-per-file case); otherwise renders the
/// file as a header row plus one child per declaration. The icon
/// reflects the IEC POU type (PRG / FB / FUN), and a small badge
/// shows the language ("st" for now). All variants click-to-open the
/// same file in the editor.
function PouItem({
  node,
  active,
  onOpen,
  onDelete,
  readOnly = false,
}: {
  node: { name: string; path: string; item: PouFile }
  active: boolean
  onOpen: () => void
  onDelete: () => void
  /** Library blocks: no Delete in the context menu (the whole library
   *  is removed via its own row; single files via /api/library). */
  readOnly?: boolean
}) {
  const decls = node.item.declarations
  // IEC identifiers are case-insensitive — `fb_pid.st` declaring
  // `FB_PID` is the 1-POU-per-file convention, not a mismatch.
  const simple =
    decls.length === 1 &&
    decls[0].name.toLowerCase() === node.name.toLowerCase()
  return (
    <ContextMenu>
      <ContextMenuTrigger asChild>
        <div>
          <button
            type="button"
            onClick={onOpen}
            aria-current={active ? "page" : undefined}
            className={cn(
              "flex h-8 w-full min-w-0 items-center gap-1.5 pl-3 pr-2 text-left text-[13px] transition-colors hover:bg-accent/50 focus-visible:outline-2 focus-visible:outline-offset-[-2px] focus-visible:outline-ring",
              active && "bg-accent text-foreground",
            )}
          >
            {simple ? (
              <PouTypeIcon type={decls[0].type} />
            ) : (
              <FileCode2 className="size-3.5 shrink-0 text-muted-foreground" />
            )}
            <span className="min-w-0 flex-1 truncate" title={node.name}>
              {node.name}
            </span>
            {simple ? (
              <PouTypeBadge type={decls[0].type} language={decls[0].language} />
            ) : decls.length === 0 ? (
              <span className="shrink-0 text-xs text-muted-foreground">
                empty
              </span>
            ) : (
              <span className="shrink-0 text-xs text-muted-foreground">
                {decls.length} POUs
              </span>
            )}
          </button>
          {/* Multi-POU file: each declaration as a sibling sub-row.
              Indented so it's obvious they live inside the file above. */}
          {!simple && decls.length > 0 && (
            <ul>
              {decls.map((d) => (
                <li key={d.name}>
                  <button
                    type="button"
                    onClick={onOpen}
                    aria-current={active ? "page" : undefined}
                    className="flex h-8 w-full min-w-0 items-center gap-1.5 pl-9 pr-2 text-left text-xs text-muted-foreground transition-colors hover:bg-accent/50 hover:text-foreground focus-visible:outline-2 focus-visible:outline-offset-[-2px] focus-visible:outline-ring"
                  >
                    <PouTypeIcon type={d.type} />
                    <span className="min-w-0 flex-1 truncate" title={d.name}>
                      {d.name}
                    </span>
                    <PouTypeBadge type={d.type} language={d.language} />
                  </button>
                </li>
              ))}
            </ul>
          )}
        </div>
      </ContextMenuTrigger>
      <ContextMenuContent>
        <ContextMenuItem onSelect={onOpen}>Open</ContextMenuItem>
        {!readOnly && (
          <>
            <ContextMenuSeparator />
            <ContextMenuItem variant="destructive" onSelect={onDelete}>
              Delete
            </ContextMenuItem>
          </>
        )}
      </ContextMenuContent>
    </ContextMenu>
  )
}

function PouTypeIcon({ type: _type }: { type: PouType }) {
  // We used to colour the icon by POU type (PRG sky / FB violet / FN
  // amber) so users could scan the tree. The little `prg` / `fb` / `fn`
  // text badge from `PouTypeBadge` carries the same signal, so the
  // colour was redundant — and per the workspace design language we
  // try to keep category labels in the muted tier, reserving colour for
  // state (running / modified / error).
  return <FileCode2 className="size-3.5 shrink-0 text-muted-foreground" />
}

function PouTypeBadge({
  type,
  language,
}: {
  type: PouType
  language: string
}) {
  const label =
    type === "function_block" ? "FB" : type === "function" ? "FN" : "PRG"
  return (
    <span className="flex shrink-0 items-center gap-1.5 text-xs text-muted-foreground">
      <span>{label}</span>
      <span className="text-xs">
        {language.toUpperCase()}
      </span>
    </span>
  )
}

function DeviceItem({
  node,
  active,
  onOpen,
  onDelete,
}: {
  node: { name: string; path: string; item: Device }
  active: boolean
  onOpen: () => void
  onDelete: () => void
}) {
  return (
    <ContextMenu>
      <ContextMenuTrigger asChild>
        <button
          type="button"
          onClick={onOpen}
          aria-current={active ? "page" : undefined}
          className={cn(
            "flex h-8 w-full min-w-0 items-center gap-1.5 pl-3 pr-2 text-left text-[13px] transition-colors hover:bg-accent/50 focus-visible:outline-2 focus-visible:outline-offset-[-2px] focus-visible:outline-ring",
            active && "bg-accent text-foreground",
          )}
        >
          <ProtocolIcon protocol={node.item.protocol} />
          <span className="min-w-0 flex-1 truncate" title={node.name}>{node.name}</span>
          <span className="shrink-0 text-xs text-muted-foreground">
            {node.item.protocol}
          </span>
        </button>
      </ContextMenuTrigger>
      <ContextMenuContent>
        <ContextMenuItem onSelect={onOpen}>Open</ContextMenuItem>
        <ContextMenuSeparator />
        <ContextMenuItem variant="destructive" onSelect={onDelete}>
          Delete
        </ContextMenuItem>
      </ContextMenuContent>
    </ContextMenu>
  )
}

function EdgeItem({
  node,
  active,
  attached,
  onOpen,
  onDelete,
}: {
  node: { name: string; path: string; item: Edge }
  active: boolean
  attached: boolean
  onOpen: () => void
  onDelete: () => void
}) {
  return (
    <ContextMenu>
      <ContextMenuTrigger asChild>
        <button
          type="button"
          onClick={onOpen}
          aria-current={active ? "page" : undefined}
          className={cn(
            "flex h-8 w-full min-w-0 items-center gap-1.5 pl-3 pr-2 text-left text-[13px] transition-colors hover:bg-accent/50 focus-visible:outline-2 focus-visible:outline-offset-[-2px] focus-visible:outline-ring",
            active && "bg-accent text-foreground",
          )}
        >
          <Server className="size-3.5 shrink-0 text-muted-foreground" />
          <span className="min-w-0 flex-1 truncate" title={node.name}>{node.name}</span>
          {attached && (
            <span
              className="shrink-0 text-xs text-highlight"
              title="IDE is attached to this edge"
            >
              attached
            </span>
          )}
          <span className="max-w-[45%] truncate text-xs text-muted-foreground"
            title={node.item.host}>
            {node.item.host}
          </span>
        </button>
      </ContextMenuTrigger>
      <ContextMenuContent>
        <ContextMenuItem onSelect={onOpen}>Open</ContextMenuItem>
        <ContextMenuSeparator />
        <ContextMenuItem variant="destructive" onSelect={onDelete}>
          Delete
        </ContextMenuItem>
      </ContextMenuContent>
    </ContextMenu>
  )
}

function ProtocolIcon({ protocol }: { protocol: Protocol }) {
  if (protocol === "modbus") {
    return (
      <Network className="size-3.5 shrink-0 text-muted-foreground" />
    )
  }
  return (
    <Cpu className="size-3.5 shrink-0 text-muted-foreground" />
  )
}

