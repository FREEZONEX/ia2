// @vitest-environment jsdom
import { describe, expect, it, vi } from "vitest"

vi.mock("monaco-editor/editor", () => ({
  editor: { create: vi.fn() },
}))
vi.mock("monaco-editor/features/register.all", () => ({}))
vi.mock("monaco-editor/editor/editor.worker?worker", () => ({
  default: class LocalEditorWorker {},
}))

describe("offline Monaco bootstrap", () => {
  it("resolves the installed editor without inserting a CDN loader script", async () => {
    const createElement = vi.spyOn(document, "createElement")
    try {
      await import("./monaco-local")
      const { loader } = await import("@monaco-editor/react")
      const monaco = await import("monaco-editor/editor")

      // Exercise the actual @monaco-editor/loader initialization contract.
      expect(await loader.init()).toBe(monaco)
      expect(createElement.mock.calls.some(([tag]) => tag === "script")).toBe(false)

      const { default: LocalEditorWorker } = await import(
        "monaco-editor/editor/editor.worker?worker"
      )
      expect(globalThis.MonacoEnvironment?.getWorker?.("", "iec61131"))
        .toBeInstanceOf(LocalEditorWorker)
    } finally {
      createElement.mockRestore()
    }
  })
})
