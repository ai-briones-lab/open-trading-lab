import { Link } from 'react-router-dom'
import type { SeriesMarker, Time, UTCTimestamp } from 'lightweight-charts'
import { api, type Bars, type DecisionRow, type FillRow, type OrderRow, type PositionLive, type PositionRow, type TradeRow } from '../api'
import { useApi, type ChartColors } from '../hooks'
import * as f from '../format'
import { Async, Badge, Chips, DataTable, Drawer, Panel } from './ui'

const BookLink = ({ id }: { id: string }) => <Link className="mono" to={`/book/${id}`} onClick={e => e.stopPropagation()}>{id}</Link>
const Side = ({ s }: { s: string }) => <span className={f.sideClass(s)}>{s}</span>

export function PositionsTable({ rows, book, maxHeight }: { rows: (PositionRow & Partial<PositionLive>)[]; book?: boolean; maxHeight?: number }) {
  return <DataTable rows={rows} rowKey={r => r.book_id + r.symbol} maxHeight={maxHeight} empty="No positions." cols={[
    ...(book ? [{ key: 'book_id', label: 'Book', render: (r: PositionRow) => <BookLink id={r.book_id} /> }] : []),
    { key: 'symbol', label: 'Symbol', render: r => <span className="mono">{r.symbol}</span> },
    { key: 'qty', label: 'Qty', num: true, render: r => <span className={f.sideClass(r.qty > 0 ? 'buy' : r.qty < 0 ? 'sell' : '')}>{f.qty(r.qty)}</span> },
    { key: 'avg_price', label: 'Avg price', num: true, render: r => f.price(r.avg_price) },
    { key: 'last_price', label: 'Last', num: true, render: r => f.price(r.last_price) },
    { key: 'market_value', label: 'Value', num: true, render: r => f.money(r.market_value) },
    { key: 'unrealized_pnl', label: 'Unrealized', num: true, render: r => <span className={f.signClass(r.unrealized_pnl)}>{f.pnl(r.unrealized_pnl)}</span> },
    { key: 'realized_pnl', label: 'Realized', num: true, render: r => <span className={f.signClass(r.realized_pnl)}>{f.pnl(r.realized_pnl)}</span> },
    { key: 'updated_at', label: 'Updated', render: r => f.time(r.updated_at) },
  ]} />
}

export function OrdersTable({ rows, onRow, maxHeight }: { rows: OrderRow[]; onRow?: (o: OrderRow) => void; maxHeight?: number }) {
  return <DataTable rows={rows} rowKey={r => r.id} onRow={onRow} maxHeight={maxHeight} empty="No orders." cols={[
    { key: 'created_at', label: 'Created', render: r => f.time(r.created_at) },
    { key: 'id', label: 'Order', render: r => <span className="mono">{r.id}</span> },
    { key: 'book_id', label: 'Book', render: r => <BookLink id={r.book_id} /> },
    { key: 'symbol', label: 'Symbol', render: r => <span className="mono">{r.symbol}</span> },
    { key: 'side', label: 'Side', render: r => <Side s={r.side} /> },
    { key: 'qty', label: 'Qty', num: true, render: r => f.qty(r.qty) },
    { key: 'type', label: 'Type', render: r => `${r.type} ${r.tif}` },
    { key: 'status', label: 'Status', render: r => <Badge>{r.status}</Badge> },
    { key: 'filled_qty', label: 'Filled', num: true, render: r => f.qty(r.filled_qty) },
    { key: 'filled_avg_price', label: 'Avg', num: true, render: r => f.price(r.filled_avg_price) },
    { key: 'ref_price', label: 'Ref', num: true, render: r => f.price(r.ref_price) },
    { key: 'reason', label: 'Reason', wrap: true, render: r => <span className="dim">{r.reason ?? ''}</span> },
  ]} />
}

