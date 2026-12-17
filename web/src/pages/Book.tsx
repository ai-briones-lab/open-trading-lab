import { useMemo, useRef, useState } from 'react'
import { useParams } from 'react-router-dom'
import { api, rowsOf, type Bars, type Explain, type Timeframe } from '../api'
import { useApi, useChartColors, type Loaded } from '../hooks'
import * as f from '../format'
import { Async, Badge, Chips, Empty, Panel, Seg, Tabs, Tile } from '../components/ui'
import { EquityChart, PriceChart, lineColor, visibleLines } from '../components/charts'
import { DecisionsTable, FillsTable, OrderDrawer, OrdersTable, PositionsTable, TradesTable, buildMarkers } from '../components/tables'
import { DecisionsExplained, EvaluationsTable, ExplainChart, HowItDecides, NowPanel } from '../components/explain'
import { AlertsTable } from './Overview'
import { IndicatorBar, useIndicators } from '../components/indicators'

type Tab = 'positions' | 'orders' | 'fills' | 'trades' | 'decisions' | 'evaluations' | 'alerts'
const TFS: Timeframe[] = ['1Min', '5Min', '15Min', '1H', '1D']

function BookTab({ id, tab, onOrder }: { id: string; tab: Exclude<Tab, 'evaluations'>; onOrder: (o: string) => void }) {
  const q = { book: id, limit: 500 }
  const r = useApi<unknown>(() => {
    switch (tab) {
      case 'positions': return api.positions(q)
      case 'orders': return api.orders(q)
      case 'fills': return api.fills(q)
      case 'trades': return api.trades(q)
      case 'decisions': return api.decisions(q)
      case 'alerts': return api.alerts(q)
    }
  }, [id, tab])
  return <Async r={r}>{d => {
    switch (tab) {
      case 'positions': return <PositionsTable rows={rowsOf(d as never)} />
      case 'orders': return <OrdersTable rows={rowsOf(d as never)} onRow={o => onOrder(o.id)} />
      case 'fills': return <FillsTable rows={rowsOf(d as never)} />
      case 'trades': return <TradesTable rows={rowsOf(d as never)} />
      case 'decisions': return <DecisionsTable rows={rowsOf(d as never)} />
      case 'alerts': return <AlertsTable rows={rowsOf(d as never)} />
    }
  }}</Async>
}

/** Price chart of the book: at 1Min the explanation chart of one session, other timeframes the plain candles. */
function BookChart({ id, symbols, ex, day, setDay, focus }: {
  id: string; symbols: string[]; ex: Loaded<Explain>; day: string | null; setDay: (d: string | null) => void
  focus: { t: number; n: number } | null
}) {
  const [symbol, setSymbol] = useState(symbols[0] ?? '')
  const [tf, setTf] = useState<Timeframe>('1Min')
  const colors = useChartColors()
  const exDay = ex.data?.day ?? null
  const explained = tf === '1Min' && symbol === (ex.data?.symbol ?? symbols[0])
  const q = explained ? (exDay ? { symbol, tf, book: id, start: exDay, end: exDay } : null) : { symbol, tf, book: id }
  const r = useApi<Bars | null>(() => (q ? api.bars(q) : Promise.resolve(null)), [JSON.stringify(q)])
  const markers = useMemo(() => (r.data ? buildMarkers(r.data, colors, { events: false, trades: !explained }) : []), [r.data, colors, explained])
  const lines = useMemo(() => visibleLines(r.data?.lines), [r.data])
  const [ind, setInd] = useIndicators()
  if (!symbol) return <Empty>This book has no symbols.</Empty>
  const d = ex.data
  return (
    <Panel title={<div className="row">
      <h2>{explained ? 'Decisions chart' : 'Price'}</h2>
      {symbols.length > 1 ? <Seg value={symbol} options={symbols} onChange={setSymbol} /> : <span className="mono">{symbol}</span>}
      <Seg value={tf} options={TFS} onChange={setTf} />
      {explained && d && <div className="seg">
        <button disabled={!d.days.prev} onClick={() => setDay(d.days.prev)} title="Previous session">‹</button>
        <button className="mono" disabled>{d.day ?? '–'}</button>
        <button disabled={!d.days.next} onClick={() => setDay(d.days.next)} title="Next session">›</button>
        {day && <button onClick={() => setDay(null)} title="Latest session">latest</button>}
      </div>}
    </div>} flush>
      {!explained && <IndicatorBar value={ind} onChange={setInd} />}
      {explained
        ? <Async r={ex}>{e => !e.day ? <Empty>No bars for {symbol}.</Empty> :
          <Async r={r}>{b => !b || b.bars.length === 0 ? <Empty>No bars for {symbol} on {e.day}.</Empty> :
            <ExplainChart bars={b.bars} ex={e} fillMarkers={markers} focus={focus} height={600} />}</Async>}</Async>
        : <Async r={r}>{b => !b || b.bars.length === 0 ? <Empty>No bars for {symbol} in this range.</Empty> :
          <PriceChart bars={b.bars} daily={tf === '1D'} markers={markers} lines={lines} indicators={ind} viewKey={`${id}:${symbol}:${tf}`} height={400}
            legend={Object.keys(lines).length ? <>{Object.keys(lines).map((k, i) => <span key={k}><i style={{ background: lineColor(i) }} />{k}</span>)}</> : undefined} />}
        </Async>}
    </Panel>
  )
}

