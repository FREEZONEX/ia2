/** Pin the action to its originating frame. Older runtimes have no run id. */
export function runHeaders(runId?: string): Record<string, string> {
  return runId ? { "X-IA2-Run-Id": runId } : {}
}

// Narrow inputs retain the legacy encoding. Wide values become typed
// literals before JSON serialization, so bigint never passes through Number.
const word = new DataView(new ArrayBuffer(4))

export function encodeForWrite(value: number | bigint, typeName: string): number | string {
  const type = typeName.toUpperCase()
  if (type === "LINT" || type === "ULINT" || type === "LWORD") {
    if (typeof value === "number" && !Number.isSafeInteger(value)) {
      throw new Error(`${type} needs an exact integer`)
    }
    const n = BigInt(value)
    const checked = type === "LINT" ? BigInt.asIntN(64, n) : BigInt.asUintN(64, n)
    if (checked !== n) throw new Error(`Value is outside the ${type} range`)
    if (type === "LWORD") return `LWORD#16#${n.toString(16).toUpperCase().padStart(16, "0")}`
    return `${type}#${n}`
  }
  if (typeof value === "bigint") throw new Error(`Unexpected wide integer for ${type}`)
  if (!Number.isFinite(value)) throw new Error("Enter a finite number")
  if (type === "LREAL") return `LREAL#${Object.is(value, -0) ? "-0" : value}`
  if (type === "REAL") {
    if (!Number.isFinite(Math.fround(value))) throw new Error("Value is outside the REAL range")
    word.setFloat32(0, value)
    return word.getInt32(0)
  }
  if (!Number.isInteger(value)) throw new Error(`${type} needs a whole number on the debug API`)
  if (type === "UDINT" || type === "DWORD") {
    if (value < 0 || value > 0xffffffff) throw new Error(`${type} requires 0..4294967295`)
    return value | 0
  }
  if (type === "BOOL" && value !== 0 && value !== 1) throw new Error("BOOL requires 0 or 1")
  if (value < -0x80000000 || value > 0x7fffffff) throw new Error("Value exceeds the signed 32-bit API")
  return value
}

function decoded(wordValue: unknown, typeName: string): number | string | null {
  if (typeof wordValue === "string") {
    const type = typeName.toUpperCase()
    if (!wordValue.startsWith(`${type}#`) || wordValue.length > 128) return null
    const text = wordValue.slice(type.length + 1)
    if (type === "LREAL") {
      if (!/^-?\d+(\.\d+)?(e[+-]?\d+)?$/i.test(text)) return null
      const value = Number(text)
      return Number.isFinite(value) ? value : null
    }
    if (type === "LWORD") return /^16#[0-9A-F]{16}$/.test(text) ? text : null
    if ((type !== "LINT" && type !== "ULINT") || !/^-?\d{1,20}$/.test(text)) return null
    const value = BigInt(text)
    const exact = type === "LINT" ? BigInt.asIntN(64, value) : BigInt.asUintN(64, value)
    return value === exact ? String(value) : null
  }
  if (typeof wordValue !== "number" || (wordValue | 0) !== wordValue) return null
  switch (typeName.toUpperCase()) {
    case "REAL":
      word.setInt32(0, wordValue)
      return Number.isFinite(word.getFloat32(0)) ? word.getFloat32(0) : null
    case "UDINT":
    case "DWORD":
      return wordValue >>> 0
    default:
      return wordValue
  }
}

/** Report any change the controller made to the value we actually sent. */
export function writeNotice(body: unknown, requested: number | string, typeName: string): string | null {
  const applied = (body as { value?: unknown } | null)?.value
  const delivery = undeliveredFrom(body)
  const actual = decoded(applied, typeName)
  const intended = decoded(requested, typeName)
  if (typeof applied !== typeof requested || actual === null || intended === null) {
    return delivery ?? "The runtime did not confirm the applied value"
  }
  if (Object.is(actual, intended)) return delivery
  const note = `Runtime applied ${actual} (requested ${intended})`
  return delivery ? `${note}. ${delivery}` : note
}

/** One wording for both hosts when the runtime applied a write but the
 *  device carrying that variable has a dead transport.
 *
 *  Deliberately not "failed": the value DID land in the program and will
 *  flush if the link returns. What the operator must not conclude is that
 *  the plant acted on it. Lives here, beside the encoder, because the IDE
 *  server path and the edge panel path both already come through this
 *  module and must say the same thing. */
export function undeliveredNotice(device: string): string {
  return `Set in the program, but NOT reaching the field — device "${device}" link is down; do not read this as the plant having obeyed`
}

/** Read the undelivered-device caveat out of a write response body.
 *
 *  The edge panel talks to the runtime's `/write`, whose body is hand-built
 *  JSON on the Rust side rather than a generated type — so nothing checks that
 *  this key still matches what the runtime emits. Named and tested on both
 *  sides for that reason: a rename there and a silent loss of the warning here
 *  would otherwise look identical to a healthy write.
 *
 *  Tolerant of a body that is missing, malformed, or from an older runtime
 *  that has no such field: those mean "nothing to report", not "failed". */
export function undeliveredFrom(body: unknown): string | null {
  const device = (body as { undelivered_device?: unknown } | null | undefined)
    ?.undelivered_device
  return typeof device === "string" && device !== "" ? undeliveredNotice(device) : null
}
