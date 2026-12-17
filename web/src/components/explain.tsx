import { useEffect, useMemo, useRef, useState, type ReactNode } from 'react'
import {
  BaselineSeries, CandlestickSeries, LineSeries, LineStyle, LineType, createSeriesMarkers,
  type ISeriesApi, type MouseEventParams, type SeriesMarker, type SeriesType, type Time, type UTCTimestamp,
} from 'lightweight-charts'
import type { Bar, Explain, EvaluationRow, GuideIndicator, Pt } from '../api'
import * as f from '../format'
import { Badge, Chips, DataTable, Empty, type Col } from './ui'
import { dedupe, useChart } from './charts'

/** Neutral indicator colours (green/red stay for sides and P&L); readable on both themes. */
const IND: Record<string, string> = {
  vwap: '#e0a030', ub: '#a874f0', lb: '#a874f0', upper: '#2aa6c0', lower: '#2aa6c0',
}
const LABEL: Record<string, string> = {
  vwap: 'VWAP', ub: 'UB', lb: 'LB', upper: 'long level', lower: 'short level', rsi: 'RSI', dist_bp: 'VWAP dist',
  target: 'rule target', actual: 'actual',
}
const PRICE_KEYS = ['vwap', 'ub', 'lb', 'upper', 'lower']
const OSC_KEYS = ['rsi', 'dist_bp']

export const sideOf = (e: number | null | undefined): string => (!e ? 'flat' : e > 0 ? 'long' : 'short')
function fmtV(key: string, v: number | null | undefined): string {
  if (v === null || v === undefined || !Number.isFinite(v)) return f.DASH
  if (key === 'target' || key === 'actual') return (v > 0 ? '+' : '') + v.toFixed(2) + 'x'
  if (key === 'rsi') return v.toFixed(1)
  if (key === 'dist_bp') return (v > 0 ? '+' : '') + v.toFixed(1) + ' bp'
  if (key === 'sigma') return v.toFixed(3) + '%'
  return f.price(v)
}

interface Leg { key: string; color: string; dashed?: boolean }

/**
 * One session, panes sharing the time axis: candles + the rule's price-scale lines + fills and decisions;
 * the rule's own oscillator (RSI with its levels, distance from VWAP); exposure (rule target vs actual).
 */
