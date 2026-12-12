import { useEffect, useMemo, useState } from "react"
import { Trash2, X } from "@/components/ui/icons"
import { DiagnosticsBanner } from "@/components/editor/DiagnosticsBanner"
import { DiagramViewport } from "@/components/editor/shared/DiagramViewport"
import { indexDiagnostics, type DiagnosticKey } from "@/components/editor/shared/diagnostics"
import { EditorHeader } from "@/components/editor/shared/EditorHeader"
import { ReadonlyVariablePanel } from "@/components/editor/shared/ReadonlyVariablePanel"
import {
  ParseErrorView,
  useProgramEditor,
  type ParseResult,
} from "@/components/editor/shared/useProgramEditor"
import {
  addBlock,
  connectWire,
  disconnectWire,
  parseProgram,
  removeBlock,
  serializeProgram,
  setBlockPosition,
} from "@/lib/fbd-edit"
import { onlineBool } from "@/lib/online-vars"
import { cn } from "@/lib/utils"
import type { CheckDiagnostic } from "@/types/generated/CheckDiagnostic"
import type { FbdBlock } from "@/types/generated/FbdBlock"
import type { FbdLocation } from "@/types/generated/FbdLocation"
import type { FbdProgram } from "@/types/generated/FbdProgram"
import { type LivePins, type SelectedWire, type WireDrag } from "./fbd/types"
import {
  autoLayoutProgram,
  layoutBlocks,
  suggestNewBlockPosition,
} from "./fbd/layout"
import { Toolbar } from "./fbd/Toolbar"
import { FbdCanvas } from "./fbd/FbdCanvas"
import { BlockDetail } from "./fbd/BlockDetail"
import { OutputsBar } from "./fbd/OutputsBar"

/** Layout input while the source does not parse (never rendered). */
const EMPTY_FBD: FbdProgram = { name: "", pou_type: "program", variables: [], blocks: [], outputs: [] }

/** Controlled JSON editor. Owns document commits, selection, wire gestures
 *  and the program-scoped online lookup; canvas and panels render that state. */
