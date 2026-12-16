/**
 * Shared editor shell for the three graphical IEC-61131 editors.
 *
 * LD, FBD and SFC each opened with the same skeleton, differing only in
 * the language literal and their own `safeParse` / `serialize`:
 *
 *   - a `useMemo` that parses the JSON source into a typed program,
 *   - a project check for each settled, valid buffer,
 *   - the live values that belong to THIS program (`online`), and
 *   - a `commit(next)` that serialises and calls `onChange`.
 *
 * `useProgramEditor` owns that skeleton. Each editor supplies its own
 * `parse` (the language-specific validation / normalisation) and
 * `serialize`, then derives its own online-mode overlay from the
 * returned `online` lookup and renders `<ParseErrorView>` on a parse
 * error. `online` is scoped to the open POU (see `lib/online-vars.ts`):
 * reading the raw snapshot instead would colour this diagram with
 * whichever program happens to be running.
 *
 * `parse` must be a stable reference (a module-level function) so the
 * parse memo only re-runs when `value` changes.
 */

import { useCallback, useEffect, useMemo, useRef, useState } from "react"

import { useProgramCheck, type ProgramCheck } from "./useProgramCheck"
import { onlineScope, onlineVars, type OnlineVars } from "@/lib/online-vars"
import { cn } from "@/lib/utils"
import { useLastSnapshot } from "@/state/live-feed"
import { useRuntime } from "@/state/runtime"
import type { FaultFrame } from "@/types/generated/FaultFrame"
import type { LdPouType } from "@/types/generated/LdPouType"

export interface DiagramEditorProps {
  value: string
  onChange: (next: string) => void
  className?: string
  readOnly?: boolean
  /** Store slug of the buffer, to exclude its saved copy from checks. */
  path?: string
  reveal?: Pick<FaultFrame, "ld_location" | "fbd_location" | "sfc_location"> | null
}

/** Result of an editor's `safeParse`: a typed program or a human error. */
export type ParseResult<P> =
  | { kind: "ok"; program: P }
  | { kind: "error"; message: string }

/** Everything the shell owns, handed back to the editor. */
export interface ProgramEditorShell<P> extends ProgramCheck {
  parsed: ParseResult<P>
  /** This program's live values, or `null` when none are on the wire —
   *  nothing running, a different program running, a FUNCTION_BLOCK, or a
   *  program scheduled more than once. */
  online: OnlineVars | null
  /** Serialise + `onChange`, unless the editor is read-only. */
  commit: (next: P) => void
  /** Increments ONLY when `value` changes externally (not from our own `commit`). */
  externalRevision: number
}

export function useProgramEditor<P extends { name: string; pou_type: LdPouType }>(opts: {
  value: string
  onChange: (next: string) => void
  readOnly: boolean
  /** Store slug this buffer came from — keeps the project-aware check
   *  from double-counting the on-disk copy. */
  path: string | undefined
  language: "ld" | "fbd" | "sfc"
  /** Stable (module-level) parser for this language's source. */
  parse: (value: string) => ParseResult<P>
  serialize: (program: P) => string
}): ProgramEditorShell<P> {
  const { value, onChange, readOnly, path, language, parse, serialize } = opts

  const parsed = useMemo(() => parse(value), [value, parse])

  // Live runtime reads — drive each editor's online-mode overlay.
  const { isRunning, running, tasks } = useRuntime()
  const lastSnapshot = useLastSnapshot(true)
  const program = parsed.kind === "ok" ? parsed.program : null
  const scope = useMemo(
    () =>
      isRunning
        ? onlineScope({
            running,
            tasks,
            path,
            program: program && { name: program.name, pou_type: program.pou_type },
          })
        : null,
    [isRunning, running, tasks, path, program?.name, program?.pou_type],
  )
  const online = useMemo(() => onlineVars(lastSnapshot, scope), [lastSnapshot, scope])

  const check = useProgramCheck(parsed.kind === "ok" ? value : null, language, path)
  const lastCommittedRef = useRef<string | null>(null)
  const prevValueRef = useRef<string>(value)
  const [externalRevision, setExternalRevision] = useState(0)
  useEffect(() => {
    if (prevValueRef.current === value) return
    prevValueRef.current = value
    if (lastCommittedRef.current !== null && value === lastCommittedRef.current) {
      lastCommittedRef.current = null
      return
    }
    lastCommittedRef.current = null
    setExternalRevision((n) => n + 1)
  }, [value])

  const commit = useCallback(
    (next: P) => {
      if (readOnly) return
      const serialized = serialize(next)
      lastCommittedRef.current = serialized
      onChange(serialized)
    },
    [readOnly, serialize, onChange],
  )

  return { parsed, ...check, online, commit, externalRevision }
}

/** The parse-error fallback all three editors rendered identically
 *  (bar the language label): a red banner plus the raw JSON, so the
 *  operator can still see and hand-fix the broken source. */
export function ParseErrorView({
  label,
  message,
  source,
  className,
}: {
  label: string
  message: string
  source: string
  className?: string
}) {
  return (
    <div className={cn("flex h-full min-h-0 flex-col", className)}>
      <div className="border-b border-destructive/40 bg-destructive/5 px-3 py-2 text-xs text-destructive">
        {label} JSON parse error: {message}
      </div>
      <pre className="flex-1 overflow-auto bg-muted/20 px-4 py-3 font-mono text-xs leading-relaxed text-foreground">
        {source}
      </pre>
    </div>
  )
}