export function FillsTable({ rows }: { rows: FillRow[] }) {
  return <DataTable rows={rows} rowKey={r => r.id} empty="No fills." cols={[
    { key: 'ts', label: 'Time', render: r => f.time(r.ts) },
    { key: 'book_id', label: 'Book', render: r => <BookLink id={r.book_id} /> },
    { key: 'order_id', label: 'Order', render: r => <span className="mono">{r.order_id}</span> },
    { key: 'symbol', label: 'Symbol', render: r => <span className="mono">{r.symbol}</span> },
    { key: 'side', label: 'Side', render: r => <Side s={r.side} /> },
    { key: 'qty', label: 'Qty', num: true, render: r => f.qty(r.qty) },
    { key: 'price', label: 'Price', num: true, render: r => f.price(r.price) },
    { key: 'ref_price', label: 'Ref', num: true, render: r => f.price(r.ref_price) },
    { key: 'slippage_bps', label: 'Slippage', num: true, render: r => f.bps(r.slippage_bps) },
    { key: 'fee', label: 'Fee', num: true, render: r => f.money(r.fee) },
  ]} />
}

export function TradesTable({ rows, maxHeight }: { rows: TradeRow[]; maxHeight?: number }) {
  return <DataTable rows={rows} rowKey={r => r.id} maxHeight={maxHeight} empty="No trades." cols={[
    { key: 'entry_ts', label: 'Entry', render: r => f.time(r.entry_ts) },
    { key: 'exit_ts', label: 'Exit', render: r => r.exit_ts ? f.time(r.exit_ts) : <Badge tone="accent">open</Badge> },
    { key: 'book_id', label: 'Book', render: r => <BookLink id={r.book_id} /> },
    { key: 'symbol', label: 'Symbol', render: r => <span className="mono">{r.symbol}</span> },
    { key: 'side', label: 'Side', render: r => <Side s={r.side} /> },
    { key: 'qty', label: 'Qty', num: true, render: r => f.qty(r.qty) },
    { key: 'entry_price', label: 'Entry px', num: true, render: r => f.price(r.entry_price) },
    { key: 'exit_price', label: 'Exit px', num: true, render: r => f.price(r.exit_price) },
    { key: 'pnl', label: 'P&L', num: true, render: r => <span className={f.signClass(r.pnl)}>{f.pnl(r.pnl)}</span> },
    { key: 'return_bps', label: 'Return', num: true, render: r => <span className={f.signClass(r.return_bps)}>{f.bps(r.return_bps, 0)}</span> },
  ]} />
}

export function DecisionsTable({ rows }: { rows: DecisionRow[] }) {
  return <DataTable rows={rows} rowKey={r => r.id} empty="No decisions." cols={[
    { key: 'ts', label: 'Time', render: r => f.time(r.ts) },
    { key: 'symbol', label: 'Symbol', render: r => <span className="mono">{r.symbol}</span> },
    { key: 'target_exposure', label: 'Target', num: true, render: r => f.frac(r.target_exposure, 0) },
    { key: 'target_qty', label: 'Qty', num: true, render: r => f.qty(r.target_qty) },
    { key: 'price', label: 'Price', num: true, render: r => f.price(r.price) },
    { key: 'reason', label: 'Why', wrap: true, render: r => <div><div>{r.reason ?? <span className="dim">–</span>}</div><div><Chips obj={r.inputs} /></div></div> },
  ]} />
}

