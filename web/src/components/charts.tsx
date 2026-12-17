import { useEffect, useMemo, useRef, useState, type ReactNode } from 'react'
import {
  CandlestickSeries, ColorType, CrosshairMode, HistogramSeries, LineSeries, LineStyle, AreaSeries, PriceScaleMode, TickMarkType, createChart, createSeriesMarkers,
  type IChartApi, type ISeriesApi, type LogicalRange, type SeriesMarker, type SeriesType, type Time, type UTCTimestamp,
} from 'lightweight-charts'
import type { Bar } from '../api'
import { useChartColors, type ChartColors } from '../hooks'
import { colorSlots, compute, type IndSpec } from '../indicators'

const NY = 'America/New_York'
const fmtCache = new Map<string, Intl.DateTimeFormat>()
function fmt(opts: Intl.DateTimeFormatOptions, tz: string): Intl.DateTimeFormat {
  const k = tz + JSON.stringify(opts)
  let f = fmtCache.get(k)
  if (!f) { f = new Intl.DateTimeFormat('en-GB', { ...opts, timeZone: tz, hour12: false }); fmtCache.set(k, f) }
  return f
}
const toDate = (t: Time): Date => new Date((typeof t === 'number' ? t : 0) * 1000)

/** Intraday times in New York; daily bars (stamped at a UTC midnight) by their UTC date. */
function timeOptions(daily: boolean) {
  const tz = daily ? 'UTC' : NY
  return {
    localization: {
      timeFormatter: (t: Time) => daily
        ? fmt({ year: 'numeric', month: 'short', day: '2-digit', weekday: 'short' }, tz).format(toDate(t))
        : fmt({ year: 'numeric', month: 'short', day: '2-digit', hour: '2-digit', minute: '2-digit' }, tz).format(toDate(t)) + ' NY',
    },
    tickMarkFormatter: (t: Time, type: TickMarkType) => {
      const d = toDate(t)
      switch (type) {
        case TickMarkType.Year: return fmt({ year: 'numeric' }, tz).format(d)
        case TickMarkType.Month: return fmt({ month: 'short' }, tz).format(d)
        case TickMarkType.DayOfMonth: return fmt({ month: 'short', day: 'numeric' }, tz).format(d)
        default: return fmt({ hour: '2-digit', minute: '2-digit' }, tz).format(d)
      }
    },
  }
}

function baseOptions(c: ChartColors, height: number, daily: boolean) {
  const to = timeOptions(daily)
  return {
    height,
    autoSize: false,
    layout: { background: { type: ColorType.Solid, color: c.bg }, textColor: c.text, fontSize: 11, attributionLogo: false, panes: { separatorColor: c.border } },
    grid: { vertLines: { color: c.grid }, horzLines: { color: c.grid } },
    rightPriceScale: { borderColor: c.border },
    timeScale: { borderColor: c.border, timeVisible: !daily, secondsVisible: false, tickMarkFormatter: to.tickMarkFormatter, rightOffset: 4 },
    crosshair: { mode: CrosshairMode.Normal },
    localization: to.localization,
  }
}

/** Creates a chart in a div, resizes it with the div, and rebuilds it when colours or height change. */
export function useChart(height: number, daily: boolean) {
  const box = useRef<HTMLDivElement>(null)
  const chart = useRef<IChartApi | null>(null)
  const colors = useChartColors()
  useEffect(() => {
    const el = box.current
    if (!el) return
    const ch = createChart(el, { ...baseOptions(colors, height, daily), width: el.clientWidth })
    chart.current = ch
    const ro = new ResizeObserver(() => ch.applyOptions({ width: el.clientWidth }))
    ro.observe(el)
    return () => { ro.disconnect(); ch.remove(); chart.current = null }
  }, [colors, height, daily])
  return { box, chart, colors }
}

const PALETTE = ['#5b9dff', '#c084fc', '#f59e0b', '#22d3ee', '#a3a3a3', '#f472b6', '#84cc16']
export const lineColor = (i: number) => PALETTE[i % PALETTE.length]

