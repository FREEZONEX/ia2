import { ArrowDown, ArrowUp, Plus, Trash2 } from "@/components/ui/icons"
import { useEffect, useRef, useState } from "react"
import { powerClass } from "@/components/editor/shared/power"
import { Input } from "@/components/ui/input"
import { cn } from "@/lib/utils"
import type { CheckDiagnostic } from "@/types/generated/CheckDiagnostic"
import {
  addCoil,
  deleteRung,
  evaluateNode,
  moveRung,
  setRungLabel,
  type LiveReadings,
} from "@/lib/ld-edit"
import type { LdProgram } from "@/types/generated/LdProgram"
import type { Selection } from "./selection"
import { RAIL_PAD, layoutRung } from "./layout"
import { RenderNode } from "./RenderNode"
import { CoilGlyph } from "./Glyphs"
import { SelectionDetail } from "./SelectionDetail"

export function RungEditor({
  prog,
  rung,
  rungIdx,
  totalRungs,
  selection,
  readOnly,
  liveValues,
  rungDiagnostics,
  onSelect,
  onCommit,
}: {
  prog: LdProgram
  rung: LdProgram["rungs"][number]
  rungIdx: number
  totalRungs: number
  selection: Selection
  readOnly: boolean
  liveValues: LiveReadings | null
  rungDiagnostics: CheckDiagnostic[]
  onSelect: (s: Selection) => void
  onCommit: (next: LdProgram) => void
}) {
  const hasRungError = rungDiagnostics.length > 0
  const firstErrorMsg = rungDiagnostics[0]?.message ?? null
  const networkPowered = liveValues
    ? evaluateNode(rung.logic, liveValues)
    : null
  const {
    cols, networkRows, networkY, width, height,
    coilCount, coilColX, coilGlyphX, coilYs, networkOutY,
  } = layoutRung(rung)

  const isSelected =
    selection?.kind === "rung" && selection.rungIdx === rungIdx
  const container = useRef<HTMLDivElement>(null)
  useEffect(() => {
    if (selection && "rungIdx" in selection && selection.rungIdx === rungIdx) {
      container.current?.scrollIntoView?.({ block: "nearest" })
    }
  }, [rungIdx, selection])

  return (
    <div
      ref={container}
      className={cn(
        "rounded-md border border-border bg-card",
        isSelected && "ring-1 ring-highlight",
        hasRungError && "border-destructive/70",
      )}
      title={firstErrorMsg ?? undefined}
    >
      <RungToolbar
        rung={rung}
        rungIdx={rungIdx}
        totalRungs={totalRungs}
        readOnly={readOnly}
        hasError={hasRungError}
        networkPowered={networkPowered}
        onSelectRung={() => onSelect({ kind: "rung", rungIdx })}
        onLabelChange={(label) => onCommit(setRungLabel(prog, rungIdx, label))}
        onDelete={() => {
          onCommit(deleteRung(prog, rungIdx))
          onSelect(null)
        }}
        onMoveUp={() => onCommit(moveRung(prog, rungIdx, rungIdx - 1))}
        onMoveDown={() => onCommit(moveRung(prog, rungIdx, rungIdx + 1))}
        onAddCoil={() => {
          const coilVar =
            prog.variables.find((v) => v.section === "output")?.name ??
            prog.variables.find((v) => v.type === "BOOL")?.name ??
            "out"
          onCommit(addCoil(prog, rungIdx, coilVar))
        }}
      />
      <div className="overflow-x-auto">
        <svg
          viewBox={`0 0 ${width} ${height}`}
          width="100%"
          className="block"
          style={{ minWidth: width, height }}
        >
          {/* Bold IEC left & right power rails (always neutral foreground stroke). */}
          <line
            x1={RAIL_PAD}
            y1={0}
            x2={RAIL_PAD}
            y2={height}
            className="stroke-foreground"
            strokeWidth={2.5}
            vectorEffect="non-scaling-stroke"
          />
          <line
            x1={width - RAIL_PAD}
            y1={0}
            x2={width - RAIL_PAD}
            y2={height}
            className="stroke-foreground"
            strokeWidth={2.5}
            vectorEffect="non-scaling-stroke"
          />

          <RenderNode
            node={rung.logic}
            path={[]}
            x={RAIL_PAD}
            y={networkY}
            cols={cols}
            rows={networkRows}
            rungIdx={rungIdx}
            selection={selection}
            readOnly={readOnly}
            liveValues={liveValues}
            powerIn={liveValues ? true : null}
            onSelect={onSelect}
            onCommit={(transform) => onCommit(transform(prog))}
          />

          {coilCount >= 1 && (
            <>
              {coilCount > 1 && (
                <line
                  x1={coilColX}
                  y1={Math.min(networkOutY, coilYs[0])}
                  x2={coilColX}
                  y2={Math.max(networkOutY, coilYs[coilYs.length - 1])}
                  className={powerClass(networkPowered)}
                  strokeWidth={networkPowered === true ? 2 : 1.5}
                  vectorEffect="non-scaling-stroke"
                />
              )}
              {rung.coils.map((coil, ci) => {
                const cy = coilYs[ci]
                const sel =
                  selection?.kind === "coil" &&
                  selection.rungIdx === rungIdx &&
                  selection.coilIdx === ci
                const coilEnergised = liveValues ? liveValues.bool(coil.var) : null
                const wireWidth = networkPowered === true ? 2 : 1.5
                return (
                  <g key={ci}>
                    <line
                      x1={coilColX}
                      y1={cy}
                      x2={coilGlyphX}
                      y2={cy}
                      className={powerClass(networkPowered)}
                      strokeWidth={wireWidth}
                      vectorEffect="non-scaling-stroke"
                    />
                    {networkPowered === true && (
                      <line
                        x1={coilColX}
                        y1={cy}
                        x2={coilGlyphX}
                        y2={cy}
                        className="stroke-background/75 ia2-flow-dash pointer-events-none"
                        strokeWidth={1.5}
                      />
                    )}
                    <line
                      x1={coilGlyphX + 36}
                      y1={cy}
                      x2={width - RAIL_PAD}
                      y2={cy}
                      className={powerClass(networkPowered)}
                      strokeWidth={wireWidth}
                      vectorEffect="non-scaling-stroke"
                    />
                    {networkPowered === true && (
                      <line
                        x1={coilGlyphX + 36}
                        y1={cy}
                        x2={width - RAIL_PAD}
                        y2={cy}
                        className="stroke-background/75 ia2-flow-dash pointer-events-none"
                        strokeWidth={1.5}
                      />
                    )}
                    <CoilGlyph
                      coil={coil}
                      x={coilGlyphX}
                      y={cy}
                      selected={sel}
                      energised={coilEnergised}
                      onClick={() =>
                        onSelect(
                          sel ? null : { kind: "coil", rungIdx, coilIdx: ci },
                        )
                      }
                    />
                  </g>
                )
              })}
            </>
          )}

          {coilCount === 0 && (
            <text
              x={coilColX + 12}
              y={networkOutY + 4}
              className="fill-muted-foreground"
              fontSize="10"
              fontFamily='"IBM Plex Mono", ui-monospace, monospace'
            >
              (no coil — add one →)
            </text>
          )}
        </svg>
      </div>

      <SelectionDetail
        prog={prog}
        rungIdx={rungIdx}
        rung={rung}
        selection={selection}
        readOnly={readOnly}
        onClose={() => onSelect(null)}
        onCommit={onCommit}
      />
    </div>
  )
}

