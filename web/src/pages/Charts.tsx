import { useEffect, useMemo, useRef, useState } from 'react'
import { useSearchParams } from 'react-router-dom'
import { api, type SymbolInfo, type Timeframe } from '../api'
import { useApi, useChartColors } from '../hooks'
import * as f from '../format'
import { Async, Empty, Panel, Seg } from '../components/ui'
import { PriceChart, lineColor, visibleLines } from '../components/charts'
import { buildMarkers } from '../components/tables'
import { IndicatorBar, useIndicators } from '../components/indicators'

const TFS: Timeframe[] = ['1Min', '5Min', '15Min', '1H', '1D']

function SymbolSearch({ value, onPick }: { value: string; onPick: (s: string) => void }) {
  const [q, setQ] = useState(value)
  const [open, setOpen] = useState(false)
  const [hits, setHits] = useState<SymbolInfo[]>([])
  const [idx, setIdx] = useState(0)
  const seq = useRef(0)
  useEffect(() => { setQ(value) }, [value])
  useEffect(() => {
    if (!open || !q.trim()) { setHits([]); return }
    const my = ++seq.current
    const h = window.setTimeout(() => {
      api.symbols(q.trim(), 20).then(r => { if (my === seq.current) { setHits(r); setIdx(0) } }).catch(() => {})
    }, 150)
    return () => window.clearTimeout(h)
  }, [q, open])
  const pick = (s: string) => { setOpen(false); setQ(s); onPick(s) }
  return (
    <div style={{ position: 'relative' }}>
      <input value={q} placeholder="Symbol or name" aria-label="Symbol" style={{ width: 220 }} className="mono"
        onChange={e => { setQ(e.target.value); setOpen(true) }} onFocus={e => { e.target.select(); setOpen(true) }}
        onBlur={() => window.setTimeout(() => setOpen(false), 150)}
        onKeyDown={e => {
          if (e.key === 'ArrowDown') { setIdx(i => Math.min(hits.length - 1, i + 1)); e.preventDefault() }
          else if (e.key === 'ArrowUp') { setIdx(i => Math.max(0, i - 1)); e.preventDefault() }
          else if (e.key === 'Enter') pick(hits[idx]?.symbol ?? q.trim().toUpperCase())
          else if (e.key === 'Escape') setOpen(false)
        }} />
      {open && hits.length > 0 && (
        <div className="panel" style={{ position: 'absolute', top: 28, left: 0, zIndex: 20, width: 420, maxHeight: 360, overflow: 'auto' }} role="listbox">
          {hits.map((h, i) => (
            <div key={h.symbol} role="option" aria-selected={i === idx} onMouseDown={() => pick(h.symbol)}
              style={{ padding: '3px 8px', cursor: 'pointer', background: i === idx ? 'var(--accent-bg)' : undefined, display: 'flex', gap: 8 }}>
              <span className="mono" style={{ width: 64 }}>{h.symbol}</span>
              <span className="grow" style={{ overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>{h.name}</span>
              <span className="dim">{h.exchange}</span>
              {!h.has_1min && <span className="dim">daily only</span>}
            </div>))}
        </div>)}
    </div>
  )
}

export default function Charts() {
  const [sp, setSp] = useSearchParams()
  const symbol = (sp.get('symbol') ?? 'SPY').toUpperCase()
  const tf = (sp.get('tf') ?? '1D') as Timeframe
  const book = sp.get('book') ?? ''
  const start = sp.get('start') ?? ''
  const end = sp.get('end') ?? ''
  const set = (k: string, v: string) => { const n = new URLSearchParams(sp); if (v) n.set(k, v); else n.delete(k); setSp(n, { replace: true }) }

  const books = useApi(() => api.books(), [], false)
  const colors = useChartColors()
  const r = useApi(() => api.bars({ symbol, tf, book: book || undefined, start: start || undefined, end: end || undefined }), [symbol, tf, book, start, end])
  const markers = useMemo(() => (r.data ? buildMarkers(r.data, colors) : []), [r.data, colors])
  const lines = useMemo(() => visibleLines(r.data?.lines), [r.data])
  const bookOpts = books.data ?? []
  const [ind, setInd] = useIndicators()

  return (
    <div>
      <div className="page-head">
        <h1>Charts</h1>
        <SymbolSearch value={symbol} onPick={s => set('symbol', s)} />
        <Seg value={tf} options={TFS} onChange={v => set('tf', v)} />
        <label className="row">from <input type="date" value={start} onChange={e => set('start', e.target.value)} /></label>
        <label className="row">to <input type="date" value={end} onChange={e => set('end', e.target.value)} /></label>
        <label className="row">book markers
          <select value={book} onChange={e => set('book', e.target.value)}>
            <option value="">none</option>
            <option value="*">all books</option>
            {bookOpts.map(b => <option key={b.id} value={b.id}>{b.id}</option>)}
          </select>
        </label>
      </div>
      <IndicatorBar value={ind} onChange={setInd} />
      <Panel flush>
        <Async r={r}>{d => d.bars.length === 0 ? <Empty>No {tf} bars for {symbol} in this range.</Empty> : <>
          <PriceChart bars={d.bars} daily={tf === '1D'} markers={markers} lines={lines} indicators={ind} viewKey={`${symbol}:${tf}:${start}:${end}`} height={Math.max(380, window.innerHeight - 220)}
            legend={<>
              <span className="mono">{d.symbol} {d.tf}</span>
              <span>last {f.price(d.bars[d.bars.length - 1].c)}</span>
              <span>{f.count(d.bars.length)} bars</span>
              {d.spikes.length > 0 && <span className="warn">{d.spikes.length} spikes</span>}
              {d.actions.length > 0 && <span>{d.actions.length} corporate actions</span>}
              {Object.keys(lines).map((k, i) => <span key={k}><i style={{ background: lineColor(i) }} />{k}</span>)}
            </>} />
        </>}</Async>
      </Panel>
      {r.data && r.data.actions.length > 0 && (
        <div className="dim" style={{ marginTop: 8 }}>{r.data.actions.map(a => <div key={a.t + a.type}>{a.date} · {a.type} · {a.text}</div>)}</div>
      )}
    </div>
  )
}
