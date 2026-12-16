// One language service per visible ST model. The project-aware /api/check
// still owns editor diagnostics, including dependencies outside this buffer.
import type { CancellationToken, editor, Position } from "monaco-editor"

export type LspRange = {
  start: { line: number; character: number }
  end: { line: number; character: number }
}

export type LspLocation = { uri: string; range: LspRange; ia2Version?: string }
type Replies = {
  definition: LspLocation
  references: LspLocation[]
  documentHighlight: { range: LspRange }[]
  hover: { range: LspRange; contents: { value: string } }
  completion: { isIncomplete: boolean; items: { label: string; kind: number; detail: string }[] }
}

/** The LSP receives source text in memory; this URI identifies a logical
 * POU, not a file on the server's disk. Keep it independent of host drive
 * letters, and encode each segment so spaces, Unicode, # and % stay in
 * the document path instead of becoming an invalid URI or a fragment. */
export function pouDocumentUri(path: string): string {
  return `file:///${path.split("/").map(encodeURIComponent).join("/")}.st`
}

type Pending = { finish: (value: unknown) => void; send?: () => void }

export class LspClient {
  private readonly model: editor.ITextModel
  private readonly project?: string
  private readonly onReset: () => void
  readonly uri: string
  private readonly subscription: { dispose: () => void }
  private ws: WebSocket | null = null
  private ready = false
  private disposed = false
  private attempts = 0
  private reconnect: ReturnType<typeof setTimeout> | undefined
  private delay: ReturnType<typeof setTimeout> | undefined
  private sent: number | null = null
  private checking = false
  private nextId = 1
  private pending = new Map<number, Pending>()

  constructor(model: editor.ITextModel, path: string, project: string | undefined, onReset: () => void) {
    this.onReset = onReset
    this.model = model
    this.project = project
    this.uri = pouDocumentUri(path)
    this.subscription = model.onDidChangeContent(() => {
      this.cancel()
      clearTimeout(this.delay)
      this.delay = setTimeout(() => {
        this.delay = undefined
        this.flush()
      }, 150)
    })
    this.connect()
  }

  dispose() {
    this.disposed = true
    this.subscription.dispose()
    clearTimeout(this.reconnect)
    clearTimeout(this.delay)
    this.cancel()
    const ws = this.ws
    this.ws = null
    ws?.close(1000, "editor closed")
  }

  refresh() {
    if (this.disposed) return
    clearTimeout(this.reconnect)
    this.ws?.close(1000, "refresh bindings")
    this.reset()
    this.connect()
  }

  private reset() {
    this.ws = null
    this.ready = this.checking = false
    this.sent = null
    this.cancel()
    this.onReset()
  }

  private cancel() {
    for (const item of this.pending.values()) item.finish(null)
  }

  private connect() {
    if (this.disposed) return
    const proto = window.location.protocol === "https:" ? "wss" : "ws"
    const selector = this.project ? `?project=${encodeURIComponent(this.project)}` : ""
    const ws = new WebSocket(`${proto}://${window.location.host}/api/lsp${selector}`)
    this.ws = ws
    ws.onopen = () => {
      if (this.ws === ws) this.send("initialize", {
        processId: null, rootUri: null,
        capabilities: { textDocument: { publishDiagnostics: { versionSupport: true } } },
      }, 0)
    }
    ws.onmessage = ev => {
      if (this.ws !== ws) return
      let message
      try { message = JSON.parse(ev.data) } catch { return }
      if (message?.id === 0 && message.result?.capabilities && !this.ready) {
        this.ready = true
        this.attempts = 0
        this.send("initialized", {})
        this.flush()
      } else if (message?.method === "textDocument/publishDiagnostics") {
        if (message.params?.uri !== this.uri || message.params.version !== this.sent) return
        this.checking = false
        if (this.pending.size || !this.delay) this.flush()
      } else if (typeof message?.id === "number") {
        this.pending.get(message.id)?.finish(message.result ?? null)
      }
    }
    ws.onclose = ev => {
      if (this.ws !== ws) return
      this.reset()
      // A project mutation invalidates all bindings. Reopen with the
      // current model text, including edits made after the disk save.
      if (ev.code === 4001) {
        this.connect()
        return
      }
      if (ev.code !== 1000 && ev.reason) console.warn(`ST navigation unavailable: ${ev.reason}`)
      if (!this.disposed && ![1000, 1008, 1011].includes(ev.code) && this.attempts < 5) {
        const ms = Math.min(15_000, 1000 * 2 ** this.attempts++)
        this.reconnect = setTimeout(() => this.connect(), ms)
      }
    }
  }

  private send(method: string, params: unknown, id?: number) {
    if (this.ws?.readyState !== WebSocket.OPEN) return
    this.ws.send(JSON.stringify({ jsonrpc: "2.0", id, method, params }))
  }

  // Back pressure: never queue multiple complete copies of a source behind
  // a slow compiler. A diagnostic notification acknowledges a revision.
  private flush() {
    if (!this.ready || this.checking || this.model.isDisposed()) return
    const version = this.model.getVersionId()
    if (version !== this.sent) {
      const text = this.model.getValue()
      const textDocument = { uri: this.uri, version }
      if (this.sent === null) {
        this.send("textDocument/didOpen", { textDocument: { ...textDocument, languageId: "iec61131", text } })
      } else {
        this.send("textDocument/didChange", { textDocument, contentChanges: [{ text }] })
      }
      this.checking = true
      this.sent = version
    }
    for (const item of this.pending.values()) item.send?.()
  }

  request<K extends keyof Replies>(
    method: K, position: Position, token: CancellationToken, includeDeclaration = false,
  ): Promise<Replies[K] | null> {
    if (!this.ws || token.isCancellationRequested || this.pending.size >= 16) return Promise.resolve(null)
    const version = this.model.getVersionId()
    // An automatic highlight during typing should not force a full sync.
    if (method === "documentHighlight" && version !== this.sent) return Promise.resolve(null)
    const id = this.nextId++
    return new Promise(resolve => {
      const finish = (value: unknown) => {
        if (!this.pending.delete(id)) return
        clearTimeout(timeout)
        cancel.dispose()
        const current = !this.model.isDisposed() && this.model.getVersionId() === version
        resolve(current && !token.isCancellationRequested ? value as Replies[K] | null : null)
      }
      const timeout = setTimeout(() => finish(null), 2000)
      const cancel = token.onCancellationRequested(() => finish(null))
      const send = () => {
        this.pending.set(id, { finish })
        this.send(`textDocument/${method}`, {
          textDocument: { uri: this.uri },
          position: { line: position.lineNumber - 1, character: position.column - 1 },
          context: method === "references" ? { includeDeclaration } : undefined,
        }, id)
      }
      this.pending.set(id, { finish, send })
      this.flush()
    })
  }
}
