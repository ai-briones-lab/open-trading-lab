// The filter lives in the address: the back button returns to it, and the chart steps through the same trades.
import { useCallback, useMemo } from 'react'
import { useSearchParams } from 'react-router-dom'

export const KEYS = ['source', 'old', 'symbol', 'side', 'outcome', 'from', 'to', 'least', 'most', 'cost', 'sort', 'up'] as const
export type Key = typeof KEYS[number]
export type Filter = Partial<Record<Key, string>>

/** `deeper`: a tap that looks into a part of what is shown; the way back leads out of it again. */
export type Change = (c: Filter, deeper?: boolean) => void

export function useFilter(): [Filter, Change] {
  const [params, set] = useSearchParams()
  const filter = useMemo(() => {
    const f: Filter = {}
    for (const k of KEYS) { const v = params.get(k); if (v) f[k] = v }
    return f
  }, [params])
  const change = useCallback<Change>((c, deeper = false) => set(old => {
    const p = new URLSearchParams(old)
    for (const [k, v] of Object.entries(c)) if (v) p.set(k, v); else p.delete(k)
    return p
  }, { replace: !deeper }), [set])
  return [filter, change]
}

export const address = (f: Filter, more: Record<string, string | number> = {}) =>
  new URLSearchParams(Object.entries({ ...f, ...more }).map(([k, v]): [string, string] => [k, String(v)])).toString()
