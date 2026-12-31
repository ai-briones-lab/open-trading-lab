// What the server answers (dash/src): names and shapes are those of its types.
import { useEffect, useRef, useState } from 'react'

export type Side = 'long' | 'short'
export interface Source { id: string; title: string; study: string; old: boolean; note: string; trades: number; first: string | null; last: string | null }
export interface Stats {
  trades: number; open: number; won: number | null; mean: number | null; median: number | null; without_best: number | null; t: number | null; usd: number | null
}
export interface Trade {
  source: string; symbol: string; sid: string; side: Side; t_in: number; t_out: number | null; px_in: number | null; px_out: number | null; gain: number | null
  usd: number | null; how: string
}
export interface Explored { total: number; stats: Stats; months: { month: string; trades: number; mean: number | null }[]; curve: [number, number | null][]; trades: Trade[]; sources: { id: string; stats: Stats }[] }
export type Width = '1Min' | '5Min' | '15Min' | '1H' | '1D' | '1W' | '1M'
export interface Split { t: number; ratio: number }
export interface Candles { t: number[]; o: number[]; h: number[]; l: number[]; c: number[]; v: number[]; splits: Split[]; end: boolean }
export interface Stock { symbol: string; name: string | null; first: string | null; last: string | null }
export interface Strategy { path: string; title: string; backtests: string[]; about: string }
export interface ReportEntry { path: string; title: string; result: boolean; changed: number }
export interface ReportText { path: string; text: string; changed: number }

export interface Holding { symbol: string; shares: number; paid: number | null; last: number | null; gain: number | null }
export interface LiveBook {
  id: string; shadow: boolean; paused: string | null; worth: number; today: number; all: number; trips: number; holds: Holding[]
  orders: { symbol: string; buys: boolean; shares: number; filled: number }[]
}
export interface LiveNow {
  account: string | null; worth: number | null; cash: number | null; minute: number | null; commands: boolean; books: LiveBook[]
  trips: { book: string; symbol: string; long: boolean; shares: number; t_in: number; t_out: number; usd: number | null }[]
  alerts: { t: number; book: string | null; text: string }[]
}
export type What = 'pause' | 'resume' | 'sell'

export type Query = Record<string, string | number | null | undefined>

export async function get<T>(path: string, q: Query = {}, signal?: AbortSignal): Promise<T> {
  const p = new URLSearchParams()
  for (const [k, v] of Object.entries(q)) if (v !== null && v !== undefined && v !== '') p.set(k, String(v))
  const res = await fetch(`api/${path}${p.size ? `?${p}` : ''}`, { signal })
  return read<T>(res)
}

/** A command to the trader, for one book or all. The header tells the server that it comes from this page. */
export async function command(what: What, book: string | null): Promise<void> {
  await read<null>(await fetch('api/command', { method: 'POST', headers: { 'Content-Type': 'application/json', 'x-trading-lab': '1' }, body: JSON.stringify({ what, book }) }))
}

async function read<T>(res: Response): Promise<T> {
  if (!res.ok) {
    const j = await res.json().catch(() => null) as { detail?: string } | null
    throw new Error(j?.detail ?? `${res.status} ${res.statusText}`)
  }
  return res.json() as Promise<T>
}

/** The last answers: a page one comes back to is there at once, and asks again behind that. */
const answers = new Map<string, unknown>()
const ANSWERS = 120
function remember(key: string, data: unknown): void {
  answers.delete(key)
  answers.set(key, data)
  if (answers.size > ANSWERS) answers.delete(answers.keys().next().value!)
}

/** Loads again when the question changes; keeps the last answer on the page meanwhile. `every`: also again after so many seconds; `again`: also when it changes. */
export function useGet<T>(path: string | null, q: Query = {}, every = 0, again = 0): { data: T | null; error: string | null; busy: boolean } {
  const key = JSON.stringify([path, q])
  const [s, set] = useState<{ data: T | null; error: string | null; busy: boolean }>(() => ({ data: (answers.get(key) as T | undefined) ?? null, error: null, busy: true }))
  const asked = useRef(key)
  asked.current = key
  useEffect(() => {
    if (path === null) return
    const stop = new AbortController()
    const load = () => get<T>(path, q, stop.signal).then(
      data => { remember(key, data); set({ data, error: null, busy: false }) },
      (e: Error) => { if (!stop.signal.aborted) set(o => ({ ...o, error: e.message, busy: false })) })
    set(o => ({ ...o, busy: true }))
    void load()
    const h = every ? window.setInterval(() => { if (!document.hidden) void load() }, every * 1000) : 0
    return () => { stop.abort(); window.clearInterval(h) }
    // the question is its text
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [key, every, again])
  return s
}
