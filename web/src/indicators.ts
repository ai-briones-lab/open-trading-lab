// Chart indicators, computed in the browser from the bars on screen.
import type { Bar } from './api'

export type IndKind = 'ema' | 'sma' | 'cross' | 'macd' | 'rsi' | 'boll' | 'vwap'
/** `a`, `b`, `c` are the periods (meaning per kind, see KINDS); `ma` the average used by a crossover. */
export interface IndSpec { id: string; kind: IndKind; a: number; b: number; c: number; ma: 'ema' | 'sma'; marks: boolean }

export const KINDS: Record<IndKind, { label: string; params: { k: 'a' | 'b' | 'c'; label: string; step?: number }[]; a: number; b: number; c: number; cross?: boolean }> = {
  ema: { label: 'EMA', params: [{ k: 'a', label: 'period' }], a: 9, b: 0, c: 0 },
  sma: { label: 'SMA', params: [{ k: 'a', label: 'period' }], a: 20, b: 0, c: 0 },
  cross: { label: 'MA crossover', params: [{ k: 'a', label: 'fast' }, { k: 'b', label: 'slow' }], a: 9, b: 20, c: 0, cross: true },
  macd: { label: 'MACD', params: [{ k: 'a', label: 'fast' }, { k: 'b', label: 'slow' }, { k: 'c', label: 'signal' }], a: 12, b: 26, c: 9, cross: true },
  rsi: { label: 'RSI', params: [{ k: 'a', label: 'period' }], a: 14, b: 0, c: 0 },
  boll: { label: 'Bollinger', params: [{ k: 'a', label: 'period' }, { k: 'b', label: 'width', step: 0.5 }], a: 20, b: 2, c: 0 },
  vwap: { label: 'VWAP', params: [], a: 0, b: 0, c: 0 },
}

export function newSpec(kind: IndKind): IndSpec {
  const k = KINDS[kind]
  return { id: kind + '-' + Math.random().toString(36).slice(2, 8), kind, a: k.a, b: k.b, c: k.c, ma: 'ema', marks: true }
}

type V = (number | null)[]

export function sma(x: V, n: number): V {
  const out: V = new Array(x.length).fill(null)
  if (n < 1) return out
  let sum = 0, cnt = 0
  for (let i = 0; i < x.length; i++) {
    const v = x[i]
    if (v === null) { sum = 0; cnt = 0; continue }
    sum += v; cnt++
    if (cnt > n) { sum -= x[i - n] as number; cnt = n }
    if (cnt === n) out[i] = sum / n
  }
  return out
}

/** Exponential average, seeded with the simple average of the first `n` values. */
export function ema(x: V, n: number): V {
  const out: V = new Array(x.length).fill(null)
  if (n < 1) return out
  const k = 2 / (n + 1)
  let prev: number | null = null, sum = 0, cnt = 0
  for (let i = 0; i < x.length; i++) {
    const v = x[i]
    if (v === null) continue
    if (prev === null) { sum += v; cnt++; if (cnt === n) { prev = sum / n; out[i] = prev } }
    else { prev = v * k + prev * (1 - k); out[i] = prev }
  }
  return out
}

function rsi(x: V, n: number): V {
  const out: V = new Array(x.length).fill(null)
  let up = 0, dn = 0, cnt = 0, prev: number | null = null
  for (let i = 0; i < x.length; i++) {
    const v = x[i]
    if (v === null) continue
    if (prev !== null) {
      const d = v - prev, g = Math.max(d, 0), l = Math.max(-d, 0)
      if (cnt < n) { up += g / n; dn += l / n; cnt++ } else { up = (up * (n - 1) + g) / n; dn = (dn * (n - 1) + l) / n }
      if (cnt === n) out[i] = dn === 0 ? 100 : 100 - 100 / (1 + up / dn)
    }
    prev = v
  }
  return out
}

function stdev(x: V, mean: V, n: number): V {
  return x.map((_, i) => {
    const m = mean[i]
    if (m === null) return null
    let s = 0
    for (let j = i - n + 1; j <= i; j++) s += ((x[j] as number) - m) ** 2
    return Math.sqrt(s / n)
  })
}

const NY_DAY = new Intl.DateTimeFormat('en-CA', { timeZone: 'America/New_York' })
/** Volume-weighted average price since the first bar of each New York day. */
function sessionVwap(bars: Bar[]): V {
  let day = '', pv = 0, vol = 0
  return bars.map(b => {
    const d = NY_DAY.format(new Date(b.t * 1000))
    if (d !== day) { day = d; pv = 0; vol = 0 }
    pv += (b.vw ?? (b.h + b.l + b.c) / 3) * b.v; vol += b.v
    return vol > 0 ? pv / vol : null
  })
}

