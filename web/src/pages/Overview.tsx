import { useState } from 'react'
import { Link } from 'react-router-dom'
import { api, rowsOf, type AlertRow, type BookSummary, type Heartbeat } from '../api'
import { useApi } from '../hooks'
import * as f from '../format'
import { OrderDrawer, OrdersTable, PositionsTable, TradesTable } from '../components/tables'
import { Async, Badge, Chips, DataTable, Empty, NO_BOOKS, Panel, Sparkline, Tile } from '../components/ui'

export function AlertsTable({ rows, maxHeight }: { rows: AlertRow[]; maxHeight?: number }) {
  return <DataTable rows={rows} rowKey={r => r.id} maxHeight={maxHeight} empty="No alerts." cols={[
    { key: 'ts', label: 'Time', render: r => f.time(r.ts) },
    { key: 'level', label: 'Level', render: r => <Badge>{r.level}</Badge> },
    { key: 'book_id', label: 'Book', render: r => r.book_id ? <Link className="mono" to={`/book/${r.book_id}`}>{r.book_id}</Link> : <span className="dim">all</span> },
    { key: 'kind', label: 'Kind', render: r => <span className="mono">{r.kind}</span> },
    { key: 'message', label: 'Message', wrap: true, render: r => <span className={r.acked ? 'dim' : ''}>{r.message}</span> },
  ]} />
}

export function HeartbeatsTable({ rows }: { rows: Heartbeat[] }) {
  return <DataTable rows={rows} rowKey={r => r.name} empty="No heartbeats: nothing has reported yet." cols={[
    { key: 'name', label: 'Process', render: r => <span className="mono">{r.name}</span> },
    { key: 'age_s', label: 'Age', num: true, render: r => <span className={r.age_s > 300 ? 'warn' : ''}>{f.age(r.age_s)}</span> },
    { key: 'ts', label: 'Last', render: r => f.time(r.ts) },
    { key: 'info', label: 'Info', wrap: true, render: r => <Chips obj={r.info} /> },
  ]} />
}

function BookCard({ b }: { b: BookSummary }) {
  const open = b.positions.filter(p => p.qty !== 0)
  return (
    <Panel title={<Link to={`/book/${b.id}`}><h3><span className="mono">{b.id}</span> <span className="muted">{b.title}</span></h3></Link>}
      right={<><Badge>{b.mode}</Badge><Badge>{b.status}</Badge></>}>
      <div className="row" style={{ alignItems: 'flex-end' }}>
        <div>
          <div style={{ fontSize: 17, fontWeight: 600 }}>{f.money(b.equity)}</div>
          <div><span className={f.signClass(b.day_pnl)}>{f.pnl(b.day_pnl)} {f.pct(b.day_pnl_pct)}</span> <span className="dim">today</span></div>
          <div><span className={f.signClass(b.total_pnl)}>{f.pnl(b.total_pnl)} {f.pct(b.total_pnl_pct)}</span> <span className="dim">total</span></div>
        </div>
        <div className="grow" />
        <Sparkline points={b.spark} width={130} height={40} />
      </div>
      <div className="row dim" style={{ marginTop: 4, fontSize: 12 }}>
        <span>{b.symbols.join(' ')}</span><span>orders {b.orders_today}</span><span>fills {b.fills_today}</span>
        <span>trades {b.trades_total}</span><span>win {f.frac(b.win_rate, 0)}</span>
      </div>
      {open.length > 0 && (
        <table className="t" style={{ marginTop: 6 }}>
          <tbody>{open.map(p => (
            <tr key={p.symbol}>
              <td className="mono">{p.symbol}</td>
              <td className={'num ' + f.sideClass(p.qty > 0 ? 'buy' : 'sell')}>{f.qty(p.qty)}</td>
              <td className="num">{f.price(p.avg_price)} → {f.price(p.last_price)}</td>
              <td className={'num ' + f.signClass(p.unrealized_pnl)}>{f.pnl(p.unrealized_pnl)}</td>
            </tr>))}</tbody>
        </table>
      )}
      {open.length === 0 && <div className="dim" style={{ marginTop: 6 }}>Flat.</div>}
    </Panel>
  )
}

/** Every book's positions, orders and round-trip trades in one place, newest first. */
function Activity({ books }: { books: BookSummary[] }) {
  const [order, setOrder] = useState<string | null>(null)
  const orders = useApi(() => api.orders({ limit: 100 }), [])
  const trades = useApi(() => api.trades({ limit: 100 }), [])
  const positions = books.flatMap(b => b.positions).sort((a, b) => (a.updated_at < b.updated_at ? 1 : a.updated_at > b.updated_at ? -1 : 0))
  return <>
    <div style={{ marginBottom: 10 }}>
      <Panel title="Positions" right={<span className="dim">last change first</span>} flush><PositionsTable rows={positions} book maxHeight={240} /></Panel>
    </div>
    <div style={{ marginBottom: 10 }}>
      <Panel title="Orders" right={<span className="dim">latest 100 · click a row for its events and fills</span>} flush>
        <Async r={orders}>{d => <OrdersTable rows={rowsOf(d)} onRow={o => setOrder(o.id)} maxHeight={320} />}</Async>
      </Panel>
    </div>
    <div style={{ marginBottom: 10 }}>
      <Panel title="Trades" right={<span className="dim">round trips, latest 100</span>} flush>
        <Async r={trades}>{d => <TradesTable rows={rowsOf(d)} maxHeight={320} />}</Async>
      </Panel>
    </div>
    {order && <OrderDrawer id={order} onClose={() => setOrder(null)} />}
  </>
}

export default function Overview() {
  const r = useApi(() => api.overview(), [])
  return (
    <div>
      <div className="page-head"><h1>Overview</h1>
        {r.data && <span className="dim">session {r.data.market.session_date} · market <Badge tone={r.data.market.is_open ? 'accent' : 'dim'}>{r.data.market.is_open ? 'open' : 'closed'}</Badge></span>}
      </div>
      <Async r={r}>{d => {
        const t = d.totals
        return <>
          <div className="tiles">
            <Tile k="Account equity" v={f.money(d.account?.equity, 0)} s={d.account ? `cash ${f.money(d.account.cash, 0)}` : 'no snapshot'} />
            <Tile k="Books equity" v={f.money(t.equity, 0)} s={`capital ${f.money(t.capital, 0)}`} />
            <Tile k="Day P&L" v={f.pnl(t.day_pnl)} cls={f.signClass(t.day_pnl)} s={f.pct(t.day_pnl_pct)} />
            <Tile k="Total P&L" v={f.pnl(t.total_pnl)} cls={f.signClass(t.total_pnl)} s={f.pct(t.total_pnl_pct)} />
            <Tile k="Open positions" v={f.count(t.open_positions)} />
            <Tile k="Orders / fills today" v={`${f.count(t.orders_today)} / ${f.count(t.fills_today)}`} s={`${f.count(t.trades_today)} trades`} />
          </div>
          {d.books.length === 0 ? <Panel><Empty>{NO_BOOKS}</Empty></Panel> :
            <div className="grid cards" style={{ marginBottom: 10 }}>{d.books.map(b => <BookCard key={b.id} b={b} />)}</div>}
          {d.books.length > 0 && <Activity books={d.books} />}
          <div className="grid g2">
            <Panel title="Recent alerts" flush><AlertsTable rows={d.alerts} maxHeight={320} /></Panel>
            <Panel title="Heartbeats" flush><HeartbeatsTable rows={d.heartbeats} /></Panel>
          </div>
        </>
      }}</Async>
    </div>
  )
}
