import type { HmiNode } from "@/types/generated/HmiNode"

export function findNode(root: HmiNode, id: string): HmiNode | null {
  if (root.id === id) return root
  if (root.type === "group") {
    for (const child of root.children) {
      const hit = findNode(child, id)
      if (hit) return hit
    }
  }
  return null
}
