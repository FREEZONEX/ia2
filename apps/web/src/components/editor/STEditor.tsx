import type { EditorProps, OnMount } from "@monaco-editor/react"
import type * as EditorAPI from "monaco-editor/editor"
import type { editor, languages } from "monaco-editor"
import { type ComponentType, lazy, Suspense, useCallback, useEffect, useMemo, useState } from "react"

import { type LspRange, LspClient, pouDocumentUri } from "@/lib/lsp-client"
import { type Navigation, ProjectLinks } from "./project-links"
import { useDarkMode } from "@/lib/dark-mode"
import { groupedFbs } from "@/lib/ld-fbs"
import type { CheckDiagnostic } from "@/types/generated/CheckDiagnostic"
import { ACID_DARK, ACID_LIGHT, defineAcidThemes } from "./acid-theme"
import {
  LANGUAGE_ID,
  builtins,
  editorColumn,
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
const clients = new WeakMap<editor.ITextModel, LspClient>()
const links = new WeakMap<editor.ITextModel, ProjectLinks>()

function editorRange(range: LspRange) {
  return {
    startLineNumber: range.start.line + 1,
    startColumn: range.start.character + 1,
    endLineNumber: range.end.line + 1,
    endColumn: range.end.character + 1,
  }
}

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

type Props = Navigation & {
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
  reveal?: { line: number; column: number } | null
}

export function STEditor({
  pouPath,
  project,
  onOpen,
  onFailure,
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

  // Monaco keeps a leading BOM outside the editable text. Keep it in the
  // file buffer for saves and undo. File positions include the prefix.
  const prefix = value.startsWith("\uFEFF") ? "\uFEFF" : ""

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

  const prepareEditor = useCallback((monaco: typeof EditorAPI) => {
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
      async provideCompletionItems(model, position, _context, token) {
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
        const list = await clients.get(model)?.request("completion", position, token)
        if (token.isCancellationRequested) return
        const varSuggestions = (list?.items ?? []).map(({ label, detail, kind }) => {
          // LSP and Monaco use different numeric discriminants.
          const icon = kind === 3 ? Kind.Function : kind === 7 ? Kind.Class
            : kind === 9 ? Kind.Module : kind === 21 ? Kind.Constant
            : kind === 22 ? Kind.Struct : Kind.Variable
          return make(label, icon, detail)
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
          incomplete: list?.isIncomplete,
          suggestions: [
            ...varSuggestions,
            ...fbTypeSuggestions,
            ...keywords.map((k) => make(k, Kind.Keyword, detailKeyword)),
            ...typeKeywords.map((t) => make(t, Kind.TypeParameter, detailType)),
            ...builtins.map((b) => make(b, Kind.Function, detailBuiltin)),
          ],
        }
      },
    } satisfies languages.CompletionItemProvider)

    monaco.languages.registerDefinitionProvider(LANGUAGE_ID, {
      async provideDefinition(model, position, token) {
        const client = clients.get(model)
        const target = await client?.request("definition", position, token)
        if (!target || !client) return null
        const uris = await links.get(model)?.resolve([target], client.uri, token)
        return uris ? { uri: uris[0], range: editorRange(target.range) } : null
      },
    } satisfies languages.DefinitionProvider)
    monaco.languages.registerReferenceProvider(LANGUAGE_ID, {
      async provideReferences(model, position, context, token) {
        const client = clients.get(model)
        const found = await client?.request("references", position, token, context.includeDeclaration)
        if (!found || !client) return null
        const uris = await links.get(model)?.resolve(found, client.uri, token)
        return uris ? found.map((at, i) => ({ uri: uris[i], range: editorRange(at.range) })) : null
      },
    } satisfies languages.ReferenceProvider)
    monaco.languages.registerDocumentHighlightProvider(LANGUAGE_ID, {
      async provideDocumentHighlights(model, position, token) {
        const found = await clients.get(model)?.request("documentHighlight", position, token)
        return found?.map(at => ({ range: editorRange(at.range) }))
      },
    } satisfies languages.DocumentHighlightProvider)
    monaco.languages.registerHoverProvider(LANGUAGE_ID, {
      async provideHover(model, position, token) {
        const word = model.getWordAtPosition(position)
        if (!word) return null
        const version = model.getVersionId()
        const hover = await clients.get(model)?.request("hover", position, token)
        if (token.isCancellationRequested || model.isDisposed() || model.getVersionId() !== version) return null
        if (hover) {
          return {
            range: editorRange(hover.range),
            contents: [{ value: "`" + hover.contents.value + "`" }],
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
    } satisfies languages.HoverProvider)

    languageRegistered = true
  }, [])

  // Jump editor cursor + scroll smoothly when a diagnostic is clicked in the Problems drawer.
  useEffect(() => {
    if (!reveal || !view) return
    const [ed] = view
    const lineNumber = Math.max(1, reveal.line)
    const column = editorColumn(prefix, lineNumber, reveal.column)
    ed.revealPositionInCenter({ lineNumber, column })
    ed.setPosition({ lineNumber, column })
    ed.focus()
  }, [reveal, view, prefix])

  useEffect(() => {
    if (!view) return
    const model = view[0].getModel()
    if (!model) return
    const client: LspClient = new LspClient(model, pouPath ?? "library", project, () => navigation.reset())
    const navigation = new ProjectLinks(view[1], model, { project, onOpen, onFailure }, () => client.refresh())
    clients.set(model, client)
    links.set(model, navigation)
    return () => {
      links.delete(model)
      clients.delete(model)
      navigation.dispose()
      client.dispose()
    }
  }, [pouPath, view, project, onOpen, onFailure])

  // Push diagnostics into Monaco's marker pool whenever they change.
  useEffect(() => {
    if (!view) return
    const [editor, monaco] = view
    const model = editor.getModel()
    if (!model) return
    function markerRange(at: Pick<CheckDiagnostic, "start_line" | "start_column" | "end_line" | "end_column">) {
      const startColumn = editorColumn(prefix, at.start_line, at.start_column)
      const end = editorColumn(prefix, at.end_line, at.end_column)
      return {
        startLineNumber: at.start_line,
        startColumn,
        endLineNumber: at.end_line,
        endColumn: at.end_line === at.start_line ? Math.max(end, startColumn + 1) : end,
      }
    }
    const markers = diagnostics.map((d) => {
      const ctx = d.context.length > 0 ? ` — ${d.context.join(", ")}` : ""
      return {
        severity: monaco.MarkerSeverity.Error,
        message: `${d.code}: ${d.message}${ctx}`,
        ...markerRange(d),
        code: d.code,
        source: "ia2-st",
        relatedInformation: d.related.map((r) => ({
          resource: model.uri,
          message: r.message,
          ...markerRange(r),
        })),
      }
    })
    monaco.editor.setModelMarkers(model, "iec61131", markers)
  }, [diagnostics, view, prefix])

  return (
    <Suspense fallback={loading}>
      <Editor
        height="100%"
        width="100%"
        language={LANGUAGE_ID}
        path={pouPath ? pouDocumentUri(pouPath) : undefined}
        saveViewState={false}
        value={value.slice(prefix.length)}
        theme={theme}
        beforeMount={prepareEditor}
        onChange={(v) => onChange(prefix + (v ?? ""))}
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
