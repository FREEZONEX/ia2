import { useCallback, useEffect, useRef, useState } from "react"
import { useHmiMutation } from "@/state/hmi-live"
import type { HmiDoc } from "@/types/generated/HmiDoc"
import type { HmiHost } from "./host"

/** Per-element delay inside one spawn batch. */
export const SPAWN_STAGGER_MS = 80

export type SpawnAnimations = Map<string, { until: number; order: number }>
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

  // Spawn animation bookkeeping: ids touched by the latest mutation get
  // the class until their timer expires. A ref map keeps timers out of
  // render; the `anim` state just triggers the re-render.
  const spawnRef = useRef<SpawnAnimations>(new Map())
  const [, bumpAnim] = useState(0)
  useEffect(() => {
    spawnRef.current.clear()
    bumpAnim((n) => n + 1)
  }, [path])
  useEffect(() => {
    if (!mutation || mutation.path !== path) return
    void load()
    if (mutation.touched.length > 0) {
      // Per-batch stagger: each touched element's frame/pop/glow chain
      // starts SPAWN_STAGGER_MS after the previous one, so a batch
      // reads as a wave of drawing. The expiry covers the last
      // element's full chain.
      const life = 1400 + mutation.touched.length * SPAWN_STAGGER_MS
      const until = Date.now() + life
      mutation.touched.forEach((id, order) => {
        spawnRef.current.set(id, { until, order })
      })
      bumpAnim((n) => n + 1)
      const t = setTimeout(() => {
        const now = Date.now()
        for (const [id, s] of spawnRef.current) {
          if (s.until <= now) spawnRef.current.delete(id)
        }
        bumpAnim((n) => n + 1)
      }, life + 50)
      return () => clearTimeout(t)
    }
  }, [mutation, path, load])

  const isCurrentRevision = useCallback((revision: number) => loadRevision.current === revision, [])
  return { loaded, loadError, load, isCurrentRevision, spawn: spawnRef.current }
}
