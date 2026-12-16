import { useEffect, useMemo, useState, type ReactNode } from "react"

import { checkProgram } from "@/lib/api"
import { useRuntime } from "@/state/runtime"
import type { CheckDiagnostic } from "@/types/generated/CheckDiagnostic"
import type { PouLanguage } from "@/types/generated/PouLanguage"

const empty: CheckDiagnostic[] = []

export interface ProgramCheck {
  diagnostics: CheckDiagnostic[]
  checkNotice: ReactNode
}

/** A null source disables checking, including while a diagram cannot be parsed. */
export function useProgramCheck(source: string | null, language: PouLanguage, path?: string): ProgramCheck {
  const { project, projectEpoch } = useRuntime()
  const name = project?.name
  const [attempt, setAttempt] = useState(0)
  // Use the revision identity at render time. Cleanup alone cannot prevent
  // an old marker from being displayed on the next file or after an undo.
  const revision = useMemo(
    () => source === null ? null : { source, language, path, name, projectEpoch, attempt },
    [source, language, path, name, projectEpoch, attempt],
  )
  const [reply, setReply] = useState<{
    revision: NonNullable<typeof revision>
    diagnostics: CheckDiagnostic[]
    error?: string
  }>()

  useEffect(() => {
    if (!revision) return
    const controller = new AbortController()
    const { signal } = controller
    const check = async () => {
      try {
        const { source, language, path, name } = revision
        const diagnostics = await checkProgram(source, language, path, { project: name, signal })
        if (!signal.aborted) setReply({ revision, diagnostics })
      } catch (error) {
        if (!signal.aborted) setReply({ revision, diagnostics: empty, error: String(error) })
      }
    }
    // A debounce timer can fire while WebKit is unloading a document.
    // Start diagnostics on the next paint of this editor. A background
    // tab will check the latest revision when it becomes visible.
    let frame: number | undefined
    const timer = setTimeout(() => { frame = requestAnimationFrame(check) }, 150)
    return () => {
      clearTimeout(timer)
      if (frame !== undefined) cancelAnimationFrame(frame)
      controller.abort()
    }
  }, [revision])

  const current = reply?.revision === revision ? reply : undefined
  return {
    diagnostics: current?.diagnostics ?? empty,
    checkNotice: current?.error ? (
      <div role="status" className="flex items-center gap-3 border-b border-warn/50 bg-warn/10 px-3 py-1.5 text-xs">
        <span className="shrink-0 font-medium">Check unavailable</span>
        <span className="min-w-0 flex-1 truncate" title={current.error}>{current.error}</span>
        <button type="button" className="shrink-0 underline" onClick={() => setAttempt(n => n + 1)}>
          Retry check
        </button>
      </div>
    ) : null,
  }
}