/** "Strategy": how the rule decides, where it stands now, the decisions chart and the day's decisions. */
function StrategySection({ id, symbols }: { id: string; symbols: string[] }) {
  const [day, setDay] = useState<string | null>(null)
  const [focus, setFocus] = useState<{ t: number; n: number } | null>(null)
  const ex = useApi(() => api.explain(id, { day }), [id, day])
  const chartRef = useRef<HTMLDivElement>(null)
  const pick = (t: number) => {
    setFocus(p => ({ t, n: (p?.n ?? 0) + 1 }))
    chartRef.current?.scrollIntoView({ block: 'nearest', behavior: 'smooth' })
  }
  return (
    <div className="stack" style={{ marginBottom: 10 }}>
      <div ref={chartRef}>
        <BookChart id={id} symbols={symbols} ex={ex} day={day} setDay={d => { setDay(d); setFocus(null) }} focus={focus} />
      </div>
      <div className="grid ex-grid">
        <Panel title="How it decides"><Async r={ex}>{e => <HowItDecides ex={e} />}</Async></Panel>
        <div className="stack">
          <Panel title={<h2>Now{ex.data?.day ? <span className="dim"> · {ex.data.day}</span> : null}</h2>}><Async r={ex}>{e => <NowPanel ex={e} />}</Async></Panel>
          <Panel title={<h2>Decisions explained{ex.data?.day ? <span className="dim"> · {ex.data.day}</span> : null}</h2>} flush>
            <Async r={ex}>{e => <DecisionsExplained ex={e} onPick={pick} />}</Async>
          </Panel>
        </div>
      </div>
    </div>
  )
}

function EvaluationsTab({ id }: { id: string }) {
  const r = useApi(() => api.explain(id, {}), [id])
  return <Async r={r}>{e => <EvaluationsTable rows={e.evaluations} />}</Async>
}

function EquityPanel({ id }: { id: string }) {
  const [every, setEvery] = useState<'minute' | 'day'>('minute')
  const r = useApi(() => api.equity(id, { every }), [id, every])
  const pts = useMemo(() => (r.data?.points ?? []).map(p => ({ t: p.t, v: p.equity })), [r.data])
  return (
    <Panel title="Equity" right={<Seg value={every} options={[{ v: 'minute', label: 'Minute' }, { v: 'day', label: 'Day' }]} onChange={setEvery} />} flush>
      <Async r={r}>{() => pts.length < 1 ? <Empty>No equity snapshots yet.</Empty> : <EquityChart points={pts} daily={every === 'day'} viewKey={`${id}:${every}`} height={240} />}</Async>
    </Panel>
  )
}