export function ExplainChart({ bars, ex, fillMarkers, focus, height = 520 }: {
  bars: Bar[]; ex: Explain; fillMarkers: SeriesMarker<Time>[]; focus: { t: number; n: number } | null; height?: number
}) {
  const { box, chart, colors } = useChart(height, false)
  const series = useRef<{ key: string; s: ISeriesApi<SeriesType> }[]>([])
  const candles = useRef<ISeriesApi<'Candlestick'> | null>(null)
  const [hover, setHover] = useState<Record<string, number | null> | null>(null)
  const [hoverT, setHoverT] = useState<number | null>(null)
  const legend: Leg[] = useMemo(() => {
    const out: Leg[] = []
    for (const k of PRICE_KEYS) if (ex.series[k]?.length) out.push({ key: k, color: IND[k], dashed: k === 'upper' || k === 'lower' })
    for (const k of OSC_KEYS) if (ex.series[k]?.length) out.push({ key: k, color: colors.accent })
    if (ex.target.length) out.push({ key: 'target', color: colors.text, dashed: true })
    if (ex.actual.length) out.push({ key: 'actual', color: colors.muted })
    return out
  }, [ex, colors])
  const lastVals = useMemo(() => {
    const o: Record<string, number | null> = {}
    for (const l of legend) {
      const pts = l.key === 'target' ? ex.target : l.key === 'actual' ? ex.actual : ex.series[l.key]
      o[l.key] = pts?.length ? pts[pts.length - 1].v : null
    }
    o.close = bars.length ? bars[bars.length - 1].c : null
    return o
  }, [legend, ex, bars])

  useEffect(() => {
    const ch = chart.current
    if (!ch) return
    for (const { s } of series.current) { try { ch.removeSeries(s) } catch { /* rebuilt */ } }
    series.current = []
    while (ch.panes().length > 1) ch.removePane(ch.panes().length - 1)
    const tm = (t: number) => t as UTCTimestamp
    const line = (pts: Pt[]) => dedupe(pts).map(p => ({ time: tm(p.t), value: p.v }))

    const c = ch.addSeries(CandlestickSeries, {
      upColor: colors.pos, downColor: colors.neg, borderUpColor: colors.pos, borderDownColor: colors.neg, wickUpColor: colors.pos, wickDownColor: colors.neg,
      priceLineVisible: false,
    })
    c.setData(bars.map(b => ({ time: tm(b.t), open: b.o, high: b.h, low: b.l, close: b.c })))
    candles.current = c
    series.current.push({ key: 'close', s: c })
    const lastT = bars.length ? bars[bars.length - 1].t : 0
    for (const k of PRICE_KEYS) {
      let pts = ex.series[k]
      if (!pts?.length) continue
      // a check's levels hold until the next check: carry the last one to the latest bar
      if (k !== 'vwap' && pts[pts.length - 1].t < lastT) pts = [...pts, { t: lastT, v: pts[pts.length - 1].v }]
      const stepped = k !== 'vwap'
      const s = ch.addSeries(LineSeries, {
        color: IND[k], lineWidth: k === 'vwap' ? 2 : 1, lineType: stepped ? LineType.WithSteps : LineType.Simple,
        lineStyle: k === 'upper' || k === 'lower' ? LineStyle.Dashed : LineStyle.Solid,
        priceLineVisible: false, lastValueVisible: false, crosshairMarkerVisible: false,
        pointMarkersVisible: stepped, pointMarkersRadius: 2,
      }, 0)
      s.setData(line(pts))
      series.current.push({ key: k, s })
    }
    let pane = 1
    const osc = OSC_KEYS.find(k => ex.series[k]?.length)
    if (osc) {
      const s = ch.addSeries(LineSeries, { color: colors.accent, lineWidth: 1, priceLineVisible: false, lastValueVisible: true, crosshairMarkerVisible: true }, pane)
      s.setData(line(ex.series[osc]))
      for (const lv of ex.levels[osc] ?? []) s.createPriceLine({ price: lv, color: colors.muted, lineWidth: 1, lineStyle: LineStyle.Dashed, axisLabelVisible: true, title: '' })
      if (osc === 'rsi') s.applyOptions({ autoscaleInfoProvider: () => ({ priceRange: { minValue: 0, maxValue: 100 } }) })
      s.priceScale().applyOptions({ scaleMargins: { top: 0.08, bottom: 0.08 } })
      series.current.push({ key: osc, s })
      pane++
    }
    if (ex.target.length || ex.actual.length) {
      const act = ch.addSeries(BaselineSeries, {
        baseValue: { type: 'price', price: 0 }, lineType: LineType.WithSteps, lineWidth: 1,
        topLineColor: colors.pos, topFillColor1: colors.pos + '40', topFillColor2: colors.pos + '40',
        bottomLineColor: colors.neg, bottomFillColor1: colors.neg + '40', bottomFillColor2: colors.neg + '40',
        priceLineVisible: false, lastValueVisible: true, priceFormat: { type: 'price', precision: 2, minMove: 0.01 },
        autoscaleInfoProvider: () => ({ priceRange: { minValue: -1.15, maxValue: 1.15 } }),
      }, pane)
      act.setData(line(ex.actual))
      series.current.push({ key: 'actual', s: act })
      const tg = ch.addSeries(LineSeries, {
        color: colors.text, lineWidth: 1, lineType: LineType.WithSteps, lineStyle: LineStyle.Dashed,
        priceLineVisible: false, lastValueVisible: false, crosshairMarkerVisible: false,
      }, pane)
      tg.setData(line(ex.target))
      series.current.push({ key: 'target', s: tg })
    }
    const panes = ch.panes()
    panes[0]?.setStretchFactor(3)
    for (let i = 1; i < panes.length; i++) panes[i].setStretchFactor(i === panes.length - 1 ? 0.8 : 1.3)

    const ms: SeriesMarker<Time>[] = [...fillMarkers]
    const first = bars.length ? bars[0].t : 0
    for (const d of ex.decisions) {
      if (d.t < first) continue
      ms.push({ time: tm(d.t), position: 'aboveBar', shape: 'circle', color: colors.accent, size: 0.7, text: '→ ' + sideOf(d.target_exposure) })
    }
    if (ms.length) createSeriesMarkers(c, ms.sort((a, b) => (a.time as number) - (b.time as number)))
    ch.timeScale().fitContent()

    const onMove = (p: MouseEventParams<Time>) => {
      if (p.time === undefined) { setHover(null); setHoverT(null); return }
      const o: Record<string, number | null> = {}
      for (const { key, s } of series.current) {
        const d = p.seriesData.get(s) as { value?: number; close?: number } | undefined
        o[key] = d ? (d.value ?? d.close ?? null) : null
      }
      setHover(o)
      setHoverT(p.time as number)
    }
    ch.subscribeCrosshairMove(onMove)
    return () => { try { ch.unsubscribeCrosshairMove(onMove) } catch { /* removed */ } }
  }, [chart, bars, ex, fillMarkers, colors])

  useEffect(() => {
    const ch = chart.current, c = candles.current
    if (!ch || !c || !focus || !bars.length) return
    let i = bars.findIndex(b => b.t >= focus.t)
    if (i < 0) i = bars.length - 1
    if (bars.length > 150) {
      const from = Math.max(0, Math.min(i - 60, bars.length - 120))
      ch.timeScale().setVisibleLogicalRange({ from, to: from + 124 })
    }
    ch.setCrosshairPosition(bars[i].c, bars[i].t as UTCTimestamp, c)
    setHoverT(bars[i].t)
  }, [focus, chart, bars])

  const vals = hover ?? lastVals
  const when = hoverT ?? (bars.length ? bars[bars.length - 1].t : null)
  return (
    <div className="chart-box">
      <div className="legend ex-legend">
        <span className="mono">{when ? f.clock(when) : ''}</span>
        <span>close <b className="mono">{fmtV('close', vals.close)}</b></span>
        {legend.map(l => (
          <span key={l.key}>
            <i style={l.dashed ? { background: 'none', borderTop: `2px dashed ${l.color}` } : { background: l.color }} />
            {LABEL[l.key] ?? l.key} <b className="mono">{fmtV(l.key, vals[l.key])}</b>
          </span>
        ))}
      </div>
      <div ref={box} style={{ height }} />
    </div>
  )
}

