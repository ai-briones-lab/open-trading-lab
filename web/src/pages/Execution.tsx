import { useState } from 'react'
import { api, type Execution as E } from '../api'
import { useApi } from '../hooks'
import * as f from '../format'
import { Async, DataTable, Panel, Tile } from '../components/ui'
import { FillsTable } from '../components/tables'

/** Average slippage by New York hour: bars above/below a zero line, labels underneath. */
function HourBars({ rows }: { rows: E['by_hour'] }) {
  if (!rows.length) return <div className="state">No fills yet.</div>
  const hours = Array.from({ length: 8 }, (_, i) => i + 9) // 09..16
  const by = new Map(rows.map(r => [r.hour_ny, r]))
  const extra = rows.map(r => r.hour_ny).filter(h => !hours.includes(h))
  const all = [...hours, ...extra].sort((a, b) => a - b)
  const vals = rows.map(r => r.avg_slippage_bps ?? 0)
  const hi = Math.max(0, ...vals), lo = Math.min(0, ...vals), span = Math.max(0.5, hi - lo)
  const W = 400, H = 170, left = 56, top = 8, plotH = H - top - 34, bw = (W - left - 4) / all.length
  const y = (v: number) => top + ((hi - v) / span) * plotH
  return (
    <svg className="bar-svg" viewBox={`0 0 ${W} ${H}`} width="100%" style={{ maxWidth: W * 1.4 }} role="img" aria-label="Average slippage by hour of day">
      <line x1={left} x2={W - 4} y1={y(0)} y2={y(0)} stroke="var(--line)" />
      <text x={left - 4} y={y(hi) + 4} textAnchor="end">{f.bps(hi, 1)}</text>
      {lo < 0 && <text x={left - 4} y={y(lo) + 4} textAnchor="end">{f.bps(lo, 1)}</text>}
      <text x={left - 4} y={y(0) + 4} textAnchor="end">0</text>
      {all.map((h, i) => {
        const r = by.get(h), v = r?.avg_slippage_bps ?? 0, x = left + i * bw + bw * 0.15, w = bw * 0.7
        return <g key={h}>
          {r && <rect x={x} width={w} y={Math.min(y(v), y(0))} height={Math.max(1, Math.abs(y(v) - y(0)))} fill="var(--accent)" opacity={0.85}><title>{`${h}:00 NY · ${r.fills} fills · ${f.bps(v)}`}</title></rect>}
          <text x={x + w / 2} y={H - 18} textAnchor="middle">{String(h).padStart(2, '0')}h</text>
          <text x={x + w / 2} y={H - 5} textAnchor="middle" style={{ opacity: 0.7 }}>{r ? `${r.fills}f` : ''}</text>
        </g>
      })}
    </svg>
  )
}

export default function Execution() {
  const [book, setBook] = useState('')
  const [start, setStart] = useState('')
  const [end, setEnd] = useState('')
  const books = useApi(() => api.books(), [], false)
  const r = useApi(() => api.execution({ book: book || undefined, start: start || undefined, end: end || undefined }), [book, start, end])
  return (
    <div>
      <div className="page-head">
        <h1>Execution</h1>
        <select value={book} onChange={e => setBook(e.target.value)} aria-label="Book">
          <option value="">all books</option>
          {(books.data ?? []).map(b => <option key={b.id} value={b.id}>{b.id}</option>)}
        </select>
        <label className="row">from <input type="date" value={start} onChange={e => setStart(e.target.value)} /></label>
        <label className="row">to <input type="date" value={end} onChange={e => setEnd(e.target.value)} /></label>
        <span className="dim">slippage: signed cost against the decision's reference price, + is worse</span>
      </div>
      <Async r={r}>{d => <>
        <div className="tiles">
          <Tile k="Fills" v={f.count(d.summary.fills)} />
          <Tile k="Avg slippage" v={f.bps(d.summary.avg_slippage_bps, 2)} />
          <Tile k="Median slippage" v={f.bps(d.summary.median_slippage_bps, 2)} />
          <Tile k="Total cost" v={f.money(d.summary.total_cost)} />
        </div>
        <div className="grid g3" style={{ marginBottom: 10 }}>
          <Panel title="By book" flush><DataTable rows={d.by_book} rowKey={x => x.book_id} empty="No fills yet." cols={[
            { key: 'book_id', label: 'Book', render: x => <span className="mono">{x.book_id}</span> },
            { key: 'fills', label: 'Fills', num: true, render: x => f.count(x.fills) },
            { key: 'avg_slippage_bps', label: 'Avg', num: true, render: x => f.bps(x.avg_slippage_bps, 2) },
            { key: 'cost', label: 'Cost', num: true, render: x => f.money(x.cost) },
          ]} /></Panel>
          <Panel title="By side" flush><DataTable rows={d.by_side} rowKey={x => x.side} empty="No fills yet." cols={[
            { key: 'side', label: 'Side', render: x => <span className={f.sideClass(x.side)}>{x.side}</span> },
            { key: 'fills', label: 'Fills', num: true, render: x => f.count(x.fills) },
            { key: 'avg_slippage_bps', label: 'Avg', num: true, render: x => f.bps(x.avg_slippage_bps, 2) },
          ]} /></Panel>
          <Panel title="By hour (New York)"><HourBars rows={d.by_hour} /></Panel>
        </div>
        <Panel title={`Fills (${f.count(d.fills.length)})`} flush><FillsTable rows={d.fills} /></Panel>
      </>}</Async>
    </div>
  )
}
