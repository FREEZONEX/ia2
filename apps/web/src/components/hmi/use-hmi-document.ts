import { useCallback, useEffect, useRef, useState } from "react"
import { useHmiMutation } from "@/state/hmi-live"
import type { HmiDoc } from "@/types/generated/HmiDoc"
import type { HmiHost } from "./host"

export type SpawnAnimations = ReadonlySet<string>
export type LoadedHmi = { doc: HmiDoc; revision: number }

export function useHmiDocument(
  host: HmiHost,
  path: string,
  project?: string,
  onDocLoaded?: (doc: HmiDoc | null) => void,
  refreshToken?: number,
) {
  const [loaded, setLoaded] = useState<LoadedHmi | null>(null)
  const [loadError, setLoadError] = useState<string | null>(null)
  const mutation = useHmiMutation(project)
  const loadRevision = useRef(0)

  // ---- document load + live reload --------------------------------
  const load = useCallback(async () => {
    const revision = ++loadRevision.current
    try {
      const d = await host.fetchDoc(path)
      if (revision !== loadRevision.current) return
      setLoaded({ doc: d, revision })
      setLoadError(null)
      onDocLoaded?.(d)
    } catch (e) {
      if (revision !== loadRevision.current) return
      setLoadError(String(e))
      onDocLoaded?.(null)
    }
  }, [path, host, onDocLoaded])

  useEffect(() => {
    setLoaded(null)
    setLoadError(null)
    return () => { loadRevision.current++ }
  }, [load])
  useEffect(() => { void load() }, [load, refreshToken])

  // CSS fades all touched nodes together for 180 ms. A full generation
  // shouldn't schedule a second geometry search per node on every scan.
  const [spawn, setSpawn] = useState<SpawnAnimations>(() => new Set())
  useEffect(() => {
    if (!mutation || mutation.path !== path) {
      setSpawn(new Set())
      return
    }
    void load()
    setSpawn(new Set(mutation.touched))
    if (mutation.touched.length === 0) return
    const timer = setTimeout(() => setSpawn(new Set()), 300)
    return () => clearTimeout(timer)
  }, [mutation, path, load])

  const isCurrentRevision = useCallback((revision: number) => loadRevision.current === revision, [])
  return { loaded, loadError, load, isCurrentRevision, spawn }
}
