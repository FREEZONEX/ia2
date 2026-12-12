import type { EditorProps, Monaco, OnMount } from "@monaco-editor/react"
import type { editor } from "monaco-editor"
import { type ComponentType, lazy, Suspense, useCallback, useEffect, useMemo, useState } from "react"

import { fetchSymbols } from "@/lib/api"
import { useDarkMode } from "@/lib/dark-mode"
import { groupedFbs } from "@/lib/ld-fbs"
import type { CheckDiagnostic } from "@/types/generated/CheckDiagnostic"
import type { VariableInfo } from "@/types/generated/VariableInfo"
import { ACID_DARK, ACID_LIGHT, defineAcidThemes } from "./acid-theme"
import {
  LANGUAGE_ID,
  builtins,
  editorOptions,
  keywords,
  languageConfiguration,
  monarch,
  typeKeywords,
} from "./iec61131-language"

// Both program source and folded library source share this local chunk.
// Non-ST projects can open without fetching or parsing the Monaco bundle.
type SourceEditorProps = Omit<EditorProps, "onChange"> & { onChange: (value: string | undefined) => void }
const Editor = lazy<ComponentType<SourceEditorProps>>(() => import("./monaco-local").catch((error) => {
  console.warn("Could not load the code editor", error)
  return { default: BasicEditor }
}))
const loading = <div role="status" className="p-4 text-[13px] text-muted-foreground">Loading code editor…</div>
let languageRegistered = false
// Completion providers live for the life of the page. Scope symbols to
// their model, including during a rapid switch to another POU.
const symbolsByModel = new WeakMap<editor.ITextModel, VariableInfo[]>()

const KEYWORD_SET = new Set(keywords.map((k) => k.toUpperCase()))
const TYPE_SET = new Set(typeKeywords.map((t) => t.toUpperCase()))
const BUILTIN_SET = new Set(builtins.map((b) => b.toUpperCase()))

// A stale asset URL after an upgrade should never trigger an automatic
// reload or leave the user without access to the current source buffer.
function BasicEditor({ value, onChange, options }: SourceEditorProps) {
  return (
    <div className="flex h-full flex-col">
      <div role="alert" className="border-b border-border bg-muted px-4 py-2 text-[13px]">
        Code editor failed to load. Showing plain text. Save any changes before reloading.
      </div>
      <textarea
        aria-label="Structured Text source"
        className="min-h-0 flex-1 resize-none bg-background p-4 font-mono text-sm"
        readOnly={options?.readOnly}
        spellCheck={false}
        autoCorrect="off"
        autoCapitalize="off"
        wrap="off"
        value={value}
        onChange={(event) => onChange(event.currentTarget.value)}
      />
    </div>
  )
}

type Props = {
  pouPath?: string
  value: string
  onChange: (value: string) => void
  diagnostics: CheckDiagnostic[]
  /** Library blocks open read-only — the server rejects writes under
   *  `pous/lib/**`, so the editor shouldn't accept them either. */
  readOnly?: boolean
  /** Kept for caller compatibility (no layout-thrashing DOM reveal). */
  spawnTick?: number
  /** Optional line/column jump target (e.g. clicking a diagnostic in the Problems drawer). */
  reveal?: { line: number; column: number; nonce: number } | null
}