export function FBDEditor({
  value,
  onChange,
  className,
  readOnly = false,
  path,
}: {
  value: string
  onChange: (next: string) => void
  className?: string
  readOnly?: boolean
  /** Store slug this buffer came from — keeps the project-aware check
   *  from double-counting the on-disk copy. */
  path?: string
}) {
  const { parsed, diagnostics, online, commit, externalRevision } =
    useProgramEditor<FbdProgram>({
      value,
      onChange,
      readOnly,
      path,
      language: "fbd",
      parse: safeParse,
      serialize: serializeProgram,
    })

  // Live values for online-mode wire coloring & value pills, scoped to this program.
  const liveValues = useMemo<LivePins | null>(() => {
    if (!online || parsed.kind !== "ok") return null
    const outputs = new Map<string, string>()
    for (const o of parsed.program.outputs) {
      const key = `${o.from_block}.${o.from_pin}`
      if (!outputs.has(key)) outputs.set(key, o.variable)
    }
    const lookupText = (name: string): string | null => {
      const v = online(name)
      return v ? v.value : null
    }
    return {
      pin: (block, pin) => {
        const bound = outputs.get(`${block.id}.${pin}`)
        return onlineBool(online, bound ?? `${block.instance}.${pin}`)
      },
      pinText: (block, pin) => {
        const bound = outputs.get(`${block.id}.${pin}`)
        return lookupText(bound ?? `${block.instance}.${pin}`)
      },
      varText: lookupText,
    }
  }, [online, parsed])

  // ---- Selection ----
  const [selectedBlockId, setSelectedBlockId] = useState<string | null>(null)
  const [selectedWire, setSelectedWire] = useState<SelectedWire | null>(null)

  // ---- Wire-drag (port-to-port) state ----
  const [wireDrag, setWireDrag] = useState<WireDrag | null>(null)

  // Reset selection only when the source changed externally (revert, POU switch,
  // disk reload) — never drop selection on our own block drags or edits.
  useEffect(() => {
    setSelectedBlockId(null)
    setSelectedWire(null)
    setWireDrag(null)
  }, [externalRevision])

  // Every hook runs before the parse-error return below.
  const layout = useMemo(
    () => layoutBlocks(parsed.kind === "ok" ? parsed.program : EMPTY_FBD),
    [parsed],
  )
  const diagIndex = useMemo(
    () => indexDiagnostics(diagnostics, fbdDiagnosticKey),
    [diagnostics],
  )

  if (parsed.kind === "error") {
    return (
      <ParseErrorView
        label="FBD"
        message={parsed.message}
        source={value}
        className={className}
      />
    )
  }

  const prog = parsed.program

  const selectedBlock = selectedBlockId
    ? prog.blocks.find((b) => b.id === selectedBlockId) ?? null
    : null

  return (
    <div className={cn("flex h-full min-h-0 flex-col", className)}>
      <EditorHeader
        path={path}
        name={prog.name}
        language="fbd"
        pouType={prog.pou_type}
        summary={
          <>
            {prog.blocks.length} block{prog.blocks.length === 1 ? "" : "s"} ·{" "}
            {prog.outputs.length} output binding
            {prog.outputs.length === 1 ? "" : "s"}
          </>
        }
      />
      <Toolbar
        readOnly={readOnly}
        canAutoLayout={prog.blocks.length > 0}
        onAdd={(fbType) => {
          const pos = suggestNewBlockPosition(prog, layout)
          const { prog: next, blockId } = addBlock(prog, fbType, pos)
          commit(next)
          setSelectedWire(null)
          setSelectedBlockId(blockId)
        }}
        onAutoLayout={() => {
          commit(autoLayoutProgram(prog))
        }}
      />
      {diagnostics.length > 0 && (
        <DiagnosticsBanner
          diagnostics={diagnostics}
          formatLocation={(d) => describeLocation(d.fbd_location, prog.blocks)}
        />
      )}
      <div className="flex min-h-0 flex-1 flex-col bg-background">
        <ReadonlyVariablePanel
          variables={prog.variables}
          byVariable={diagIndex.byVariable}
        />
        <DiagramViewport
          fixedOrigin
          contentWidth={layout.width}
          contentHeight={layout.height}
        >
          <FbdCanvas
            prog={prog}
            layout={layout}
            liveValues={liveValues}
            diagIndex={diagIndex}
            selectedBlockId={selectedBlockId}
            selectedWire={selectedWire}
            readOnly={readOnly}
            wireDrag={wireDrag}
            onSelectBlock={setSelectedBlockId}
            onSelectWire={setSelectedWire}
            onMoveBlock={(id, pos) => commit(setBlockPosition(prog, id, pos))}
            onStartWireDrag={setWireDrag}
            onUpdateWireDrag={(pos) =>
              setWireDrag((d) => (d ? { ...d, currentX: pos.x, currentY: pos.y } : d))
            }
            onEndWireDrag={(target) => {
              if (wireDrag && target) {
                commit(
                  connectWire(
                    prog,
                    target.blockId,
                    target.pin,
                    wireDrag.fromBlockId,
                    wireDrag.fromPin,
                  ),
                )
              }
              setWireDrag(null)
            }}
          />
        </DiagramViewport>
      </div>
      {selectedWire && !readOnly && (
        <div className="flex flex-wrap items-center gap-2 border-t border-highlight/30 bg-highlight/5 px-3 py-1.5 text-xs">
          <span className="font-mono text-[11px] uppercase tracking-wider text-muted-foreground">
            wire
          </span>
          <span className="font-mono text-foreground">
            {prog.blocks.find((b) => b.id === selectedWire.fromBlockId)?.instance ??
              selectedWire.fromBlockId}
            .{selectedWire.fromPin} →{" "}
            {prog.blocks.find((b) => b.id === selectedWire.targetBlockId)?.instance ??
              selectedWire.targetBlockId}
            .{selectedWire.targetPin}
          </span>
          <span className="ml-auto inline-flex items-center gap-1">
            <button
              type="button"
              onClick={() => {
                commit(
                  disconnectWire(
                    prog,
                    selectedWire.targetBlockId,
                    selectedWire.targetPin,
                  ),
                )
                setSelectedWire(null)
              }}
              className="flex h-7 items-center gap-1 rounded border border-destructive/40 bg-destructive/5 px-2 text-[13px] text-destructive hover:bg-destructive/15"
              title="Disconnect this wire"
            >
              <Trash2 className="size-3" />
              disconnect
            </button>
            <button
              type="button"
              onClick={() => setSelectedWire(null)}
              title="Close"
              className="rounded p-0.5 text-muted-foreground hover:bg-accent/40 hover:text-foreground"
            >
              <X className="size-3" />
            </button>
          </span>
        </div>
      )}
      {selectedBlock && !selectedWire && !readOnly && (
        <BlockDetail
          prog={prog}
          block={selectedBlock}
          onCommit={commit}
          onClose={() => setSelectedBlockId(null)}
          onDelete={() => {
            commit(removeBlock(prog, selectedBlock.id))
            setSelectedBlockId(null)
          }}
        />
      )}
      {!selectedBlock && !selectedWire && prog.outputs.length > 0 && !readOnly && (
        <OutputsBar
          prog={prog}
          onCommit={commit}
          onClose={() => {}}
        />
      )}
    </div>
  )
}

function fbdDiagnosticKey(d: CheckDiagnostic): DiagnosticKey {
  const loc = d.fbd_location
  if (!loc) return null
  if (loc.kind === "block") return { element: loc.block_id }
  if (loc.kind === "variable") return { variable: loc.name }
  return null
}

function describeLocation(
  loc: FbdLocation | null | undefined,
  blocks: FbdBlock[],
): string {
  if (!loc) return "—"
  switch (loc.kind) {
    case "variable":
      return `var ${loc.name}`
    case "block": {
      const b = blocks.find((bb) => bb.id === loc.block_id)
      return b ? `block ${b.instance} (${b.fb_type})` : `block ${loc.block_id}`
    }
    case "output":
      return `output ${loc.variable}`
  }
}

function safeParse(source: string): ParseResult<FbdProgram> {
  try {
    const obj = JSON.parse(source)
    if (!obj || typeof obj !== "object" || Array.isArray(obj) || !Array.isArray(obj.blocks)) {
      return { kind: "error", message: "missing `blocks` array" }
    }
    if (!obj.blocks.every((b: unknown) => b && typeof b === "object" && !Array.isArray(b))) {
      return { kind: "error", message: "invalid entry in `blocks` array" }
    }
    if (!Array.isArray(obj.outputs)) obj.outputs = []
    if (!obj.outputs.every((o: unknown) => o && typeof o === "object" && !Array.isArray(o))) {
      return { kind: "error", message: "invalid entry in `outputs` array" }
    }
    for (const b of obj.blocks) {
      if (!Array.isArray(b.inputs)) b.inputs = []
    }
    if (!Array.isArray(obj.variables)) obj.variables = []
    if (!obj.variables.every((v: unknown) => v && typeof v === "object" && !Array.isArray(v))) {
      return { kind: "error", message: "invalid entry in `variables` array" }
    }
    return { kind: "ok", program: parseProgram(JSON.stringify(obj)) }
  } catch (e) {
    return { kind: "error", message: String(e) }
  }
}
