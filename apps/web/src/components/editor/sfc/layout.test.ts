import { describe, expect, it } from "vitest"
import type { SfcProgram } from "@/types/generated/SfcProgram"
import { layoutSfc, roundedOrthoPath } from "./layout"

describe("layoutSfc directed-graph flowchart layout", () => {
  it("aligns a linear cycle on one vertical spine and routes the back-edge on the left margin", () => {
    const prog: SfcProgram = {
      name: "batch",
      pou_type: "program",
      variables: [],
      initial_step: "IDLE",
      steps: [
        { name: "IDLE", actions: [] },
        { name: "FILL", actions: [{ qualifier: "N", body: "inlet := TRUE" }] },
        { name: "DRAIN", actions: [{ qualifier: "N", body: "outlet := TRUE" }] },
      ],
      transitions: [
        { from: "IDLE", to: "FILL", condition: "start_cmd" },
        { from: "FILL", to: "DRAIN", condition: "level >= 80.0" },
        { from: "DRAIN", to: "IDLE", condition: "level <= 5.0" },
      ],
    }
    const lay = layoutSfc(prog, true)
    const idle = lay.stepByName.get("IDLE")!
    const fill = lay.stepByName.get("FILL")!
    const drain = lay.stepByName.get("DRAIN")!

    // Forward steps share the exact same vertical spine center X and increase in Y.
    expect(idle.cx).toBe(fill.cx)
    expect(fill.cx).toBe(drain.cx)
    expect(idle.y).toBeLessThan(fill.y)
    expect(fill.y).toBeLessThan(drain.y)

    // Forward transition bars are centered directly on the step spine.
    expect(lay.edges[0].kind).toBe("forward")
    expect(lay.edges[0].barX).toBe(idle.cx)
    expect(lay.edges[1].kind).toBe("forward")
    expect(lay.edges[1].barX).toBe(fill.cx)

    // Back-edge DRAIN -> IDLE is classified as back and routes left of the step boxes.
    expect(lay.edges[2].kind).toBe("back")
    expect(lay.edges[2].postPath).toContain("Q ")
    expect(lay.edges[2].arrowTip.y).toBe(idle.y)
    expect(idle.x).toBeGreaterThan(40) // left margin reserved for return lane
  })

  it("creates divergence and convergence rails for branching workflows", () => {
    const prog: SfcProgram = {
      name: "fork_merge",
      pou_type: "program",
      variables: [],
      initial_step: "START",
      steps: [
        { name: "START", actions: [] },
        { name: "FAST", actions: [{ qualifier: "N", body: "speed := 100.0" }] },
        { name: "SLOW", actions: [{ qualifier: "N", body: "speed := 30.0" }] },
        { name: "DONE", actions: [] },
      ],
      transitions: [
        { from: "START", to: "FAST", condition: "fast_mode" },
        { from: "START", to: "SLOW", condition: "NOT fast_mode" },
        { from: "FAST", to: "DONE", condition: "finished" },
        { from: "SLOW", to: "DONE", condition: "finished" },
      ],
    }
    const lay = layoutSfc(prog, true)
    const fast = lay.stepByName.get("FAST")!
    const slow = lay.stepByName.get("SLOW")!
    const done = lay.stepByName.get("DONE")!

    // Sibling branches sit on the same layer without overlapping actions.
    expect(fast.layer).toBe(slow.layer)
    expect(fast.actions[0].x + fast.actions[0].w).toBeLessThan(slow.x)
    expect(done.layer).toBeGreaterThan(fast.layer)

    // Both divergence and convergence rails are emitted.
    expect(lay.divergenceRails.some((r) => r.stepName === "START")).toBe(true)
    expect(lay.convergenceRails.some((r) => r.stepName === "DONE")).toBe(true)

    // Multi-outbound transitions carry evaluation priority #1 and #2.
    expect(lay.edges[0].priority).toBe(1)
    expect(lay.edges[1].priority).toBe(2)
    expect(lay.edges[0].siblingCount).toBe(2)
  })

  it("places unreachable steps cleanly without fabricating fall-through edges", () => {
    const prog: SfcProgram = {
      name: "orphan",
      pou_type: "program",
      variables: [],
      initial_step: "A",
      steps: [
        { name: "A", actions: [] },
        { name: "ORPHAN", actions: [] },
      ],
      transitions: [],
    }
    const lay = layoutSfc(prog, false)
    expect(lay.edges).toHaveLength(0)
    expect(lay.stepByName.get("A")!.reachable).toBe(true)
    expect(lay.stepByName.get("ORPHAN")!.reachable).toBe(false)
    expect(lay.stepByName.get("ORPHAN")!.y).toBeGreaterThan(lay.stepByName.get("A")!.y)
  })

  it("rounds 90-degree corners smoothly in roundedOrthoPath", () => {
    const d = roundedOrthoPath(
      [
        { x: 0, y: 0 },
        { x: 100, y: 0 },
        { x: 100, y: 100 },
      ],
      8,
    )
    expect(d).toBe("M 0 0 L 92 0 Q 100 0 100 8 L 100 100")
  })
})
