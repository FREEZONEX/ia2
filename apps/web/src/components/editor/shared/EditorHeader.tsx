/** Diagram counts and live state. Embedded editors already have a resource heading. */

import type { LdPouType } from "@/types/generated/LdPouType"

export function EditorHeader({
  name,
  language,
  path,
  pouType,
  summary,
  children,
}: {
  name: string
  path?: string
  /** Short language tag rendered in the badge (`ld` / `fbd` / `sfc`). */
  language: string
  pouType: LdPouType
  /** The element-count line, e.g. "3 rungs · 2 vars". */
  summary: React.ReactNode
  /** Optional language-specific trailer (SFC's active-step badge). */
  children?: React.ReactNode
}) {
  return (
    <div className="flex flex-wrap items-center gap-x-3 gap-y-1 bg-background px-4 py-2 text-[13px] text-muted-foreground">
      {name !== path?.split("/").pop() && <span className="font-mono text-foreground">{name}</span>}
      {!path && <span>{language.toUpperCase()} · {pouType === "function_block" ? "Function block" : "Program"}</span>}
      <span>{summary}</span>
      {children}
    </div>
  )
}
