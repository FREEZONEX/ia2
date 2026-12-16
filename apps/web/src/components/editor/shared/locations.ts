import type { FbdBlock } from "@/types/generated/FbdBlock"
import type { FbdLocation } from "@/types/generated/FbdLocation"
import type { LdLocation } from "@/types/generated/LdLocation"
import type { SfcLocation } from "@/types/generated/SfcLocation"

// Diagnostics and VM faults refer to the same graphical elements.
export function describeLd(loc: LdLocation | null | undefined): string {
  if (!loc) return "—"
  switch (loc.kind) {
    case "rung":
      return `rung ${loc.rung_id}`
    case "coil":
      return `rung ${loc.rung_id} · coil ${loc.coil_index}`
    case "fb_call":
      return `rung ${loc.rung_id} · ${loc.instance}(…)`
    case "variable":
      return `var ${loc.name}`
  }
}

export function describeFbd(
  loc: FbdLocation | null | undefined,
  blocks: FbdBlock[] = [],
): string {
  if (!loc) return "—"
  switch (loc.kind) {
    case "variable":
      return `var ${loc.name}`
    case "block": {
      const b = blocks.find((bb) => bb.id === loc.block_id)
      return b ? `block ${b.instance} (${b.fb_type})` : `block ${loc.block_id}`
    }
    case "output":
      return `output ${loc.variable}`
  }
}

export function describeSfc(loc: SfcLocation | null | undefined): string {
  if (!loc) return "—"
  switch (loc.kind) {
    case "variable":
      return `var ${loc.name}`
    case "step":
      return `step ${loc.name}`
    case "action":
      return `step ${loc.step} · action ${loc.action_index}`
    case "transition":
      return `transition #${loc.index}`
  }
}
