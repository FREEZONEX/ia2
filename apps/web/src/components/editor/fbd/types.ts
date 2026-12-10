import type { FbdBlock } from "@/types/generated/FbdBlock"

/** Live state of a block output pin and readable variables when online. */
export type LivePins = {
  /** Boolean power state (`true` energized, `false` de-energized, `null` unknown). */
  pin: (block: FbdBlock, pin: string) => boolean | null
  /** Formatted live text for a bound output pin (e.g. `42.5`, `T#800ms`, `TRUE`). */
  pinText?: (block: FbdBlock, pin: string) => string | null
  /** Formatted live text for an input variable (e.g. `pv` -> `63.2`). */
  varText?: (name: string) => string | null
}

/** Selected inter-block wire (identified by its target block & input pin). */
export interface SelectedWire {
  targetBlockId: string
  targetPin: string
  fromBlockId: string
  fromPin: string
}

/** Snapshot of an in-flight wire-drag. `fromBlockId` / `fromPin` are
 *  the source endpoint locked at drag-start; `currentX` / `currentY`
 *  follow the cursor in SVG-space and drive the preview line. */
export interface WireDrag {
  fromBlockId: string
  fromPin: string
  /** Source-end SVG coordinate (right edge of the source pin's dot). */
  fromX: number
  fromY: number
  /** Cursor SVG coordinate, updated on every pointermove. */
  currentX: number
  currentY: number
}

/** Target endpoint of a wire-drag drop. */
export interface WireDropTarget {
  blockId: string
  pin: string
}
