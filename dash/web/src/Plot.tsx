// The candles of one stock. Dragging loads more on either side; zooming out makes the candles wider, zooming in finer.
import { useEffect, useRef, useState } from 'react'
import {
  CandlestickSeries, ColorType, CrosshairMode, HistogramSeries, LineStyle, PriceScaleMode, TickMarkType, createChart, createSeriesMarkers,
  type IChartApi, type ISeriesApi, type SeriesMarker, type Time, type UTCTimestamp,
} from 'lightweight-charts'
import { get, type Candles, type Split, type Trade, type Width } from './api'
import * as f from './format'
import { endTouches, pinch } from './touch'

export const WIDTHS: [Width, string][] = [['1Min', '1 minute'], ['5Min', '5 minutes'], ['15Min', '15 minutes'], ['1H', '1 hour'], ['1D', '1 day'], ['1W', '1 week'], ['1M', '1 month']]
const DAY = 86400
/** Candles in a calendar day, on average: five sessions in seven days. */
export const A_DAY: Record<Width, number> = { '1Min': 279, '5Min': 56, '15Min': 18.6, '1H': 5, '1D': 0.69, '1W': 1 / 7, '1M': 1 / 30.4 }
/** The narrowest and widest a candle gets before others take its place, in pixels. */
const NARROW = 1.4, BROAD = 34
const PART = 1500, BACK = 4000

/** What to show: a trade with room around it, the last days, everything, one stretch of time, or one moment. */
export type Span = { kind: 'trade' } | { kind: 'last'; days: number } | { kind: 'all' } | { kind: 'time'; from: number; to: number } | { kind: 'around'; t: number }

/** Pixels of a candle when a moment is looked at closely. */
export const CLOSE = 5

/** The finest candles of which the span fills the screen. */
export function fitting(days: number, pixels: number): Width {
  return WIDTHS.find(([w]) => days * A_DAY[w] * 3 <= pixels)?.[0] ?? '1M'
}

/** A price of time `t`, in the shares of time `asof`. */
function inShares(price: number, t: number, asof: number, splits: Split[]): number {
  let x = price
  for (const s of splits) {
    if (t < s.t && s.t <= asof) x /= s.ratio
    else if (asof < s.t && s.t <= t) x *= s.ratio
  }
  return x
}

const ny = (o: Intl.DateTimeFormatOptions) => { const x = new Intl.DateTimeFormat('en-GB', { ...o, timeZone: 'America/New_York', hour12: false }); return (t: Time) => x.format(Number(t) * 1000) }
const YEAR = ny({ year: 'numeric' }), MONTH = ny({ month: 'short' }), DATE = ny({ day: 'numeric', month: 'short' }), CLOCK = ny({ hour: '2-digit', minute: '2-digit' })
const FULL_DAY = ny({ weekday: 'short', day: 'numeric', month: 'short', year: 'numeric' }), FULL = ny({ day: 'numeric', month: 'short', year: 'numeric', hour: '2-digit', minute: '2-digit' })
const mark = (t: Time, k: TickMarkType) => k === TickMarkType.Year ? YEAR(t) : k === TickMarkType.Month ? MONTH(t) : k === TickMarkType.DayOfMonth ? DATE(t) : CLOCK(t)

const join = (a: Candles, b: Candles, end: boolean): Candles =>
  ({ t: [...a.t, ...b.t], o: [...a.o, ...b.o], h: [...a.h, ...b.h], l: [...a.l, ...b.l], c: [...a.c, ...b.c], v: [...a.v, ...b.v], splits: a.splits, end })

/** The candle a time falls into. */
function candleAt(t: number[], x: number): number {
  let lo = 0, hi = t.length
  while (lo < hi) { const m = (lo + hi) >> 1; if (t[m] <= x) lo = m + 1; else hi = m }
  return lo - 1
}

/** The time at a place between or beside the candles. */
function timeAt(t: number[], i: number): number {
  const n = t.length, each = n > 1 ? (t[n - 1] - t[0]) / (n - 1) : DAY
  if (i < 0) return t[0] + i * each
  return i > n - 1 ? t[n - 1] + (i - n + 1) * each : t[Math.round(i)]
}

interface Asked { symbol: string; source?: string; width: Width; span: Span; ext: boolean; log: boolean; trade: Trade | null; trades: Trade[] }
/** The time on the screen, and whether a hand moved it there. */
export interface Seen { current: { from: number; to: number } | null; moved: boolean }
interface Told {
  /** The candles may change with the zoom; never when a size was chosen by hand. */
  auto: boolean
  look: (width: Width, span: Span) => void
  /** The time on the screen, for whoever changes the candles. */
  seen: Seen
}

