// Number and time formatting. Times are shown in New York time, with the date when not today.

const NY = 'America/New_York'
type N = number | null | undefined
const ok = (x: N): x is number => typeof x === 'number' && Number.isFinite(x)

const money2 = new Intl.NumberFormat('en-US', { minimumFractionDigits: 2, maximumFractionDigits: 2 })
const money0 = new Intl.NumberFormat('en-US', { maximumFractionDigits: 0 })
const num = new Intl.NumberFormat('en-US', { maximumFractionDigits: 4 })
const int = new Intl.NumberFormat('en-US', { maximumFractionDigits: 0 })

export const DASH = '–'

export function money(x: N, digits: 0 | 2 = 2): string {
  if (!ok(x)) return DASH
  const s = (digits === 0 ? money0 : money2).format(Math.abs(x))
  return (x < 0 ? '-$' : '$') + s
}
export function pnl(x: N, digits: 0 | 2 = 2): string {
  if (!ok(x)) return DASH
  const s = (digits === 0 ? money0 : money2).format(Math.abs(x))
  return (x > 0 ? '+$' : x < 0 ? '-$' : '$') + s
}
export function pct(x: N, digits = 2, signed = true): string {
  if (!ok(x)) return DASH
  return (signed && x > 0 ? '+' : '') + x.toFixed(digits) + '%'
}
/** Fraction (0.55) to percent text. */
export function frac(x: N, digits = 1): string { return ok(x) ? (x * 100).toFixed(digits) + '%' : DASH }
export function bps(x: N, digits = 1): string { return ok(x) ? (x > 0 ? '+' : '') + x.toFixed(digits) + ' bp' : DASH }
export function price(x: N): string { return ok(x) ? (Math.abs(x) >= 1000 ? money2.format(x) : x.toFixed(Math.abs(x) < 1 ? 4 : 2)) : DASH }
export function qty(x: N): string { return ok(x) ? num.format(x) : DASH }
export function count(x: N): string { return ok(x) ? int.format(x) : DASH }
export function plain(x: N): string { return ok(x) ? num.format(x) : DASH }
export function signClass(x: N): string { return !ok(x) || x === 0 ? '' : x > 0 ? 'pos' : 'neg' }
export function sideClass(side: string | null | undefined): string {
  const s = (side ?? '').toLowerCase()
  return s === 'buy' || s === 'long' ? 'pos' : s === 'sell' || s === 'short' ? 'neg' : ''
}

const dayFmt = new Intl.DateTimeFormat('en-CA', { timeZone: NY, year: 'numeric', month: '2-digit', day: '2-digit' })
const timeFmt = new Intl.DateTimeFormat('en-GB', { timeZone: NY, hour: '2-digit', minute: '2-digit', second: '2-digit', hour12: false })
const hmFmt = new Intl.DateTimeFormat('en-GB', { timeZone: NY, hour: '2-digit', minute: '2-digit', hour12: false })
const mdFmt = new Intl.DateTimeFormat('en-US', { timeZone: NY, month: 'short', day: 'numeric' })

export function parseTs(ts: string | number | null | undefined): Date | null {
  if (ts === null || ts === undefined || ts === '') return null
  const d = typeof ts === 'number' ? new Date(ts * 1000) : new Date(ts)
  return Number.isNaN(d.getTime()) ? null : d
}
export const nyDate = (d: Date): string => dayFmt.format(d)

/** "14:31:05" today, "2026-12-07 14:31" otherwise (New York). */
export function time(ts: string | number | null | undefined, now: Date = new Date()): string {
  const d = parseTs(ts)
  if (!d) return DASH
  return nyDate(d) === nyDate(now) ? timeFmt.format(d) : `${nyDate(d)} ${hmFmt.format(d)}`
}
export function dateTime(ts: string | number | null | undefined): string {
  const d = parseTs(ts)
  return d ? `${nyDate(d)} ${timeFmt.format(d)}` : DASH
}
export function clock(ts: string | number | null | undefined): string { const d = parseTs(ts); return d ? timeFmt.format(d) : DASH }
export function hm(d: Date): string { return hmFmt.format(d) }
export function monthDay(d: Date): string { return mdFmt.format(d) }

export function age(seconds: N): string {
  if (!ok(seconds)) return DASH
  const s = Math.max(0, Math.round(seconds))
  if (s < 90) return `${s}s`
  if (s < 5400) return `${Math.round(s / 60)}m`
  if (s < 172800) return `${(s / 3600).toFixed(1)}h`
  return `${Math.round(s / 86400)}d`
}

export function isNumberType(t: string): boolean {
  return /int|float|double|decimal|numeric|real|money|number|bigint|hugeint/i.test(t)
}
