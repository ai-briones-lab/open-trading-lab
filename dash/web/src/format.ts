const NY = 'America/New_York'
const at = (o: Intl.DateTimeFormatOptions) => new Intl.DateTimeFormat('en-GB', { ...o, timeZone: NY, hour12: false })
const DAY = at({ day: 'numeric', month: 'short', year: 'numeric' }), TIME = at({ hour: '2-digit', minute: '2-digit' })
const SHORT = at({ day: 'numeric', month: 'short', hour: '2-digit', minute: '2-digit' })

export const DASH = '–'
export const day = (t: number) => DAY.format(t * 1000)
export const time = (t: number) => TIME.format(t * 1000)
export const dayTime = (t: number) => SHORT.format(t * 1000)
export const usd = (v: number | null, digits = 2) => v === null ? DASH : `${v < 0 ? '-' : ''}$${Math.abs(v).toLocaleString('en-US', { minimumFractionDigits: digits, maximumFractionDigits: digits })}`
export const gainUsd = (v: number | null, digits = 2) => v === null ? DASH : (v > 0 ? '+' : '') + usd(v, digits)
/** A share, as percent. */
export const pct = (v: number | null, digits = 2) => v === null ? DASH : `${v > 0 ? '+' : ''}${(v * 100).toFixed(digits)}%`
export const price = (v: number | null) => v === null ? DASH : v.toLocaleString('en-US', { minimumFractionDigits: 2, maximumFractionDigits: Math.abs(v) < 1 ? 4 : 2 })
export const count = (v: number) => v.toLocaleString('en-US')
export const tone = (v: number | null) => v === null || v === 0 ? '' : v > 0 ? 'up' : 'down'
export const big = (v: number) => v >= 1e9 ? `${(v / 1e9).toFixed(1)}B` : v >= 1e6 ? `${(v / 1e6).toFixed(1)}M` : v >= 1e3 ? `${(v / 1e3).toFixed(0)}k` : v.toFixed(0)