export function Plot({ symbol, source, width, span, ext, log, trade, trades, auto, look, seen }: Asked & Told) {
  const box = useRef<HTMLDivElement>(null)
  const parts = useRef<{ chart: IChartApi; candles: ISeriesApi<'Candlestick'>; volume: ISeriesApi<'Histogram'>; marks: ReturnType<typeof createSeriesMarkers<Time>> } | null>(null)
  const held = useRef<{ x: Candles; more: boolean; later: boolean } | null>(null)
  const [state, setState] = useState<{ busy: boolean; error: string | null; n: number }>({ busy: true, error: null, n: 0 })
  const [over, setOver] = useState<number | null>(null)
  const daily = width === '1D' || width === '1W' || width === '1M'
  const asof = trade?.t_in ?? null
  const latest = useRef(look)
  const fingers = useRef(false), rest = useRef(() => { /* set with the candles */ })
  const [edge, setEdge] = useState<number | null>(null)
  latest.current = look
  const follows = useRef(auto)
  follows.current = auto

  // the chart itself, once
  useEffect(() => {
    const css = getComputedStyle(document.documentElement), c = (n: string) => css.getPropertyValue(n).trim()
    const chart = createChart(box.current!, {
      autoSize: true,
      layout: { background: { type: ColorType.Solid, color: c('--card') }, textColor: c('--soft'), fontSize: 11, attributionLogo: false },
      grid: { vertLines: { visible: false }, horzLines: { color: c('--grid') } },
      rightPriceScale: { borderVisible: false, scaleMargins: { top: 0.08, bottom: 0.22 } },
      timeScale: { borderColor: c('--line'), timeVisible: true, secondsVisible: false, rightOffset: 4, tickMarkFormatter: mark, minBarSpacing: 0.1 },
      crosshair: { mode: CrosshairMode.Normal },
      handleScale: { pinch: false },
    })
    // a rising candle is hollow, a falling one filled: readable without the colours
    const candles = chart.addSeries(CandlestickSeries, { upColor: c('--card'), downColor: c('--down'), borderUpColor: c('--up'), borderDownColor: c('--down'), wickUpColor: c('--up'), wickDownColor: c('--down'), lastValueVisible: false, priceLineVisible: false })
    const volume = chart.addSeries(HistogramSeries, { priceScaleId: 'volume', color: c('--volume'), priceFormat: { type: 'volume' }, lastValueVisible: false, priceLineVisible: false })
    chart.priceScale('volume').applyOptions({ scaleMargins: { top: 0.86, bottom: 0 } })
    parts.current = { chart, candles, volume, marks: createSeriesMarkers<Time>(candles, []) }
    const free = endTouches(box.current!), still = pinch(box.current!, chart, on => { fingers.current = on; if (!on) rest.current() })
    return () => { free(); still(); parts.current = null; chart.remove() }
  }, [])

  useEffect(() => { parts.current?.chart.priceScale('right').applyOptions({ mode: log ? PriceScaleMode.Logarithmic : PriceScaleMode.Normal }) }, [log])

  // its candles: the span asked for, then more on either side as it is dragged there
  useEffect(() => {
    const p = parts.current!
    const stop = new AbortController()
    const ask = (q: { until?: number; from?: number; n?: number }) => get<Candles>('candles', { symbol, source, tf: width, ext: ext ? 1 : 0, asof, n: PART, ...q }, stop.signal)
    let busy = false, over = false, settle = 0, touched = false, began = 0
    const each = () => { const r = p.chart.timeScale().getVisibleLogicalRange(); return r ? p.chart.timeScale().width() / (r.to - r.from) : 0 }
    held.current = null
    setOver(null)
    setEdge(null)
    /** The library shows a range at its next picture, so what it says before that is still the old one. */
    const place = (from: number, to: number) => { p.chart.timeScale().setVisibleLogicalRange({ from, to }); began = p.chart.timeScale().width() / (to - from) }
    const show = (x: Candles) => {
      const last = x.c[x.c.length - 1] ?? 1, digits = last < 1 ? 4 : 2
      p.candles.applyOptions({ priceFormat: { type: 'custom', minMove: 10 ** -digits, formatter: (v: number) => v < 0 ? '' : v.toFixed(digits) } })
      p.candles.setData(x.t.map((t, i) => ({ time: t as UTCTimestamp, open: x.o[i], high: x.h[i], low: x.l[i], close: x.c[i] })))
      p.volume.setData(x.t.map((t, i) => ({ time: t as UTCTimestamp, value: x.v[i] })))
    }
    /** From and to in time; a side left open is where the prices begin or end. */
    const bounds = (): [number | null, number | null] => {
      if (span.kind === 'time') return [span.from, span.to]
      if (span.kind === 'trade' && trade) {
        const end = trade.t_out ?? Date.now() / 1000, room = Math.max((end - trade.t_in) * 0.4, 25 / A_DAY[width] * DAY)
        return [trade.t_in - room, end + room]
      }
      return [span.kind === 'all' ? 0 : null, null]
    }
    const first = async () => {
      setState({ busy: true, error: null, n: 0 })
      if (span.kind === 'around') {
        const at = Math.ceil(span.t) + 1, [a, b] = await Promise.all([ask({ until: at }), ask({ from: at })])
        if (over) return
        const x = join(a, b, a.end), i = a.t.length, half = p.chart.timeScale().width() / CLOSE / 2
        show(x)
        held.current = { x, more: !a.end, later: !b.end }
        if (x.t.length) place(i - half, i + half)
        setState({ busy: false, error: null, n: x.t.length })
        return
      }
      let [from, to] = bounds()
      let x = await ask({ until: to === null ? undefined : Math.ceil(to) })
      if (span.kind === 'last' && x.t.length) from = x.t[x.t.length - 1] - span.days * DAY
      while (from !== null && !x.end && x.t.length && x.t[0] > from && x.t.length < 14000) { const y = await ask({ until: x.t[0], n: BACK }); x = join(y, x, y.end) }
      if (over) return
      show(x)
      held.current = { x, more: !x.end, later: to !== null }
      if (x.t.length) {
        const n = x.t.length, start = from === null ? 0 : Math.max(candleAt(x.t, from), -0.5)
        place(start, to === null ? n + (n - start) * 0.03 : Math.max(candleAt(x.t, to), start + 1))
      }
      setState({ busy: false, error: null, n: x.t.length })
    }
    const failed = (e: Error) => { if (!stop.signal.aborted) setState(s => ({ ...s, busy: false, error: e.message })) }
    first().catch(failed)
    const extend = async () => {
      const h = held.current, r = p.chart.timeScale().getVisibleLogicalRange()
      if (!h || !r || busy || fingers.current || !h.x.t.length) return
      const n = h.x.t.length, left = r.from < 200 && h.more, onRight = !left && r.to > n - 50 && h.later
      if (!left && !onRight) return
      busy = true
      try {
        const y = await ask(left ? { until: h.x.t[0], n: BACK } : { from: h.x.t[n - 1] + 1 })
        if (over) return
        const x = left ? join(y, h.x, false) : join(h.x, y, false)
        held.current = { x, more: left ? !y.end : h.more, later: left ? h.later : !y.end }
        if (y.t.length) {
          // what is seen stays where it is, also when it was dragged on meanwhile
          const seen = p.chart.timeScale().getVisibleLogicalRange()
          show(x)
          if (seen) p.chart.timeScale().setVisibleLogicalRange(left ? { from: seen.from + y.t.length, to: seen.to + y.t.length } : seen)
          setState(s => ({ ...s, n: x.t.length }))
        }
      } catch (e) { failed(e as Error) } finally { busy = false }
    }
    /** Once the fingers rest: other candles when these are too narrow or too broad. */
    const refit = () => {
      const h = held.current, r = p.chart.timeScale().getVisibleLogicalRange()
      if (over || !h || !r || fingers.current || !h.x.t.length) return
      setEdge(Math.min(h.x.t.length - 1, Math.max(0, Math.floor(r.to))))
      if (!touched) return
      const i = WIDTHS.findIndex(w => w[0] === width), wide = each()
      // zoomed out past everything there is: back to all of it
      if (!h.more && !h.later && r.to - r.from > Math.max(12, h.x.t.length * 1.3)) { latest.current(width, { kind: 'all' }); return }
      // only a zoom changes the candles, not a drag, and never those chosen by hand
      if (!follows.current || Math.abs(wide / began - 1) < 0.1 || (wide >= NARROW && wide <= BROAD)) return
      const from = h.more ? timeAt(h.x.t, r.from) : Math.max(h.x.t[0], timeAt(h.x.t, r.from)), to = Math.min(Date.now() / 1000, timeAt(h.x.t, r.to))
      const best = WIDTHS.findIndex(w => w[0] === fitting((to - from) / DAY, p.chart.timeScale().width()))
      const next = WIDTHS[wide < NARROW ? Math.max(best, i + 1) : Math.min(best, i - 1)]
      if (next) latest.current(next[0], { kind: 'time', from, to })
    }
    const onRange = () => {
      const h = held.current, r = p.chart.timeScale().getVisibleLogicalRange()
      if (h?.x.t.length && r) seen.current = { from: timeAt(h.x.t, r.from), to: timeAt(h.x.t, r.to) }
      seen.moved ||= touched
      void extend()
      window.clearTimeout(settle)
      settle = window.setTimeout(refit, 220)
    }
    rest.current = onRange
    const el = box.current!, touch = () => { touched = true }
    el.addEventListener('wheel', touch, { passive: true }); el.addEventListener('pointerdown', touch); el.addEventListener('touchstart', touch, { passive: true })
    p.chart.timeScale().subscribeVisibleLogicalRangeChange(onRange)
    return () => {
      over = true; stop.abort(); window.clearTimeout(settle)
      el.removeEventListener('wheel', touch); el.removeEventListener('pointerdown', touch); el.removeEventListener('touchstart', touch)
      if (parts.current) p.chart.timeScale().unsubscribeVisibleLogicalRangeChange(onRange)
    }
    // a trade is known by its time and stock
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [symbol, source, width, span, ext, asof, trade?.t_out])

  useEffect(() => {
    const p = parts.current!
    p.chart.applyOptions({ localization: { timeFormatter: daily ? FULL_DAY : FULL } })
    const h = (e: { time?: Time }) => setOver(e.time === undefined || !held.current ? null : candleAt(held.current.x.t, Number(e.time)))
    p.chart.subscribeCrosshairMove(h)
    return () => { if (parts.current) p.chart.unsubscribeCrosshairMove(h) }
  }, [daily])

  // purchases and sales
  useEffect(() => {
    const p = parts.current, x = held.current?.x
    if (!p) return
    const css = getComputedStyle(document.documentElement), buy = css.getPropertyValue('--buy').trim(), sell = css.getPropertyValue('--sell').trim()
    const marks: SeriesMarker<Time>[] = [], lines: ReturnType<typeof p.candles.createPriceLine>[] = []
    const many = new Map<number, number>(), texts = new Map<number, string>()
    const at = asof ?? Date.now() / 1000
    for (const t of x?.t.length ? trades : []) {
      const ends = [{ t: t.t_in, px: t.px_in, buys: t.side === 'long' }, ...(t.t_out === null ? [] : [{ t: t.t_out, px: t.px_out, buys: t.side === 'short' }])]
      for (const e of ends) {
        const i = candleAt(x!.t, e.t)
        if (i < 0 || (i === x!.t.length - 1 && (held.current?.later || e.t > x!.t[i] + 5 * DAY + DAY / A_DAY[width])) || e.px === null) continue
        const px = inShares(e.px, e.t, at, x!.splits)
        const key = e.buys ? i : -i - 1
        many.set(key, (many.get(key) ?? 0) + 1)
        if (trade) {
          texts.set(key, `${e.buys ? 'bought' : 'sold'} ${f.price(px)}`)
          lines.push(p.candles.createPriceLine({ price: px, color: e.buys ? buy : sell, lineWidth: 1, lineStyle: LineStyle.Dashed, axisLabelVisible: true, title: '' }))
        }
      }
    }
    // one arrow a candle and side, with how many trades it stands for
    for (const [key, n] of many) {
      const buys = key >= 0, i = buys ? key : -key - 1
      marks.push({ time: x!.t[i] as UTCTimestamp, position: buys ? 'belowBar' : 'aboveBar', shape: buys ? 'arrowUp' : 'arrowDown', color: buys ? buy : sell, text: texts.get(key) ?? (n > 1 ? String(n) : '') })
    }
    marks.sort((a, b) => Number(a.time) - Number(b.time))
    p.marks.setMarkers(marks)
    return () => { if (parts.current) for (const l of lines) p.candles.removePriceLine(l) }
  }, [trades, trade, asof, state.n, width])

  const x = held.current?.x, j = over ?? edge ?? (x ? x.t.length - 1 : -1)
  return <div className="plot">
    <div className="legend">{state.error ? <span className="error">{state.error}</span> : x && j >= 0 && x.t[j] !== undefined
      ? <><b>{(daily ? FULL_DAY : FULL)(x.t[j] as UTCTimestamp)}</b><span>Open <b>{f.price(x.o[j])}</b></span><span>High <b>{f.price(x.h[j])}</b></span><span>Low <b>{f.price(x.l[j])}</b></span><span>Close <b>{f.price(x.c[j])}</b></span><span>Volume <b>{f.big(x.v[j])}</b></span></>
      : state.busy ? 'Loading' : 'No prices of this stock here.'}</div>
    <div ref={box} className="canvas" />
  </div>
}