export interface PriceChartProps {
  bars: Bar[]
  daily?: boolean
  height?: number
  volume?: boolean
  markers?: SeriesMarker<Time>[]
  lines?: Record<string, { t: number; v: number }[]>
  /** Charts keep their zoom across live refreshes while this key stays the same. */
  viewKey: string
  legend?: ReactNode
  /** Indicators computed from the bars: averages on the price, MACD and RSI in panes below. */
  indicators?: IndSpec[]
  /** Horizontal price lines with a label on the scale. */
  levels?: { price: number; title: string }[]
  /** Extra panes below the price: one line each, per bar, with optional levels. */
  panes?: ExtraPane[]
  /** Text for the bar under the crosshair (index into `bars`), shown in the legend. */
  hover?: (i: number) => ReactNode
  /** Show every bar at first instead of the latest session. */
  fit?: boolean
}
export interface PaneLine { title: string; values: (number | null)[]; level?: { price: number; title: string } }
/** A pane below the price: lines on one scale; `volume` draws the volume bars behind them instead of under the price. */
export interface ExtraPane { lines: PaneLine[]; log?: boolean; volume?: boolean }
const NO_PANES: ExtraPane[] = []
const PANE_COLORS = ['#f59e0b', '#c084fc', '#22d3ee']
const NO_IND: IndSpec[] = []
const NO_LEVELS: { price: number; title: string }[] = []

const NY_DAY = new Intl.DateTimeFormat('en-CA', { timeZone: 'America/New_York' })
const nyDay = (t: number) => NY_DAY.format(new Date(t * 1000))

/** Keys of `decision.inputs` that are settings or repeat the candles: not drawn. */
const HIDDEN_LINES = new Set(['price', 'step', 'dist_bp', 'sigma'])
export function visibleLines(lines: Record<string, { t: number; v: number }[]> | undefined) {
  return Object.fromEntries(Object.entries(lines ?? {}).filter(([k]) => !HIDDEN_LINES.has(k)))
}

