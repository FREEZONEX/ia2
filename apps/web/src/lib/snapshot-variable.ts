import type { VarSnapshot } from "@/types/generated/VarSnapshot"
import type { VarValue } from "@/types/generated/VarValue"

// Task instance names admit Unicode. Case the prefix on its own (Greek
// final sigma depends on context). ST identifiers use ASCII case only.
export { key as variableKey }
function key(name: string): string {
  const dot = name.indexOf(".")
  const leaf = name.slice(dot + 1)
  const folded = /^[\x00-\x7f]*$/.test(leaf) ? leaf.toLowerCase() : leaf
  return dot < 0 ? folded : name.slice(0, dot).toLowerCase() + "." + folded
}

type Index = { exact: Map<string, number>; bare: Map<string, number> }
const indices = new WeakMap<object, Index>()

function insert(map: Map<string, number>, name: string, index: number) {
  map.set(name, map.has(name) ? -1 : index)
}

// A delta keeps the same layout and the same names. Store offsets so
// previous values can be collected and no index is rebuilt on a delta.
function indexSnapshot(snapshot: VarSnapshot): Index {
  const identity = snapshot.instances ?? snapshot
  const cached = indices.get(identity)
  if (cached) return cached
  const exact = new Map<string, number>()
  const bare = new Map<string, number>()
  const { vars, instances } = snapshot
  for (let i = 0; i < vars.length; i++) {
    const name = key(vars[i].name)
    insert(exact, name, i)
    insert(bare, name.slice(name.indexOf(".") + 1), i)
  }
  if (instances) {
    let start = 0
    for (const { instance, count } of instances) {
      const end = start + count
      if (!Number.isSafeInteger(count) || count < 0 || end > vars.length) break
      const prefix = instance.toLowerCase() + "."
      for (let i = start; i < end; i++) {
        const name = vars[i].name
        if (!name.includes(".")) insert(exact, prefix + key(name), i)
      }
      start = end
    }
  }
  const index = { exact, bare }
  indices.set(identity, index)
  return index
}

/** Resolve ownership before quality. A missing qualified name must never
 * select a different program's row, even when that row is healthy. */
export function snapshotVariable(
  snapshot: VarSnapshot | null,
  name: string,
): VarValue | null {
  if (!snapshot) return null
  const { exact, bare } = indexSnapshot(snapshot)
  const id = key(name)
  const dot = id.indexOf(".")
  const index = dot < 0
    ? bare.get(id)
    : exact.get(id) ?? (snapshot.instances ? undefined : exact.get(id.slice(dot + 1)))
  return index === undefined ? null : snapshot.vars[index] ?? null
}
