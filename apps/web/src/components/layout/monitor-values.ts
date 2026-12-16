import type { VarValue } from "@/types/generated/VarValue"

const WRITE_TYPES = new Set([
  "BOOL", "REAL", "SINT", "INT", "DINT", "USINT", "UINT", "UDINT",
  "BYTE", "WORD", "DWORD", "LINT", "ULINT", "LWORD", "LREAL",
])

export function canWriteMonitorType(typeName: string): boolean {
  return WRITE_TYPES.has(typeName.toUpperCase())
}

/** Parse display values without silently truncating REALs or guessing zero. */
export function monitorWriteValue(text: string, typeName: string): number | bigint {
  if (!canWriteMonitorType(typeName)) throw new Error(`${typeName} writes are not supported`)
  const trimmed = text.trim()
  const type = typeName.toUpperCase()
  if (type === "LINT" || type === "ULINT" || type === "LWORD") {
    if (trimmed.length > 128) throw new Error("Integer literal is too long")
    if (/^16#[0-9a-f]+$/i.test(trimmed)) return BigInt("0x" + trimmed.slice(3))
    if (!/^[+-]?\d+$/.test(trimmed)) throw new Error(`${type} requires a whole number`)
    return BigInt(trimmed)
  }
  const value = /^16#[0-9a-f]+$/i.test(trimmed)
    ? Number.parseInt(trimmed.slice(3), 16)
    : Number(trimmed)
  if (!trimmed || !Number.isFinite(value)) throw new Error("Enter a finite number")
  if (type !== "REAL" && type !== "LREAL" && !Number.isInteger(value)) {
    throw new Error(`${typeName} requires a whole number`)
  }
  return value
}

export function currentForceValue(variable: VarValue): number | bigint {
  if (variable.type_name.toUpperCase() === "BOOL") {
    if (variable.value === "TRUE") return 1
    if (variable.value === "FALSE") return 0
    throw new Error("BOOL value is unavailable")
  }
  return monitorWriteValue(variable.value, variable.type_name)
}
