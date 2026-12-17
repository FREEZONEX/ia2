import type { ModbusChannel } from "@/types/generated/ModbusChannel"
import { isRegister, modbusReadOnly, registerWidth } from "./ioWiring"

type Edit = {
  requested: ModbusChannel
  lastScale?: ModbusChannel["scale"]
  lastBit?: number
  lastStop?: number
}

// A draft can temporarily hide settings. Only active settings belong in
// the device document. Row identity survives filtering and moves, while a
// reload or a new channel with the same name always gets a fresh key.
export function createChannelEdits() {
  const edits = new WeakMap<ModbusChannel, Edit>()
  return {
    change(row: ModbusChannel, patch: Partial<ModbusChannel>) {
      const previous = edits.get(row)
      const lastScale = row.scale ?? previous?.lastScale
      const lastBit = row.bit ?? previous?.lastBit
      const lastStop = row.failsafe?.mode === "value" ? row.failsafe.value : previous?.lastStop
      const requested = { ...(previous?.requested ?? row), ...patch }

      // Re-enabling a control restores the last value the operator entered.
      if (patch.scale) {
        if (!row.scale && lastScale) requested.scale = lastScale
        delete requested.bit
      }
      if (patch.bit != null) {
        if (row.bit == null && lastBit != null) requested.bit = lastBit
        delete requested.scale
      }
      if (patch.failsafe?.mode === "value" && row.failsafe?.mode !== "value" && lastStop != null) {
        requested.failsafe = { mode: "value", value: lastStop }
      }

      // Leaving an input area must never implicitly enable writes.
      if (modbusReadOnly(requested)) requested.access = "read"
      const active = { ...requested }
      const register = isRegister(active.kind)
      if (!register || registerWidth(active) > 1) delete active.bit
      if (active.access === "read") {
        delete active.failsafe
        // A numeric input can already carry a deadband in a hand-edited
        // file. Preserve it when only the name or address changes.
        if (row.access !== "read" || row.deadband == null) delete active.deadband
      }
      if (!register || active.bit != null) {
        delete active.scale
        delete active.deadband
      }
      edits.set(active, { requested, lastScale, lastBit, lastStop })
      return active
    },
    saved(rows: ModbusChannel[]) {
      // Edits made while the save was in flight have their own keys.
      for (const row of rows) edits.delete(row)
    },
  }
}
