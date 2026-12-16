import { useEffect, useMemo, useState } from "react"
import { fetchProjectVariables } from "@/lib/api"
import { useRuntime } from "@/state/runtime"
import type { ProjectVariable } from "@/types/generated/ProjectVariable"
import type { VariableInfo } from "@/types/generated/VariableInfo"

// iomap.toml addresses scheduled instances. File names, PROGRAM names and
// instance names are three independent identifiers.
export function useWiringVariables() {
  const { project, tasks } = useRuntime()
  const [index, setIndex] = useState<{ owner: string; rows: ProjectVariable[]; error?: string }>()
  useEffect(() => {
    if (!project) return
    let cancelled = false
    const owner = project.path
    fetchProjectVariables(project.name).then(({ variables }) => {
      if (!cancelled) setIndex({ owner, rows: variables })
    }).catch((error) => {
      if (!cancelled) setIndex({ owner, rows: [], error: String(error) })
    })
    return () => { cancelled = true }
  }, [project])

  return useMemo(() => {
    const vars: Record<string, VariableInfo[]> = Object.create(null)
    const programs = new Map<string, VariableInfo[]>()
    const current = index?.owner === project?.path ? index : undefined
    for (const v of current?.rows ?? []) {
      if (!v.program || v.file_path.startsWith("lib/") || v.direction === "fb_instance") continue
      const type = v.program.toLowerCase()
      let group = programs.get(type)
      if (!group) programs.set(type, group = [])
      group.push({ name: v.name, type_name: v.type_name, direction: v.direction })
    }
    const scheduled = tasks.programs
    if (scheduled.length) {
      for (const { instance, program } of scheduled) vars[instance] = programs.get(program.toLowerCase()) ?? []
    } else {
      // Isolated runs use the declared program's name before scheduling.
      for (const file of project?.pous ?? []) {
        if (file.path.startsWith("lib/")) continue
        for (const decl of file.declarations) {
          if (decl.type === "program") vars[decl.name] = programs.get(decl.name.toLowerCase()) ?? []
        }
      }
    }
    return { vars, applications: Object.keys(vars), variableError: current?.error, ready: !!current && !current.error }
  }, [index, project, tasks.programs])
}