export function OrderDrawer({ id, onClose }: { id: string; onClose: () => void }) {
  const r = useApi(() => api.order(id), [id])
  return (
    <Drawer onClose={onClose}>
      <div className="row"><h1 className="mono">{id}</h1><div className="grow" /><button onClick={onClose}>Close</button></div>
      <Async r={r}>{d => <>
        <dl className="kv">
          <dt>Book</dt><dd><BookLink id={d.order.book_id} /></dd>
          <dt>Instrument</dt><dd><Side s={d.order.side} /> {f.qty(d.order.qty)} <span className="mono">{d.order.symbol}</span></dd>
          <dt>Type</dt><dd>{d.order.type} {d.order.tif}{d.order.limit_price !== null && ` limit ${f.price(d.order.limit_price)}`}{d.order.stop_price !== null && ` stop ${f.price(d.order.stop_price)}`}</dd>
          <dt>Status</dt><dd><Badge>{d.order.status}</Badge></dd>
          <dt>Filled</dt><dd>{f.qty(d.order.filled_qty)} @ {f.price(d.order.filled_avg_price)}</dd>
          <dt>Reference</dt><dd>{f.price(d.order.ref_price)} <span className="dim">bid {f.price(d.order.ref_bid)} ask {f.price(d.order.ref_ask)}</span></dd>
          <dt>Created</dt><dd>{f.dateTime(d.order.created_at)}</dd>
          <dt>Broker id</dt><dd className="mono">{d.order.broker_order_id ?? '–'}</dd>
          {d.order.reason && <><dt>Reason</dt><dd>{d.order.reason}</dd></>}
        </dl>
        <Panel title="Decision">
          {d.decision ? <div className="stack">
            <div>{d.decision.reason ?? <span className="dim">No reason given.</span>}</div>
            <div className="dim">{f.dateTime(d.decision.ts)} · target {f.frac(d.decision.target_exposure, 0)} ({f.qty(d.decision.target_qty)} sh) at {f.price(d.decision.price)}</div>
            <div><Chips obj={d.decision.inputs} /></div>
          </div> : <span className="dim">No decision linked.</span>}
        </Panel>
        <Panel title="Events" flush>
          <DataTable rows={d.events} rowKey={e => e.id} empty="No events." cols={[
            { key: 'ts', label: 'Time', render: e => f.clock(e.ts) },
            { key: 'event', label: 'Event', render: e => <span className="mono">{e.event}</span> },
            { key: 'status', label: 'Status', render: e => e.status ? <Badge>{e.status}</Badge> : '' },
            { key: 'payload', label: 'Payload', wrap: true, render: e => <Chips obj={e.payload} /> },
          ]} />
        </Panel>
        <Panel title="Fills" flush><FillsTable rows={d.fills} /></Panel>
      </>}</Async>
    </Drawer>
  )
}

/** Chart markers: fills as arrows, trades as entry/exit dots and squares, spikes and corporate actions. */
export function buildMarkers(d: Bars, c: ChartColors, opts: { fills?: boolean; trades?: boolean; events?: boolean } = {}): SeriesMarker<Time>[] {
  const out: SeriesMarker<Time>[] = []
  const tm = (t: number) => t as UTCTimestamp
  if (opts.fills !== false) for (const x of d.markers.fills) {
    const buy = x.side.toLowerCase() === 'buy'
    out.push({ time: tm(x.t), position: buy ? 'belowBar' : 'aboveBar', shape: buy ? 'arrowUp' : 'arrowDown', color: buy ? c.pos : c.neg, text: `${buy ? 'B' : 'S'} ${f.qty(x.qty)}` })
  }
  if (opts.trades !== false) for (const x of d.markers.trades) {
    const long = x.side.toLowerCase() === 'long'
    out.push({ time: tm(x.entry_t), position: long ? 'belowBar' : 'aboveBar', shape: 'circle', color: c.accent, size: 0.6, text: long ? 'L in' : 'S in' })
    if (x.exit_t !== null) out.push({ time: tm(x.exit_t), position: long ? 'aboveBar' : 'belowBar', shape: 'square', color: (x.pnl ?? 0) >= 0 ? c.pos : c.neg, size: 0.6, text: `out ${f.pnl(x.pnl, 0)}` })
  }
  if (opts.events !== false) {
    for (const s of d.spikes) out.push({ time: tm(s.t), position: 'aboveBar', shape: 'circle', color: c.warn, size: 0.8, text: `spike ${f.frac(s.ret_1d, 1)}` })
    for (const a of d.actions) out.push({ time: tm(a.t), position: 'belowBar', shape: 'square', color: c.muted, size: 0.6, text: a.type })
  }
  return out
}
