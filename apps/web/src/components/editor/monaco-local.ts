import { loader } from "@monaco-editor/react"
import * as monaco from "monaco-editor/editor"
import "monaco-editor/features/register.all"
import EditorWorker from "monaco-editor/editor/editor.worker?worker"

// ST supplies its own language services. Keep the full editor features, but
// avoid loading unrelated JavaScript/JSON/CSS/HTML language packs and workers.
// This module loads only for a source editor. Start its first local worker
// while Monaco mounts. WebKit can reject a late worker start on a page
// that's already navigating away. Hand it off exactly once: Monaco owns
// termination and may request a different worker later.
let firstWorker: Worker | undefined
try {
  firstWorker = new EditorWorker()
  firstWorker.onerror = () => {
    firstWorker?.terminate()
    firstWorker = undefined
  }
} catch {
  // A failed preload must not prevent the editor module from loading.
  // Let Monaco handle the normal request and its main-thread fallback.
}
globalThis.MonacoEnvironment = {
  getWorker() {
    if (!firstWorker) return new EditorWorker()
    const worker = firstWorker
    firstWorker = undefined
    worker.onerror = null
    return worker
  },
}

// Configure before React mounts Editor: the loader otherwise fetches Monaco
// from jsDelivr, which can leave an offline desktop stuck on "Loading...".
loader.config({ monaco })

// Keep the React entry behind this same import so that the local
// worker and loader are always configured before the editor mounts.
export { default } from "@monaco-editor/react"
