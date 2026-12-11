// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen } from "@testing-library/react"
import { afterEach, describe, expect, it, vi } from "vitest"
import { ErrorBoundary } from "./error-boundary"

function Boom({ shouldThrow }: { shouldThrow: boolean }) {
  if (shouldThrow) throw new Error("render explosion")
  return <div>healthy pane</div>
}

afterEach(() => {
  cleanup()
  vi.restoreAllMocks()
})

describe("ErrorBoundary", () => {
  it("isolates a render crash and recovers when resetKey changes or Try again is clicked", () => {
    vi.spyOn(console, "error").mockImplementation(() => {})
    const view = render(
      <ErrorBoundary label="Editor" resetKey="a">
        <Boom shouldThrow />
      </ErrorBoundary>,
    )
    expect(screen.getByRole("alert").textContent).toContain("Editor encountered an error")
    expect(screen.getByRole("alert").textContent).toContain("render explosion")

    // Switching resetKey clears the error and renders the healthy child.
    view.rerender(
      <ErrorBoundary label="Editor" resetKey="b">
        <Boom shouldThrow={false} />
      </ErrorBoundary>,
    )
    expect(screen.getByText("healthy pane")).toBeTruthy()

    // Crash again and recover via the Retry button once the underlying issue clears.
    view.rerender(
      <ErrorBoundary label="Editor" resetKey="b">
        <Boom shouldThrow />
      </ErrorBoundary>,
    )
    expect(screen.getByRole("alert")).toBeTruthy()
    view.rerender(
      <ErrorBoundary label="Editor" resetKey="b">
        <Boom shouldThrow={false} />
      </ErrorBoundary>,
    )
    fireEvent.click(screen.getByRole("button", { name: "Retry" }))
    expect(screen.getByText("healthy pane")).toBeTruthy()
  })
})
