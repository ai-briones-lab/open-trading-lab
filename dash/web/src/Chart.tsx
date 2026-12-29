import { useCallback, useEffect, useMemo, useState } from 'react'
import { Link, useSearchParams } from 'react-router-dom'
import { get, useGet, type Explored, type Stock, type Trade, type Width } from './api'
import { address, useFilter } from './filter'
import { A_DAY, CLOSE, Plot, WIDTHS, fitting, type Seen, type Span } from './Plot'
import { Back, useBefore, useKept } from './back'
import * as f from './format'

const SPANS: [string, number][] = [['1D', 1], ['1W', 7], ['1M', 31], ['6M', 183], ['1Y', 366], ['5Y', 1827]]
/** Prices are stored from here on. */
const BEGIN = Date.UTC(2016, 0, 4) / 1000
const pixels = () => Math.min(window.innerWidth, 2000) - 70
const sinceBegin = () => (Date.now() / 1000 - BEGIN) / 86400

const tradeDays = (t: Trade) => ((t.t_out ?? Date.now() / 1000) - t.t_in) / 86400 * 1.8 + 0.1
/** Whether so many days can be shown with these candles. */
const fits = (width: Width, days: number) => days * A_DAY[width] <= pixels()
interface Look { width: Width; span: Span }

/** How a chart opens: with the candles chosen by hand, if there are any. */
function first(t: Trade | null, chosen: Width | null): Look {
  if (!t) return { width: chosen ?? fitting(366, pixels()), span: { kind: 'last', days: chosen ? closeDays(chosen) : 366 } }
  if (chosen && !fits(chosen, tradeDays(t))) return { width: chosen, span: { kind: 'around', t: t.t_in } }
  return { width: chosen ?? fitting(tradeDays(t), pixels()), span: { kind: 'trade' } }
}
const closeDays = (w: Width) => pixels() / CLOSE / A_DAY[w]

export default function Chart() {
  const [params, set] = useSearchParams()
  const [q] = useFilter()
  // candles chosen by hand stay, also for the next trade and the next stock
  const before = useBefore<Width | null>('candles')
  const [chosen, setChosen] = useKept<Width | null>('candles', () => before ?? null)
  const i = params.get('i') === null ? null : Number(params.get('i'))
  // a trade of the filter, or any stock
  const step = useGet<Explored>(i === null ? null : 'explore', { ...q, offset: i ?? 0, limit: 1 })
  const trade = i === null ? null : step.data?.trades[0] ?? null
  const symbol = i === null ? q.symbol ?? 'SPY' : trade?.symbol ?? null
  const change = useCallback((c: Record<string, string>) => set(p => { const n = new URLSearchParams(p); for (const [k, v] of Object.entries(c)) if (v) n.set(k, v); else n.delete(k); return n }, { replace: true }), [set])
  const total = step.data?.total ?? 0
  const move = useCallback((d: number) => { if (i !== null && i + d >= 0 && i + d < total) change({ i: String(i + d) }) }, [i, total, change])
  useEffect(() => {
    const h = (e: KeyboardEvent) => {
      if (e.target instanceof HTMLInputElement || e.target instanceof HTMLSelectElement) return
      if (e.key === 'ArrowLeft') move(-1); else if (e.key === 'ArrowRight') move(1)
    }
    window.addEventListener('keydown', h)
    return () => window.removeEventListener('keydown', h)
  }, [move])
  const pair = symbol?.includes('/')
  const trades = useMemo(() => trade ? [trade] : [], [trade])
  return (
    <div className="chart-page">
      <div className="bar">
        <Back otherwise={i === null ? undefined : { to: `/trades?${address(q)}`, label: 'Trades' }} />
        <Search symbol={symbol ?? ''} pick={s => set(new URLSearchParams({ symbol: s }))} />
        {i !== null && <Step trade={trade} i={i} total={total} move={move} />}
      </div>
      {step.error && <p className="error pad">{step.error}</p>}
      {pair && <p className="note pad">This trade is a pair of two stocks: {symbol!.split('/').map(s => <Link key={s} to={`/chart?symbol=${s}`}>{s} </Link>)}</p>}
      {symbol && !pair && (i === null || trade) && <View key={trade ? `${trade.source} ${trade.symbol} ${trade.t_in}` : 'stock'} symbol={symbol} trade={trade} trades={trades} chosen={chosen} choose={setChosen} />}
    </div>
  )
}