/** Candles + optional volume + strategy lines (near price: same scale; otherwise a lower pane) + markers. */
export function PriceChart({ bars, daily = false, height = 420, volume = true, markers = [], lines = {}, viewKey, legend, indicators = NO_IND, levels = NO_LEVELS, fit = false, panes = NO_PANES, hover }: PriceChartProps) {
  const { box, chart, colors } = useChart(height, daily)
  const series = useRef<ISeriesApi<SeriesType>[]>([])
  const lastView = useRef<{ key: string; range: LogicalRange | null } | null>(null)
  const [at, setAt] = useState<number | null>(null)
  const wantHover = !!hover
  useEffect(() => {
    const ch = chart.current
    if (!ch || !wantHover) return
    const idx = new Map(bars.map((b, i) => [b.t, i]))
    const h = (p: { time?: Time }) => setAt(p.time === undefined ? null : idx.get(p.time as number) ?? null)
    ch.subscribeCrosshairMove(h)
    return () => { try { ch.unsubscribeCrosshairMove(h) } catch { /* chart rebuilt */ } }
  }, [chart, bars, wantHover, colors, height, daily])
  const ind = useMemo(() => {
    let color = Object.keys(lines).length
    return indicators.map(s => { const r = compute(s, bars, daily, color); color += colorSlots(s); return r })
  }, [indicators, bars, daily, lines])

  useEffect(() => {
    const ch = chart.current
    if (!ch) return
    const keep = lastView.current?.key === viewKey ? ch.timeScale().getVisibleLogicalRange() : null
    for (const s of series.current) { try { ch.removeSeries(s) } catch { /* chart rebuilt */ } }
    series.current = []
    // drop extra panes left from a previous render
    while (ch.panes().length > 1) ch.removePane(ch.panes().length - 1)

    const candles = ch.addSeries(CandlestickSeries, {
      upColor: colors.pos, downColor: colors.neg, borderUpColor: colors.pos, borderDownColor: colors.neg, wickUpColor: colors.pos, wickDownColor: colors.neg,
    })
    candles.priceScale().applyOptions({ mode: PriceScaleMode.Normal })
    candles.setData(bars.map(b => ({ time: b.t as UTCTimestamp, open: b.o, high: b.h, low: b.l, close: b.c })))
    series.current.push(candles)

    const volPane = panes.some(x => x.volume)
    if (volume && !volPane) {
      const vol = ch.addSeries(HistogramSeries, { priceScaleId: 'vol', priceFormat: { type: 'volume' }, lastValueVisible: false, priceLineVisible: false })
      vol.priceScale().applyOptions({ scaleMargins: { top: 0.82, bottom: 0 } })
      vol.setData(bars.map(b => ({ time: b.t as UTCTimestamp, value: b.v, color: b.c >= b.o ? colors.pos + '55' : colors.neg + '55' })))
      series.current.push(vol)
    }

    const last = bars.length ? bars[bars.length - 1].c : null
    let lowerPane = false
    Object.entries(lines).forEach(([key, pts], i) => {
      if (!pts.length) return
      const med = pts[Math.floor(pts.length / 2)].v
      const near = last !== null && last !== 0 && Math.abs(med - last) / Math.abs(last) <= 0.2
      const pane = near ? 0 : 1
      if (!near) lowerPane = true
      const s = ch.addSeries(LineSeries, { color: lineColor(i), lineWidth: 1, title: key, priceLineVisible: false, lastValueVisible: true, crosshairMarkerVisible: false, pointMarkersVisible: true, pointMarkersRadius: 2 }, pane)
      s.setData(dedupe(pts).map(p => ({ time: p.t as UTCTimestamp, value: p.v })))
      series.current.push(s)
    })
    if (lowerPane && ch.panes()[1]) ch.panes()[1].setStretchFactor(0.3)

    const all = [...markers]
    let pane = lowerPane ? 2 : 1
    const pts = (v: (number | null)[]) => v.flatMap((x, i) => (x === null || !Number.isFinite(x) ? [] : [{ time: bars[i].t as UTCTimestamp, value: x }]))
    for (const r of ind) {
      for (const l of r.price) {
        const s = ch.addSeries(LineSeries, { color: lineColor(l.color), lineWidth: 1, lineStyle: l.dashed ? LineStyle.Dashed : LineStyle.Solid, priceLineVisible: false, lastValueVisible: false, crosshairMarkerVisible: false })
        s.setData(pts(l.values))
        series.current.push(s)
      }
      if (r.pane.length) {
        for (const l of r.pane) {
          if (l.kind === 'hist') {
            const s = ch.addSeries(HistogramSeries, { priceLineVisible: false, lastValueVisible: false }, pane)
            s.setData(pts(l.values).map(p => ({ ...p, color: (p.value >= 0 ? colors.pos : colors.neg) + '88' })))
            series.current.push(s)
          } else {
            const s = ch.addSeries(LineSeries, { color: lineColor(l.color), lineWidth: 1, title: l.title, priceLineVisible: false, lastValueVisible: true, crosshairMarkerVisible: false }, pane)
            s.setData(pts(l.values))
            for (const lv of r.levels) s.createPriceLine({ price: lv, color: colors.muted, lineWidth: 1, lineStyle: LineStyle.Dotted, axisLabelVisible: false, title: '' })
            series.current.push(s)
          }
        }
        if (ch.panes()[pane]) ch.panes()[pane].setStretchFactor(0.28)
        pane++
      }
      for (const m of r.marks) all.push({ time: bars[m.i].t as UTCTimestamp, position: m.up ? 'belowBar' : 'aboveBar', shape: m.dot ? 'circle' : m.up ? 'arrowUp' : 'arrowDown', color: m.up ? colors.pos : colors.neg, size: m.dot ? 0.5 : 0.8 })
    }
    for (const x of panes) {
      if (x.volume) {
        const vol = ch.addSeries(HistogramSeries, { priceScaleId: 'panevol', priceFormat: { type: 'volume' }, lastValueVisible: false, priceLineVisible: false }, pane)
        vol.priceScale().applyOptions({ scaleMargins: { top: 0.08, bottom: 0 } })
        vol.setData(bars.map(b => ({ time: b.t as UTCTimestamp, value: b.v, color: b.c >= b.o ? colors.pos + '66' : colors.neg + '66' })))
        series.current.push(vol)
      }
      x.lines.forEach((l, li) => {
        const col = li === 0 ? colors.accent : PANE_COLORS[(li - 1) % PANE_COLORS.length]
        const s = ch.addSeries(LineSeries, { color: col, lineWidth: 2, title: l.title, priceLineVisible: false, lastValueVisible: true, crosshairMarkerVisible: false }, pane)
        s.setData(pts(x.log ? l.values.map(v => (v !== null && v > 0 ? v : null)) : l.values))
        if (l.level) s.createPriceLine({ price: l.level.price, color: col, lineWidth: 1, lineStyle: LineStyle.Dashed, axisLabelVisible: true, title: l.level.title })
        series.current.push(s)
      })
      if (x.log) { try { ch.panes()[pane].priceScale('right').applyOptions({ mode: PriceScaleMode.Logarithmic, scaleMargins: { top: 0.08, bottom: 0.05 } }) } catch { /* no such pane */ } }
      pane++
    }
    if (ch.panes().length > 1) ch.panes().forEach((pn, i) => pn.setStretchFactor(i === 0 ? 1000 : panes.length && i === ch.panes().length - panes.length && panes[0].volume ? 420 : 240))
    for (const lv of levels) candles.createPriceLine({ price: lv.price, color: colors.muted, lineWidth: 1, lineStyle: LineStyle.Dashed, axisLabelVisible: true, title: lv.title })

    if (all.length) createSeriesMarkers(candles, all.sort((a, b) => (a.time as number) - (b.time as number)))

    if (keep) ch.timeScale().setVisibleLogicalRange(keep)
    else if (!daily && !fit && bars.length) {
      // open on the latest session; earlier days stay one scroll away
      const lastDay = nyDay(bars[bars.length - 1].t)
      let from = bars.length - 1
      while (from > 0 && nyDay(bars[from - 1].t) === lastDay) from--
      ch.timeScale().setVisibleLogicalRange({ from: Math.max(from - 2, bars.length - 400), to: bars.length + 4 })
    }
    else ch.timeScale().fitContent()
    lastView.current = { key: viewKey, range: null }
  }, [chart, bars, markers, lines, volume, colors, viewKey, daily, ind, levels, fit, panes])

  const indLegend = ind.flatMap(r => [...r.price, ...r.pane].filter(l => l.kind !== 'hist' && !l.dashed).map(l => <span key={r.spec.id + l.title}><i style={{ background: lineColor(l.color) }} />{l.title}</span>))
  return <div className="chart-box">{(legend || indLegend.length > 0 || hover) && <div className="legend">{legend}{indLegend}{hover && at !== null && at < bars.length && hover(at)}</div>}<div ref={box} style={{ height }} /></div>
}

