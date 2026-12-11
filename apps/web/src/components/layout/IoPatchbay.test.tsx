// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen } from "@testing-library/react"
import { useState } from "react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import type { Device } from "@/types/generated/Device"
import type { Mapping } from "@/types/generated/Mapping"
import type { VarSnapshot } from "@/types/generated/VarSnapshot"
import type { VariableInfo } from "@/types/generated/VariableInfo"
import { IoPatchbay } from "./IoPatchbay"

const devices: Device[] = [
  {
    name: "plant_io",
    protocol: "modbus",
    transport: { kind: "tcp", host: "127.0.0.1", port: 5502 },
    slave_id: 1,
    poll_interval_ms: 50,
    timeout_ms: 1000,
    reconnect_backoff_ms: 1000,
    channels: [
      {
        name: "pressure_pv",
        kind: "input_register",
        address: 0,
        data_type: "u16",
        word_order: "hi_lo",
        access: "read",
      },
      {
        name: "valve_cmd",
        kind: "holding_register",
        address: 1,
        data_type: "u16",
        word_order: "hi_lo",
        access: "write",
      },
    ],
  },
]

const varsByApp: Record<string, VariableInfo[]> = {
  main: [
    { name: "pv", type_name: "REAL", direction: "input" },
    { name: "cmd", type_name: "REAL", direction: "output" },
  ],
}

function mountPatchbay(opts?: {
  initial?: Mapping[]
  snapshot?: VarSnapshot | null
  isRunning?: boolean
}) {
  let latest: Mapping[] = opts?.initial ?? []
  function Harness() {
    const [mappings, setMappings] = useState<Mapping[]>(opts?.initial ?? [])
    latest = mappings
    return (
      <IoPatchbay
        applications={["main"]}
        varsByApp={varsByApp}
        devices={devices}
        mappings={mappings}
        lastSnapshot={opts?.snapshot ?? null}
        isRunning={opts?.isRunning ?? false}
        onAddMapping={(m) => setMappings((prev) => [...prev, m])}
        onUpdateMapping={(idx, patch) =>
          setMappings((prev) => prev.map((m, i) => (i === idx ? { ...m, ...patch } : m)))
        }
        onRemoveMapping={(idx) =>
          setMappings((prev) => prev.filter((_, i) => i !== idx))
        }
      />
    )
  }
  const view = render(<Harness />)
  return { ...view, getMappings: () => latest }
}

beforeEach(() => {
  vi.stubGlobal("PointerEvent", MouseEvent)
})

afterEach(() => {
  cleanup()
  vi.restoreAllMocks()
  vi.unstubAllGlobals()
})

describe("IoPatchbay wiring interactions", () => {
  it("supports click-to-wire even when clicking the left edge of a row away from its port", () => {
    const view = mountPatchbay()
    const varRow = view.container.querySelector('[data-var-name="pv"]') as HTMLElement
    const chRow = view.container.querySelector('[data-ch-name="pressure_pv"]') as HTMLElement
    expect(varRow).not.toBeNull()
    expect(chRow).not.toBeNull()

    // Click at (20, 40) on the variable row (far from port center), then release at same point.
    fireEvent.pointerDown(varRow, { button: 0, clientX: 20, clientY: 40 })
    fireEvent.pointerUp(window, { button: 0, clientX: 20, clientY: 40 })

    // Now click the read-only input register channel row -> infers `input`.
    fireEvent.pointerDown(chRow, { button: 0, clientX: 600, clientY: 40 })
    fireEvent.pointerUp(window, { button: 0, clientX: 600, clientY: 40 })

    expect(view.getMappings()).toEqual([
      {
        application: "main",
        variable: "pv",
        direction: "input",
        device: "plant_io",
        channel: "pressure_pv",
      },
    ])
  })

  it("supports drag-to-wire across the stage, direction flip, and disconnect", () => {
    const view = mountPatchbay()
    const varRow = view.container.querySelector('[data-var-name="cmd"]') as HTMLElement
    const chRow = view.container.querySelector('[data-ch-name="valve_cmd"]') as HTMLElement
    document.elementsFromPoint = vi.fn().mockReturnValue([chRow])

    fireEvent.pointerDown(varRow, { button: 0, clientX: 100, clientY: 80 })
    fireEvent.pointerMove(window, { button: 0, clientX: 480, clientY: 80 })
    fireEvent.pointerUp(window, { button: 0, clientX: 480, clientY: 80 })

    expect(view.getMappings()).toEqual([
      {
        application: "main",
        variable: "cmd",
        direction: "output",
        device: "plant_io",
        channel: "valve_cmd",
      },
    ])

    // Wire inspector is open for the newly created cable — flip direction, then disconnect.
    fireEvent.click(screen.getByTitle("Flip direction"))
    expect(view.getMappings()[0].direction).toBe("input")

    fireEvent.click(screen.getByRole("button", { name: /Disconnect/i }))
    expect(view.getMappings()).toEqual([])
  })

  it("displays live readings when running", () => {
    mountPatchbay({
      isRunning: true,
      snapshot: {
        timestamp_us: 1_000_000n,
        scan_count: 5n,
        vars: [{ name: "pv", type_name: "REAL", value: "42.5", bits: 0 }],
      },
    })
    expect(screen.getByText("42.5")).toBeTruthy()
  })
})