function View({ symbol, trade, trades, chosen, choose }: { symbol: string; trade: Trade | null; trades: Trade[]; chosen: Width | null; choose: (w: Width | null) => void }) {
  const of = trade ? `${trade.source} ${symbol} ${trade.t_in}` : symbol
  const [seen] = useKept<Seen>('seen', () => ({ current: null, moved: false }), of)
  const [kept, keep] = useKept('look', () => first(trade, chosen), of)
  // moved by hand before the page was left: then that stretch of time, not the button pressed before it
  const [{ width, span }, setLook] = useState<Look>(() => seen.moved && seen.current ? { width: kept.width, span: { kind: 'time', ...seen.current } } : kept)
  const [ext, setExt] = useKept('extended', () => trade !== null, of), [log, setLog] = useKept('log', () => false, of)
  const look = (width: Width, span: Span) => { seen.moved = false; keep({ width, span }); setLook({ width, span }) }
  /** A stretch of time: with the chosen candles when they fit on the screen, else with others. */
  const show = (days: number, span: Span) => {
    if (chosen && fits(chosen, days)) { look(chosen, span); return }
    choose(null)
    look(fitting(days, pixels()), span)
  }
  /** Other candles, at the place that is looked at. */
  const pick = (w: Width) => {
    choose(w)
    const v = seen.current, inside = (t: number | null | undefined) => typeof t === 'number' && (!v || (v.from <= t && t <= v.to))
    if (trade && span.kind === 'trade' && fits(w, tradeDays(trade))) look(w, { kind: 'trade' })
    else if (trade && inside(trade.t_in)) look(w, { kind: 'around', t: trade.t_in })
    else if (trade?.t_out && inside(trade.t_out)) look(w, { kind: 'around', t: trade.t_out })
    else if (!v || v.to > Date.now() / 1000 - 5 * 86400) look(w, { kind: 'last', days: closeDays(w) })
    else look(w, { kind: 'around', t: (v.from + v.to) / 2 })
  }
  const near = (label: string, t: number) => <button className={span.kind === 'around' && span.t === t ? 'on' : ''} onClick={() => look(chosen ?? '1Min', { kind: 'around', t })}>{label}</button>
  return <>
    <div className="bar spans">
      <div className="seg" role="group" aria-label="Time shown">
        {trade && <button className={span.kind === 'trade' ? 'on' : ''} onClick={() => show(tradeDays(trade), { kind: 'trade' })}>Trade</button>}
        {trade && near('Entry', trade.t_in)}
        {trade && trade.t_out !== null && near('Exit', trade.t_out)}
        {SPANS.filter(s => !trade || ['1M', '1Y'].includes(s[0])).map(([label, days]) => <button key={label} className={span.kind === 'last' && span.days === days ? 'on' : ''} onClick={() => show(days, { kind: 'last', days })}>{label}</button>)}
        <button className={span.kind === 'all' ? 'on' : ''} onClick={() => show(sinceBegin(), { kind: 'all' })}>All</button>
      </div>
      <div className="options">
        <select aria-label="A candle is" value={chosen ?? 'auto'} onChange={e => { if (e.target.value === 'auto') choose(null); else pick(e.target.value as Width) }}>
          <option value="auto">Auto ({WIDTHS.find(w => w[0] === width)?.[1]})</option>{WIDTHS.map(([w, label]) => <option key={w} value={w}>{label}</option>)}</select>
        <label className="check"><input type="checkbox" checked={ext} onChange={e => setExt(e.target.checked)} />Extended hours</label>
        <label className="check"><input type="checkbox" checked={log} onChange={e => setLog(e.target.checked)} />Log</label>
      </div>
    </div>
    <Plot symbol={trade?.sid ?? symbol} source={trade?.source} width={width} span={span} ext={ext} log={log} trade={trade} trades={trades} auto={chosen === null} look={look} seen={seen} />
  </>
}

function Step({ trade: t, i, total, move }: { trade: Trade | null; i: number; total: number; move: (d: number) => void }) {
  return <>
    <div className="step">
      <button disabled={i <= 0} onClick={() => move(-1)} aria-label="Previous trade">‹</button>
      <span>{f.count(i + 1)} of {f.count(total)}</span>
      <button disabled={i + 1 >= total} onClick={() => move(1)} aria-label="Next trade">›</button>
    </div>
    {t && <div className="facts"><b className={`pill ${f.tone(t.gain)}`}>{f.pct(t.gain)}</b><span>{t.side === 'long' ? 'Bought' : 'Sold short'} {f.day(t.t_in)} {f.time(t.t_in)} at <b>{f.price(t.px_in)}</b>
      {t.t_out === null ? ', still open' : <>, {t.side === 'long' ? 'sold' : 'bought back'} {f.day(t.t_out) === f.day(t.t_in) ? '' : `${f.day(t.t_out)} `}{f.time(t.t_out)} at <b>{f.price(t.px_out)}</b></>}{t.how && `, ${t.how}`}</span></div>}
  </>
}

function Search({ symbol, pick }: { symbol: string; pick: (s: string) => void }) {
  const [text, setText] = useState<string | null>(null)
  const [hits, setHits] = useState<Stock[]>([])
  useEffect(() => {
    if (!text?.trim()) { setHits([]); return }
    const stop = new AbortController()
    const h = window.setTimeout(() => { get<Stock[]>('symbols', { q: text }, stop.signal).then(setHits, () => { /* the next letter asks again */ }) }, 80)
    return () => { stop.abort(); window.clearTimeout(h) }
  }, [text])
  const take = (s: string) => { setText(null); setHits([]); pick(s) }
  return <div className="search">
    <input value={text ?? symbol} aria-label="Stock" placeholder="Ticker or name" autoCapitalize="characters" autoCorrect="off" spellCheck={false}
      onFocus={e => e.target.select()} onChange={e => setText(e.target.value)} onBlur={() => window.setTimeout(() => setText(null), 200)}
      onKeyDown={e => { if (e.key === 'Enter' && text) { take(hits[0]?.symbol ?? text.trim().toUpperCase()); e.currentTarget.blur() } if (e.key === 'Escape') e.currentTarget.blur() }} />
    {text !== null && hits.length > 0 && <ul>{hits.map(h => <li key={h.symbol}><button onPointerDown={e => { e.preventDefault(); take(h.symbol) }}><b>{h.symbol}</b> {h.name}</button></li>)}</ul>}
  </div>
}