export function dedupe(pts: { t: number; v: number }[]) {
  const out: { t: number; v: number }[] = []
  for (const p of pts) {
    if (p.v === null || !Number.isFinite(p.v)) continue
    if (out.length && out[out.length - 1].t >= p.t) { if (out[out.length - 1].t === p.t) out[out.length - 1] = p; continue }
    out.push(p)
  }
  return out
}

/** Equity curve: an area line. */
export function EquityChart({ points, daily, height = 220, viewKey }: { points: { t: number; v: number }[]; daily: boolean; height?: number; viewKey: string }) {
  const { box, chart, colors } = useChart(height, daily)
  const s = useRef<ISeriesApi<'Area'> | null>(null)
  const lastKey = useRef<string>('')
  useEffect(() => {
    const ch = chart.current
    if (!ch) return
    if (s.current) { try { ch.removeSeries(s.current) } catch { /* rebuilt */ } }
    const up = points.length < 2 || points[points.length - 1].v >= points[0].v
    const col = up ? colors.pos : colors.neg
    const a = ch.addSeries(AreaSeries, { lineColor: col, topColor: col + '33', bottomColor: col + '00', lineWidth: 2, priceLineVisible: false })
    a.setData(dedupe(points).map(p => ({ time: p.t as UTCTimestamp, value: p.v })))
    s.current = a
    if (lastKey.current !== viewKey) { ch.timeScale().fitContent(); lastKey.current = viewKey }
  }, [chart, points, colors, viewKey])
  return <div className="chart-box"><div ref={box} style={{ height }} /></div>
}
