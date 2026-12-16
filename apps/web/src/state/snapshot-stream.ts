import type { SnapshotDelta } from "@/types/generated/SnapshotDelta"
import type { VarSnapshot } from "@/types/generated/VarSnapshot"

/** A decoder belongs to one EventSource. A full image from an older
 *  runtime still works. No edit is applied to an already published array. */
export class SnapshotStream {
  private base: VarSnapshot | null = null
  private project?: string

  reset() {
    this.base = null
    this.project = undefined
  }

  read(frame: VarSnapshot | SnapshotDelta, project?: string): VarSnapshot {
    if ("vars" in frame && Array.isArray(frame.vars)) {
      this.base = frame
      this.project = project
      return frame
    }
    const base = this.base
    if (!base || !("base_sequence" in frame) || !base.run_id || base.run_id !== frame.run_id ||
        project !== this.project || base.sequence !== frame.base_sequence ||
        !Number.isSafeInteger(frame.sequence) || frame.sequence !== frame.base_sequence + 1 ||
        frame.count !== base.vars.length || !Array.isArray(frame.changes) ||
        !Number.isSafeInteger(frame.scan_count) || frame.scan_count < base.scan_count ||
        !Number.isSafeInteger(frame.timestamp_us) || frame.timestamp_us < base.timestamp_us) {
      throw new Error("Missing or incompatible snapshot base")
    }
    const vars = frame.changes.length ? base.vars.slice() : base.vars
    let last = -1
    for (const [i, value] of frame.changes) {
      if (!Number.isSafeInteger(i) || i <= last || i >= vars.length ||
          value.name !== vars[i].name || value.type_name !== vars[i].type_name ||
          value.access !== vars[i].access || typeof value.value !== "string") {
        throw new Error("Incompatible snapshot row")
      }
      vars[i] = value
      last = i
    }
    const { run_id, sequence, timestamp_us, scan_count, device_health } = frame
    this.base = { run_id, sequence, timestamp_us, scan_count, instances: base.instances, vars, device_health: device_health ?? undefined }
    return this.base
  }
}