export function STEditor({
  pouPath,
  value,
  onChange,
  diagnostics,
  readOnly = false,
  reveal = null,
}: Props) {
  const [view, setView] = useState<Parameters<OnMount> | null>(null)
  const handleMount: OnMount = useCallback((ed, monaco) => setView([ed, monaco]), [])
  const dark = useDarkMode()
  const theme = dark === "dark" ? ACID_DARK : ACID_LIGHT

  const options = useMemo(
    () => ({
      ...editorOptions,
      fontFamily: '"IBM Plex Mono", ui-monospace, "SF Mono", Menlo, Consolas, monospace',
      fontSize: 14,
      lineHeight: 22,
      readOnly,
      domReadOnly: readOnly,
    }),
    [readOnly],
  )

  const prepareEditor = useCallback((monaco: Monaco) => {
    defineAcidThemes(monaco)
    if (languageRegistered) return
    monaco.languages.register({ id: LANGUAGE_ID })
    monaco.languages.setMonarchTokensProvider(LANGUAGE_ID, monarch)
    monaco.languages.setLanguageConfiguration(LANGUAGE_ID, languageConfiguration)

    const Kind = monaco.languages.CompletionItemKind
    const detailKeyword = "keyword"
    const detailType = "IEC type"
    const detailBuiltin = "stdlib"
    monaco.languages.registerCompletionItemProvider(LANGUAGE_ID, {
      triggerCharacters: [],
      provideCompletionItems(model: editor.ITextModel, position: { lineNumber: number; column: number }) {
        const word = model.getWordUntilPosition(position)
        const range = {
          startLineNumber: position.lineNumber,
          endLineNumber: position.lineNumber,
          startColumn: word.startColumn,
          endColumn: word.endColumn,
        }
        const make = (label: string, kind: number, detail: string) => ({
          label,
          kind,
          insertText: label,
          detail,
          range,
        })
        const varSuggestions = (symbolsByModel.get(model) ?? []).map((s) => {
          const kind = s.direction === "fb_instance" ? Kind.Class : Kind.Variable
          return make(s.name, kind, `${s.direction} : ${s.type_name}`)
        })
        const fbTypeSuggestions = groupedFbs()
          .filter((g) => g.label !== "Standard")
          .flatMap((g) =>
            g.fbs.map((fb) => ({
              label: fb.type,
              kind: Kind.Class,
              insertText: fb.type,
              detail: fb.library ? `library · ${fb.library}` : "project FB",
              documentation: fb.description,
              range,
            })),
          )
        return {
          suggestions: [
            ...varSuggestions,
            ...fbTypeSuggestions,
            ...keywords.map((k) => make(k, Kind.Keyword, detailKeyword)),
            ...typeKeywords.map((t) => make(t, Kind.TypeParameter, detailType)),
            ...builtins.map((b) => make(b, Kind.Function, detailBuiltin)),
          ],
        }
      },
    })

    monaco.languages.registerHoverProvider(LANGUAGE_ID, {
      provideHover(model: editor.ITextModel, position: { lineNumber: number; column: number }) {
        const word = model.getWordAtPosition(position)
        if (!word) return null
        const lower = word.word.toLowerCase()
        const sym = symbolsByModel.get(model)?.find((s) => s.name.toLowerCase() === lower)
        if (sym) {
          return {
            range: {
              startLineNumber: position.lineNumber,
              endLineNumber: position.lineNumber,
              startColumn: word.startColumn,
              endColumn: word.endColumn,
            },
            contents: [
              { value: `**${sym.name}** : \`${sym.type_name}\`` },
              { value: `*${sym.direction}*` },
            ],
          }
        }
        const upper = word.word.toUpperCase()
        if (KEYWORD_SET.has(upper)) {
          return makeHover(position, word, "**keyword**")
        }
        if (TYPE_SET.has(upper)) {
          return makeHover(position, word, `**IEC type** \`${upper}\``)
        }
        if (BUILTIN_SET.has(upper)) {
          return makeHover(
            position,
            word,
            `**Standard library** — \`${upper}\`. Use \`cs check <CODE>\` for diagnostic details.`,
          )
        }
        return null
      },
    })

    languageRegistered = true
  }, [])

  // Jump editor cursor + scroll smoothly when a diagnostic is clicked in the Problems drawer.
  useEffect(() => {
    if (!reveal || !view) return
    const [ed] = view
    const lineNumber = Math.max(1, reveal.line)
    const column = Math.max(1, reveal.column)
    ed.revealPositionInCenter({ lineNumber, column })
    ed.setPosition({ lineNumber, column })
    ed.focus()
  }, [reveal, view])

  // Refetch symbols whenever the source settles (with cancellation so stale
  // responses from a previous buffer can never overwrite the current one).
  useEffect(() => {
    const model = view?.[0].getModel()
    if (!model) return
    let cancelled = false
    const handle = setTimeout(async () => {
      try {
        const next = await fetchSymbols(value, "st")
        if (!cancelled) symbolsByModel.set(model, next)
      } catch (e) {
        if (!cancelled) console.warn("ST symbols fetch failed:", e)
      }
    }, 350)
    return () => {
      cancelled = true
      clearTimeout(handle)
    }
  }, [value, pouPath, view])

  // Push diagnostics into Monaco's marker pool whenever they change.
  useEffect(() => {
    if (!view) return
    const [editor, monaco] = view
    const model = editor.getModel()
    if (!model) return
    const markers = diagnostics.map((d) => {
      const ctx = d.context.length > 0 ? ` — ${d.context.join(", ")}` : ""
      return {
        severity: monaco.MarkerSeverity.Error,
        message: `${d.code}: ${d.message}${ctx}`,
        startLineNumber: d.start_line,
        startColumn: d.start_column,
        endLineNumber: d.end_line,
        endColumn: Math.max(d.end_column, d.start_column + 1),
        code: d.code,
        source: "ironplc",
        relatedInformation: d.related.map((r) => ({
          resource: model.uri,
          message: r.message,
          startLineNumber: r.start_line,
          startColumn: r.start_column,
          endLineNumber: r.end_line,
          endColumn: Math.max(r.end_column, r.start_column + 1),
        })),
      }
    })
    monaco.editor.setModelMarkers(model, "iec61131", markers)
  }, [diagnostics, view])

  return (
    <Suspense fallback={loading}>
      <Editor
        height="100%"
        width="100%"
        language={LANGUAGE_ID}
        value={value}
        theme={theme}
        beforeMount={prepareEditor}
        onChange={(v) => onChange(v ?? "")}
        onMount={handleMount}
        loading={loading}
        options={options}
      />
    </Suspense>
  )
}

function makeHover(
  position: { lineNumber: number; column: number },
  word: { word: string; startColumn: number; endColumn: number },
  markdown: string,
) {
  return {
    range: {
      startLineNumber: position.lineNumber,
      endLineNumber: position.lineNumber,
      startColumn: word.startColumn,
      endColumn: word.endColumn,
    },
    contents: [{ value: markdown }],
  }
}
