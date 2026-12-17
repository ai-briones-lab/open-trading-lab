import { createContext, useCallback, useContext, useEffect, useRef, useState, type ReactNode } from 'react'
import { api, setTokenRequired, type Health } from './api'

export type LiveState = 'live' | 'stale' | 'offline'
interface Live { stamp: string | null; now: string | null; state: LiveState; health: Health | null }
const LiveCtx = createContext<Live>({ stamp: null, now: null, state: 'offline', health: null })

/** Polls /api/version every 3 s; pages refetch when `stamp` changes. */
export function LiveProvider({ children }: { children: ReactNode }) {
  const [live, setLive] = useState<Live>({ stamp: null, now: null, state: 'stale', health: null })
  const fails = useRef(0)
  useEffect(() => {
    let alive = true
    api.health().then(h => { if (alive) { setTokenRequired(h.token_required); setLive(l => ({ ...l, health: h })) } }).catch(() => {})
    const tick = async () => {
      try {
        const v = await api.version()
        fails.current = 0
        if (alive) setLive(l => ({ ...l, stamp: v.stamp, now: v.now, state: 'live' }))
      } catch {
        fails.current += 1
        if (alive) setLive(l => ({ ...l, state: fails.current >= 3 ? 'offline' : 'stale' }))
      }
    }
    tick()
    const id = window.setInterval(tick, 3000)
    return () => { alive = false; window.clearInterval(id) }
  }, [])
  return <LiveCtx.Provider value={live}>{children}</LiveCtx.Provider>
}
export const useLive = (): Live => useContext(LiveCtx)

export interface Loaded<T> { data: T | null; error: string | null; loading: boolean; reload: () => void }

/**
 * Loads data with `fn`; reloads when `deps` change, and quietly (keeping the old data) when the
 * server's stamp changes, if `live` is true.
 */
export function useApi<T>(fn: () => Promise<T>, deps: unknown[], live = true): Loaded<T> {
  const { stamp } = useLive()
  const [data, setData] = useState<T | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [loading, setLoading] = useState(true)
  const [nonce, setNonce] = useState(0)
  const seq = useRef(0)
  const fnRef = useRef(fn)
  fnRef.current = fn
  const key = JSON.stringify(deps)
  const lastKey = useRef<string | null>(null)

  useEffect(() => {
    const my = ++seq.current
    const fresh = lastKey.current !== key
    lastKey.current = key
    if (fresh) { setLoading(true); setData(null) }
    fnRef.current()
      .then(d => { if (my === seq.current) { setData(d); setError(null) } })
      .catch((e: unknown) => { if (my === seq.current) setError(e instanceof Error ? e.message : String(e)) })
      .finally(() => { if (my === seq.current) setLoading(false) })
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [key, nonce, live ? stamp : null])

  const reload = useCallback(() => setNonce(n => n + 1), [])
  return { data, error, loading, reload }
}

export function useLocalStorage<T>(key: string, initial: T): [T, (v: T) => void] {
  const [v, setV] = useState<T>(() => {
    try { const s = localStorage.getItem(key); return s === null ? initial : (JSON.parse(s) as T) } catch { return initial }
  })
  const set = useCallback((nv: T) => { setV(nv); try { localStorage.setItem(key, JSON.stringify(nv)) } catch { /* full */ } }, [key])
  return [v, set]
}

export type Theme = 'dark' | 'light'
const ThemeCtx = createContext<{ theme: Theme; toggle: () => void }>({ theme: 'dark', toggle: () => {} })
export function ThemeProvider({ children }: { children: ReactNode }) {
  const [theme, setTheme] = useState<Theme>(() => {
    const forced = new URLSearchParams(window.location.search).get('theme') // ?theme=light, for screenshots
    return (forced ?? localStorage.getItem('tl.theme')) === 'light' ? 'light' : 'dark'
  })
  // The attribute is set before the state changes, so children that read CSS variables see the new theme.
  document.documentElement.dataset.theme = theme
  const toggle = useCallback(() => {
    const next: Theme = document.documentElement.dataset.theme === 'light' ? 'dark' : 'light'
    document.documentElement.dataset.theme = next
    localStorage.setItem('tl.theme', next)
    setTheme(next)
  }, [])
  return <ThemeCtx.Provider value={{ theme, toggle }}>{children}</ThemeCtx.Provider>
}
export const useTheme = () => useContext(ThemeCtx)

/** Reads the CSS variables the charts need, recomputed when the theme changes. */
export function useChartColors() {
  const { theme } = useTheme()
  const [c, setC] = useState(() => readColors())
  useEffect(() => { setC(readColors()) }, [theme])
  return c
}
function readColors() {
  const s = getComputedStyle(document.documentElement)
  const v = (n: string) => s.getPropertyValue(n).trim() || '#888'
  return { bg: v('--bg-1'), text: v('--fg-2'), grid: v('--grid'), border: v('--line'), pos: v('--pos'), neg: v('--neg'), accent: v('--accent'), muted: v('--fg-3'), warn: v('--warn') }
}
export type ChartColors = ReturnType<typeof readColors>