function RungToolbar({
  rung,
  rungIdx,
  totalRungs,
  readOnly,
  hasError,
  networkPowered,
  onSelectRung,
  onLabelChange,
  onDelete,
  onMoveUp,
  onMoveDown,
  onAddCoil,
}: {
  rung: LdProgram["rungs"][number]
  rungIdx: number
  totalRungs: number
  readOnly: boolean
  hasError: boolean
  networkPowered: boolean | null
  onSelectRung: () => void
  onLabelChange: (next: string | null) => void
  onDelete: () => void
  onMoveUp: () => void
  onMoveDown: () => void
  onAddCoil: () => void
}) {
  const [editingLabel, setEditingLabel] = useState(false)
  return (
    <div
      className={cn(
        "flex items-center gap-2 border-b border-border bg-muted/20 px-2.5 py-1 text-xs font-medium text-muted-foreground",
        hasError && "border-destructive/30 bg-destructive/5",
      )}
      onClick={onSelectRung}
    >
      {hasError && (
        <span
          className="font-mono text-destructive"
          title="This rung has compile errors — see banner above"
          aria-label="rung has errors"
        >
          ⚠
        </span>
      )}
      {networkPowered !== null && (
        <span
          className={cn(
            "inline-block size-2 shrink-0 rounded-full",
            networkPowered ? "bg-highlight" : "border border-muted-foreground/50",
          )}
          title={networkPowered ? "Rung output energized" : "Rung output de-energized"}
        />
      )}
      <span className="shrink-0">
        rung {rungIdx} · <span className="font-mono normal-case">{rung.id}</span>
      </span>
      <span className="flex-1 normal-case tracking-normal text-foreground/80">
        {editingLabel && !readOnly ? (
          <Input
            autoFocus
            defaultValue={rung.label ?? ""}
            className="h-6 text-xs"
            onBlur={(e) => {
              onLabelChange(e.target.value.trim() || null)
              setEditingLabel(false)
            }}
            onKeyDown={(e) => {
              if (e.key === "Enter") {
                onLabelChange((e.target as HTMLInputElement).value.trim() || null)
                setEditingLabel(false)
              } else if (e.key === "Escape") {
                setEditingLabel(false)
              }
            }}
          />
        ) : (
          <span
            className="cursor-text"
            onClick={(e) => {
              e.stopPropagation()
              if (!readOnly) setEditingLabel(true)
            }}
          >
            {rung.label || (
              <span className="text-muted-foreground/60">click to label…</span>
            )}
          </span>
        )}
      </span>
      {!readOnly && (
        <div
          className="flex items-center gap-0.5"
          onClick={(e) => e.stopPropagation()}
        >
          <IconBtn
            title="Move up"
            disabled={rungIdx === 0}
            onClick={onMoveUp}
          >
            <ArrowUp className="size-3" />
          </IconBtn>
          <IconBtn
            title="Move down"
            disabled={rungIdx === totalRungs - 1}
            onClick={onMoveDown}
          >
            <ArrowDown className="size-3" />
          </IconBtn>
          <IconBtn title="Add coil" onClick={onAddCoil}>
            <Plus className="size-3" />
          </IconBtn>
          <IconBtn
            title="Delete rung"
            onClick={onDelete}
            className="hover:text-destructive"
          >
            <Trash2 className="size-3" />
          </IconBtn>
        </div>
      )}
    </div>
  )
}

function IconBtn({
  children,
  onClick,
  disabled,
  title,
  className,
}: {
  children: React.ReactNode
  onClick?: () => void
  disabled?: boolean
  title?: string
  className?: string
}) {
  return (
    <button
      type="button"
      onClick={onClick}
      disabled={disabled}
      title={title}
      className={cn(
        "rounded p-0.5 text-muted-foreground transition-colors hover:bg-accent/40 hover:text-foreground disabled:cursor-not-allowed disabled:opacity-30",
        className,
      )}
    >
      {children}
    </button>
  )
}