export default function Book() {
  const { id = '' } = useParams()
  const r = useApi(() => api.book(id), [id])
  const [tab, setTab] = useState<Tab>('positions')
  const [order, setOrder] = useState<string | null>(null)
  return (
    <div>
      <Async r={r}>{b => {
        const s = b.stats
        return <>
          <div className="page-head">
            <h1><span className="mono">{b.id}</span> {b.title}</h1>
            <Badge>{b.mode}</Badge><Badge>{b.status}</Badge>
            <span className="dim">{b.symbols.join(' ')} · strategy <span className="mono">{b.strategy_id}</span> · since {f.time(b.created_at)}</span>
          </div>
          <div className="tiles">
            <Tile k="Equity" v={f.money(b.equity)} s={`capital ${f.money(b.capital, 0)}`} />
            <Tile k="Day P&L" v={f.pnl(b.day_pnl)} cls={f.signClass(b.day_pnl)} s={f.pct(b.day_pnl_pct)} />
            <Tile k="Total P&L" v={f.pnl(b.total_pnl)} cls={f.signClass(b.total_pnl)} s={f.pct(b.total_pnl_pct)} />
            <Tile k="Cash / positions" v={f.money(b.cash, 0)} s={f.money(b.position_value, 0)} />
            <Tile k="Trades" v={f.count(s.trades)} s={`${s.wins}W ${s.losses}L · ${s.open_trades} open`} />
            <Tile k="Win rate" v={f.frac(s.win_rate)} s={`PF ${f.plain(s.profit_factor)}`} />
            <Tile k="Avg trade" v={f.pnl(s.avg_pnl)} cls={f.signClass(s.avg_pnl)} s={f.bps(s.avg_return_bps)} />
            <Tile k="Best / worst" v={<span className={f.signClass(s.best_pnl)}>{f.pnl(s.best_pnl, 0)}</span>} s={<span className={f.signClass(s.worst_pnl)}>{f.pnl(s.worst_pnl, 0)}</span>} />
            <Tile k="Max drawdown" v={f.pct(s.max_drawdown_pct, 2, false)} />
            <Tile k="Avg slippage" v={f.bps(s.avg_slippage_bps)} s={`fees ${f.money(s.fees)}`} />
          </div>
          <StrategySection id={b.id} symbols={b.symbols} />
          <div className="grid book-grid" style={{ marginBottom: 10 }}>
            <EquityPanel id={b.id} />
            <Panel title="Parameters and limits">
              <div><Chips obj={b.params} /></div>
              <div className="dim" style={{ marginTop: 6 }}>max leverage {b.max_leverage} · max daily loss {b.max_daily_loss_pct}% · max {b.max_orders_per_day} orders/day</div>
              {b.strategy?.description && <div style={{ marginTop: 6 }}>{b.strategy.description}</div>}
              {b.note && <div className="muted" style={{ marginTop: 6 }}>{b.note}</div>}
            </Panel>
          </div>
        </>
      }}</Async>
      {r.data && <section className="panel">
        <Tabs value={tab} onChange={setTab} tabs={[
          { v: 'positions', label: 'Positions' }, { v: 'orders', label: 'Orders' }, { v: 'fills', label: 'Fills' },
          { v: 'trades', label: 'Trades' }, { v: 'decisions', label: 'Decisions' }, { v: 'evaluations', label: 'Evaluations' },
          { v: 'alerts', label: 'Alerts' },
        ]} />
        {tab === 'positions' ? <PositionsTable rows={r.data.positions} /> : tab === 'evaluations' ? <EvaluationsTab id={id} />
          : <BookTab id={id} tab={tab} onOrder={setOrder} />}
      </section>}
      {order && <OrderDrawer id={order} onClose={() => setOrder(null)} />}
    </div>
  )
}