/** The rule in words, with the current value of each indicator. */
export function HowItDecides({ ex }: { ex: Explain }) {
  const g = ex.guide
  if (!g) return <Empty>No explanation for strategy <span className="mono">{ex.strategy_id}</span>.</Empty>
  const cur = (ind: GuideIndicator) => {
    const pts = ex.series[ind.key]
    const v = pts?.length ? pts[pts.length - 1].v : null
    return fmtV(ind.key, v)
  }
  return (
    <details className="ex-guide" open>
      <summary><b>{g.title}</b></summary>
      <p>{g.summary}</p>
      <ol>{g.rule.map((r, i) => <li key={i}>{r}</li>)}</ol>
      <table className="ex-gloss"><tbody>
        {g.indicators.map(ind => (
          <tr key={ind.key}>
            <td><span className="ex-sw" style={{ background: IND[ind.key] ?? (OSC_KEYS.includes(ind.key) ? 'var(--accent)' : 'var(--fg-3)') }} />{ind.label}</td>
            <td className="num mono">{cur(ind)}</td>
            <td>{ind.meaning}<div className="dim mono ex-formula">{ind.formula}</div></td>
          </tr>
        ))}
      </tbody></table>
      <div className="dim ex-src">
        {Object.keys(g.params ?? {}).length > 0 && <span>params <Chips obj={g.params} /></span>}
        {g.source.paper && <span>{g.source.paper}.</span>}
        {g.source.research && <span> Research: <span className="mono">{g.source.research}</span></span>}
      </div>
    </details>
  )
}

export function NowPanel({ ex }: { ex: Explain }) {
  const n = ex.now
  if (!n) return <Empty>No bars for this session.</Empty>
  const tgt = n.target, act = n.position_exposure
  return (
    <div className="ex-now">
      <div className="ex-sentence">{n.sentence}</div>
      {n.triggers.length > 0 && <ul className="ex-trig">{n.triggers.map((t, i) => <li key={i}>{t}</li>)}</ul>}
      <div className="ex-expo">
        <span>as of <span className="mono">{n.asof}</span> NY</span>
        <span>rule target <Badge tone="dim">{sideOf(tgt)}</Badge> <b className="mono">{fmtV('target', tgt)}</b></span>
        <span>actual <Badge tone="dim">{sideOf(act)}</Badge> <b className={'mono ' + f.signClass(act)}>{fmtV('actual', act)}</b> <span className="dim mono">({f.qty(n.position_qty)} sh)</span></span>
        {Math.sign(tgt) !== Math.sign(act) && !n.complete && <Badge tone="warn">differs</Badge>}
      </div>
    </div>
  )
}

export function DecisionsExplained({ ex, onPick }: { ex: Explain; onPick: (t: number) => void }) {
  if (!ex.decisions.length) return <Empty>No decision on {ex.day ?? 'this day'}: the target never changed the position.</Empty>
  return (
    <div className="ex-decs">
      {ex.decisions.map(d => {
        const side = sideOf(d.target_exposure)
        return (
          <button key={d.id} className="ex-dec" onClick={() => onPick(d.t)} title="Show this bar on the chart">
            <span className="mono dim">{f.clock(d.t)}</span>
            <span className={'ex-side ' + (side === 'long' ? 'pos' : side === 'short' ? 'neg' : '')}>{side}</span>
            <span className="mono num">{d.target_qty !== null ? f.qty(d.target_qty) + ' sh' : ''}</span>
            <span className="ex-reason">{d.reason}</span>
            <span className="ex-chips"><Chips obj={d.inputs} /></span>
          </button>
        )
      })}
    </div>
  )
}

const EVAL_COLS: Col<EvaluationRow>[] = [
  { key: 'bar_ts', label: 'Bar (NY)', render: r => <span className="mono">{f.clock(r.bar_ts)}</span>, sort: r => r.t },
  { key: 'ts', label: 'Evaluated', render: r => <span className="mono dim">{f.clock(r.ts)}</span> },
  { key: 'symbol', label: 'Symbol' },
  { key: 'exposure', label: 'Exposure', num: true, render: r => <span className={f.signClass(r.exposure)}>{fmtV('target', r.exposure)}</span> },
  { key: 'reason', label: 'Reason', wrap: true },
  { key: 'inputs', label: 'Inputs', wrap: true, render: r => <Chips obj={r.inputs} /> },
]

export function EvaluationsTable({ rows }: { rows: EvaluationRow[] }): ReactNode {
  return <DataTable rows={rows} cols={EVAL_COLS} rowKey={(r, i) => `${r.ts}-${i}`} maxHeight={420}
    empty="No evaluations recorded that day (the trader writes one line each time a rule returns a target)." />
}
