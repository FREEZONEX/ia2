// Standalone Monaco can display Peek only for models it already owns.
// Create read-only previews on demand and scope them to one editor session.
// The opener always goes through the workbench's normal dirty-file guard.
import type * as EditorAPI from "monaco-editor/editor"
import type { CancellationToken, editor, Uri } from "monaco-editor"
import { documentVersion, fetchPou } from "@/lib/api"
import { type LspLocation, pouDocumentUri } from "@/lib/lsp-client"

export type SourceLink = { path: string; version: string; line: number; column: number; refresh: () => void }
export type Navigation = {
  project?: string
  onOpen?: (target: SourceLink) => void
  onFailure?: (message: string) => void
}
type Preview = {
  uri: Uri
  version: string
  loaded: Promise<void>
  model?: editor.ITextModel
}

function savedFile(at: LspLocation) {
  if (!at.uri.startsWith("file:///") || !at.uri.endsWith(".st") || !at.ia2Version) return null
  const path = decodeURIComponent(at.uri.slice("file:///".length, -3))
  if (pouDocumentUri(path) !== at.uri || path.split("/").some(s => !s || s === "." || s === "..")) return null
  return { path, version: at.ia2Version }
}

export class ProjectLinks {
  private readonly previews = new Map<string, Preview>()
  private readonly opener: { dispose: () => void }
  private controller = new AbortController()
  private readonly refresh: () => void
  private readonly monaco: typeof EditorAPI
  private readonly owner: editor.ITextModel
  private readonly navigation: Navigation

  constructor(monaco: typeof EditorAPI, owner: editor.ITextModel, navigation: Navigation, refresh: () => void) {
    this.refresh = refresh
    this.owner = owner
    this.monaco = monaco
    this.navigation = navigation
    this.opener = monaco.editor.registerEditorOpener({
      openCodeEditor: (source, uri, at) => {
        if (!at || !navigation.onOpen || uri.scheme !== "ia2-pou" || source.getModel() !== owner) return false
        const path = uri.path.slice(1, -3)
        const preview = this.previews.get(path)
        if (!preview || preview.uri.toString() !== uri.toString()) return false
        navigation.onOpen({
          path, version: preview.version, refresh,
          line: "lineNumber" in at ? at.lineNumber : at.startLineNumber,
          column: "column" in at ? at.column : at.startColumn,
        })
        return true
      },
    } satisfies editor.ICodeEditorOpener)
  }

  dispose() {
    this.opener.dispose()
    this.reset()
  }

  reset() {
    this.controller.abort()
    this.controller = new AbortController()
    for (const preview of this.previews.values()) preview.model?.dispose()
    this.previews.clear()
  }

  private async load(path: string, version: string) {
    const cached = this.previews.get(path)
    if (cached?.version === version) return cached.loaded
    cached?.model?.dispose()
    const uri = this.monaco.Uri.from({
      scheme: "ia2-pou", path: `/${path}.st`, query: this.owner.id + version,
    })
    const { signal } = this.controller
    const entry: Preview = { uri, version, loaded: Promise.resolve() }
    this.previews.set(path, entry)
    entry.loaded = fetchPou(path, this.navigation.project, signal).then(pou => {
      if (signal.aborted || this.previews.get(path) !== entry) return
      if (pou.path !== path || documentVersion(pou) !== version) {
        throw new Error("The target changed on disk. Request its latest location again.")
      }
      entry.model = this.monaco.editor.createModel(pou.source, this.owner.getLanguageId(), uri)
    }).catch(error => {
      if (this.previews.get(path) === entry) this.previews.delete(path)
      throw error
    })
    return entry.loaded
  }

  async resolve(locations: LspLocation[], ownUri: string, token: CancellationToken): Promise<Uri[] | null> {
    const version = this.owner.getVersionId()
    const { signal } = this.controller
    const current = () => !signal.aborted && !token.isCancellationRequested
      && !this.owner.isDisposed() && this.owner.getVersionId() === version
    try {
      const unique = new Map<string, string>()
      const paths = locations.map(at => {
        if (at.uri === ownUri) return null
        const file = savedFile(at)
        if (!file || !this.navigation.onOpen || !this.navigation.project) throw new Error("Unknown source target")
        unique.set(file.path, file.version)
        return file.path
      })
      // A reference request may span thousands of uses of the same POU.
      // Fetch each file once. Bound both HTTP concurrency and Monaco models.
      if (unique.size > 64) throw new Error("This query exceeds the 64-file preview limit.")
      for (const [path, preview] of this.previews) {
        if (this.previews.size + unique.size <= 64) break
        if (unique.has(path)) continue
        preview.model?.dispose()
        this.previews.delete(path)
      }
      const queue = unique.entries()
      const worker = async () => {
        for (const [path, revision] of queue) {
          if (!current()) return
          await this.load(path, revision)
        }
      }
      await Promise.all(Array.from({ length: Math.min(unique.size, 4) }, worker))
      if (!current()) return null
      return paths.map(path => {
        if (path === null) return this.owner.uri
        const preview = this.previews.get(path)
        if (!preview?.model || preview.version !== unique.get(path)) throw new Error("The target has changed.")
        return preview.uri
      })
    } catch (error) {
      if (current()) {
        this.navigation.onFailure?.(String(error))
        // An out-of-process edit can change a target without an IDE event.
        this.refresh()
      }
      return null
    }
  }
}