/** Bars where `a` moves from at-or-below `b` to above it (up) or the reverse (down). */
function crossings(a: V, b: V): { i: number; up: boolean }[] {
  const out: { i: number; up: boolean }[] = []
  for (let i = 1; i < a.length; i++) {
    const a0 = a[i - 1], b0 = b[i - 1], a1 = a[i], b1 = b[i]
    if (a0 === null || b0 === null || a1 === null || b1 === null) continue
    if (a0 <= b0 && a1 > b1) out.push({ i, up: true })
    else if (a0 >= b0 && a1 < b1) out.push({ i, up: false })
  }
  return out
}

export interface IndLine { title: string; values: V; color: number; kind?: 'line' | 'hist'; dashed?: boolean }
export interface IndResult {
  spec: IndSpec
  label: string
  /** Lines on the price scale. */
  price: IndLine[]
  /** Lines in a pane of their own below the price (MACD, RSI). */
  pane: IndLine[]
  levels: number[]
  marks: { i: number; up: boolean; dot: boolean }[]
}

export function label(s: IndSpec): string {
  switch (s.kind) {
    case 'ema': return `EMA ${s.a}`
    case 'sma': return `SMA ${s.a}`
    case 'cross': return `${s.ma.toUpperCase()} ${s.a}/${s.b}`
    case 'macd': return `MACD ${s.a},${s.b},${s.c}`
    case 'rsi': return `RSI ${s.a}`
    case 'boll': return `Boll ${s.a},${s.b}`
    case 'vwap': return 'VWAP'
  }
}

/** `color` is the first palette index this indicator may use; it takes as many as it has lines. */
export function compute(s: IndSpec, bars: Bar[], daily: boolean, color: number): IndResult {
  const close: V = bars.map(b => b.c)
  const r: IndResult = { spec: s, label: label(s), price: [], pane: [], levels: [], marks: [] }
  const n = (v: number) => Math.max(1, Math.round(v) || 1)
  switch (s.kind) {
    case 'ema': r.price.push({ title: r.label, values: ema(close, n(s.a)), color }); break
    case 'sma': r.price.push({ title: r.label, values: sma(close, n(s.a)), color }); break
    case 'vwap': if (!daily) r.price.push({ title: 'VWAP', values: sessionVwap(bars), color }); break
    case 'cross': {
      const f = s.ma === 'sma' ? sma : ema
      const fast = f(close, n(s.a)), slow = f(close, n(s.b))
      r.price.push({ title: `${s.ma.toUpperCase()} ${s.a}`, values: fast, color }, { title: `${s.ma.toUpperCase()} ${s.b}`, values: slow, color: color + 1 })
      if (s.marks) r.marks = crossings(fast, slow).map(c => ({ ...c, dot: false }))
      break
    }
    case 'macd': {
      const fast = ema(close, n(s.a)), slow = ema(close, n(s.b))
      const macd: V = fast.map((v, i) => (v === null || slow[i] === null ? null : v - (slow[i] as number)))
      const signal = ema(macd, n(s.c))
      const hist: V = macd.map((v, i) => (v === null || signal[i] === null ? null : v - (signal[i] as number)))
      r.pane.push({ title: 'hist', values: hist, color, kind: 'hist' }, { title: r.label, values: macd, color }, { title: 'signal', values: signal, color: color + 1 })
      if (s.marks) r.marks = crossings(macd, signal).map(c => ({ ...c, dot: true }))
      break
    }
    case 'rsi': r.pane.push({ title: r.label, values: rsi(close, n(s.a)), color }); r.levels = [30, 70]; break
    case 'boll': {
      const p = n(s.a), mid = sma(close, p), sd = stdev(close, mid, p)
      const band = (k: number): V => mid.map((m, i) => (m === null ? null : m + k * (sd[i] as number)))
      r.price.push({ title: r.label, values: mid, color }, { title: 'upper', values: band(s.b), color, dashed: true }, { title: 'lower', values: band(-s.b), color, dashed: true })
      break
    }
  }
  return r
}

/** Palette slots each kind takes, so colours stay stable as indicators are added. */
export const colorSlots = (s: IndSpec): number => (s.kind === 'cross' || s.kind === 'macd' ? 2 : 1)
