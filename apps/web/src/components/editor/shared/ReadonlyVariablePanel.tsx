/**
 * Read-only three-column variable panel — shared by the FBD and SFC
 * editors, which carried a byte-identical copy each.
 *
 * Lists the POU's VAR_INPUT / VAR_OUTPUT / VAR declarations with a red
 * ring on any variable a diagnostic mentions. (LDEditor keeps its own
 * richer, inline-editable panel — this is only the read-only variant.)
 */

import { useEffect, useState } from "react"
import { ChevronDown, ChevronRight } from "@/components/ui/icons"
import { cn } from "@/lib/utils"
import type { CheckDiagnostic } from "@/types/generated/CheckDiagnostic"
import type { LdVarSection } from "@/types/generated/LdVarSection"
import type { LdVariable } from "@/types/generated/LdVariable"

export function ReadonlyVariablePanel({
  variables,
  byVariable,
}: {
  variables: LdVariable[]
  /** Diagnostics keyed by variable name (from `indexDiagnostics`). */
  byVariable: Map<string, CheckDiagnostic[]>
}) {
  // Collapse tall declaration blocks by default so the graphical diagram gets
  // immediate vertical room (auto-expand when diagnostics flag a variable).
  const [open, setOpen] = useState(
    () => variables.length <= 3 || byVariable.size > 0,
  )
  useEffect(() => {
    if (byVariable.size > 0) setOpen(true)
  }, [byVariable.size])

  if (!variables.length) return null
  const groups: Array<{ label: string; section: LdVarSection }> = [
    { label: "VAR_INPUT", section: "input" },
    { label: "VAR_OUTPUT", section: "output" },
    { label: "VAR", section: "internal" },
  ]
  const preview = variables
    .slice(0, 6)
    .map((v) => v.name)
    .join(", ")
  const extra = variables.length > 6 ? ` +${variables.length - 6}` : ""
  return (
    <div className="shrink-0 border-b border-border bg-muted/10 px-4 py-1.5 text-[13px]">
      <button
        type="button"
        onClick={() => setOpen((o) => !o)}
        aria-expanded={open}
        className="flex w-full items-center gap-1.5 text-left font-mono text-xs text-muted-foreground hover:text-foreground"
      >
        {open ? (
          <ChevronDown className="size-3.5 shrink-0" />
        ) : (
          <ChevronRight className="size-3.5 shrink-0" />
        )}
        <span className="font-medium text-foreground/85">
          Variables ({variables.length})
        </span>
        {!open && (
          <span className="min-w-0 flex-1 truncate text-muted-foreground/80">
            {preview}
            {extra}
          </span>
        )}
      </button>
      {open && (
        <div className="mt-2 grid max-h-[180px] grid-cols-[repeat(auto-fit,minmax(min(11rem,100%),1fr))] gap-3 overflow-y-auto pb-1">
          {groups.map((g) => {
            const vs = variables.filter((v) => v.section === g.section)
            if (!vs.length) return null
            return (
              <div key={g.section}>
                <div className="mb-1 font-mono text-xs text-muted-foreground">
                  {g.label}
                </div>
                <ul className="space-y-0.5">
                  {vs.map((v) => (
                    <li
                      key={v.name}
                      className={cn(
                        "flex items-center gap-1 rounded px-1 font-mono",
                        byVariable.has(v.name) && "ring-1 ring-destructive/60",
                      )}
                      title={byVariable.get(v.name)?.[0]?.message ?? undefined}
                    >
                      <span className="text-foreground">{v.name}</span>
                      <span className="text-muted-foreground">{v.type}</span>
                      {v.init !== null && v.init !== undefined && (
                        <span className="text-muted-foreground">:= {v.init}</span>
                      )}
                    </li>
                  ))}
                </ul>
              </div>
            )
          })}
        </div>
      )}
    </div>
  )
}
