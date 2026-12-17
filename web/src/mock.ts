// Small hand-written fixtures, used only with `?mock=1`. Add `&empty=1` to see the "no books" state.
import type {
  AlertRow, Bars, Heartbeat, BookDetail, BookSummary, ControlRow, DataHealth, DecisionRow, Execution, FillRow, Health, List, OrderDetail,
  OrderRow, Overview, Research, SavedQueryRow, SqlExample, SqlResult, SqlSchema, SqlTarget, SymbolInfo, TradeRow,
} from './api'

const empty = new URLSearchParams(window.location.search).get('empty') === '1'
const now = new Date()
const iso = (d: Date) => d.toISOString().replace(/\.\d{3}Z$/, 'Z')
const minsAgo = (m: number) => iso(new Date(now.getTime() - m * 60000))
const T0 = Math.floor(now.getTime() / 60000) * 60 - 390 * 60

function bars(n: number, step: number, start: number, p0: number): Bars['bars'] {
  let p = p0, seed = 7
  const rnd = () => ((seed = (seed * 16807) % 2147483647) / 2147483647) - 0.5
  return Array.from({ length: n }, (_, i) => {
    const o = p, c = p * (1 + rnd() * 0.004), h = Math.max(o, c) * (1 + Math.abs(rnd()) * 0.002), l = Math.min(o, c) * (1 - Math.abs(rnd()) * 0.002)
    p = c
    return { t: start + i * step, o, h, l, c, v: Math.round(20000 + Math.abs(rnd()) * 80000), vw: (o + c) / 2 }
  })
}
const B1 = bars(390, 60, T0, 512)
const spark = (base: number): [number, number][] => B1.filter((_, i) => i % 5 === 0).map(b => [b.t, base + (b.c - 512) * 40])

const pos = (book: string, sym: string, q: number, avg: number, last: number) => ({
  book_id: book, symbol: sym, qty: q, avg_price: avg, realized_pnl: 12.5, updated_at: minsAgo(30),
  last_price: last, market_value: q * last, unrealized_pnl: q * (last - avg),
})
function summary(id: string, title: string, sym: string, mode: string, status: string, eq: number, dp: number): BookSummary {
  return {
    id, strategy_id: id + '_strat', title, symbols: [sym], mode, status, capital: 30000, cash: eq - 10000, position_value: 10000, equity: eq,
    equity_ts: minsAgo(1), day_pnl: dp, day_pnl_pct: (dp / (eq - dp)) * 100, total_pnl: eq - 30000, total_pnl_pct: ((eq - 30000) / 30000) * 100,
    realized_pnl: 220, orders_today: 4, fills_today: 3, trades_total: 41, win_rate: 0.54,
    positions: status === 'active' ? [pos(id, sym, 19, 510.2, B1[B1.length - 1].c)] : [], spark: spark(eq - dp),
  }
}
const BOOKS: BookSummary[] = empty ? [] : [
  summary('nam', 'Noise-area momentum', 'SPY', 'paper', 'active', 30412.5, 182.3),
  summary('orb', 'Opening range breakout', 'QQQ', 'paper', 'active', 29880.1, -64.9),
  summary('rsi2', 'RSI(2) mean reversion', 'IWM', 'shadow', 'paused', 30020, 0),
]
const ALERTS: AlertRow[] = empty ? [] : [
  { id: 3, ts: minsAgo(12), level: 'warning', book_id: 'orb', kind: 'risk_block', message: 'Order blocked: daily order limit of 200 reached.', acked: 0 },
  { id: 2, ts: minsAgo(80), level: 'info', book_id: null, kind: 'trader', message: 'Trader started.', acked: 0 },
  { id: 1, ts: minsAgo(60 * 26), level: 'error', book_id: null, kind: 'data_gap', message: 'No bars for IWM for 6 minutes.', acked: 1 },
]
const HB: Heartbeat[] = empty ? [] : [
  { name: 'trader', ts: minsAgo(0.3), age_s: 18, info: { loop: 4411, books: 3 } },
  { name: 'feed', ts: minsAgo(0.1), age_s: 6, info: { symbols: 3 } },
  { name: 'api', ts: minsAgo(0), age_s: 1, info: null },
]
const ORDERS: OrderRow[] = BOOKS.length ? [0, 1, 2, 3].map(i => ({
  id: `nam-${iso(now).slice(0, 10).replace(/-/g, '')}-${4 - i}`, book_id: 'nam', decision_id: 100 + i, broker_order_id: 'b1f3e9a0-' + i, symbol: 'SPY',
  side: i % 2 ? 'sell' : 'buy', qty: 19, type: 'market', limit_price: null, stop_price: null, tif: 'day', status: i === 3 ? 'rejected' : 'filled',
  created_at: minsAgo(30 + 60 * i), submitted_at: minsAgo(30 + 60 * i), updated_at: minsAgo(29 + 60 * i), filled_qty: i === 3 ? 0 : 19,
  filled_avg_price: i === 3 ? null : 511 + i, ref_price: 511 + i - 0.02, ref_bid: 510.99, ref_ask: 511.01, reason: i === 3 ? 'insufficient buying power' : null,
})) : []
const FILLS: FillRow[] = ORDERS.filter(o => o.status === 'filled').map((o, i) => ({
  id: 50 - i, order_id: o.id, book_id: o.book_id, broker_exec_id: 'ex' + i, ts: o.updated_at ?? o.created_at, symbol: o.symbol, side: o.side,
  qty: o.qty, price: o.filled_avg_price ?? 0, fee: 0, ref_price: o.ref_price, slippage_bps: [0.8, -0.3, 1.9][i] ?? 0.5,
}))
const DECISIONS: DecisionRow[] = BOOKS.length ? [0, 1, 2].map(i => ({
  id: 100 + i, book_id: 'nam', ts: minsAgo(30 + 60 * i), bar_ts: minsAgo(31 + 60 * i), symbol: 'SPY', target_exposure: i % 2 ? 0 : 0.33, target_qty: i % 2 ? 0 : 19,
  price: 511 + i, reason: i % 2 ? 'Price fell back inside the noise area: exit.' : 'Close 511.40 broke above the upper bound 511.10: go long one third.',
  inputs: { ub: 511.1, lb: 507.3, vwap: 509.8, sigma: 0.0041, rsi: 61.2 },
})) : []
const TRADES: TradeRow[] = BOOKS.length ? [
  { id: 9, book_id: 'nam', symbol: 'SPY', side: 'long', qty: 19, entry_ts: minsAgo(30), entry_price: 511.4, exit_ts: null, exit_price: null, pnl: null, return_bps: null, entry_decision_id: 100, exit_decision_id: null },
  { id: 8, book_id: 'nam', symbol: 'SPY', side: 'long', qty: 19, entry_ts: minsAgo(150), entry_price: 509.1, exit_ts: minsAgo(90), exit_price: 512.0, pnl: 55.1, return_bps: 57, entry_decision_id: 98, exit_decision_id: 101 },
] : []
const list = <T,>(rows: T[]): List<T> => ({ rows, total: rows.length })

function barsFor(params: URLSearchParams): Bars {
  const tf = (params.get('tf') ?? '1Min') as Bars['tf']
  const daily = tf === '1D'
  const step = { '1Min': 60, '5Min': 300, '15Min': 900, '1H': 3600, '1D': 86400 }[tf]
  const b = daily ? bars(500, 86400, Math.floor(now.getTime() / 86400000) * 86400 - 500 * 86400, 380) : tf === '1Min' ? B1 : bars(300, step, T0 - 300 * step + 390 * 60, 505)
  const withBook = !!params.get('book') && !daily
  const at = (k: number) => b[Math.max(0, b.length - k)].t
  return {
    symbol: params.get('symbol') ?? 'SPY', tf, bars: b,
    markers: withBook ? {
      fills: [{ t: at(150), ts: minsAgo(150), side: 'buy', qty: 19, price: 509.1, order_id: 'nam-1', book_id: 'nam', slippage_bps: 0.8 },
        { t: at(90), ts: minsAgo(90), side: 'sell', qty: 19, price: 512, order_id: 'nam-2', book_id: 'nam', slippage_bps: -0.3 },
        { t: at(30), ts: minsAgo(30), side: 'buy', qty: 19, price: 511.4, order_id: 'nam-3', book_id: 'nam', slippage_bps: 1.9 }],
      trades: [{ id: 8, side: 'long', qty: 19, entry_t: at(150), entry_price: 509.1, exit_t: at(90), exit_price: 512, pnl: 55.1, return_bps: 57, book_id: 'nam' },
        { id: 9, side: 'long', qty: 19, entry_t: at(30), entry_price: 511.4, exit_t: null, exit_price: null, pnl: null, return_bps: null, book_id: 'nam' }],
      decisions: [],
    } : { fills: [], trades: [], decisions: [] },
    lines: withBook ? {
      ub: b.map(x => ({ t: x.t, v: x.c * 1.002 })), lb: b.map(x => ({ t: x.t, v: x.c * 0.996 })),
      rsi: b.map((x, i) => ({ t: x.t, v: 50 + 30 * Math.sin(i / 15) })),
    } : {},
    spikes: daily ? [{ t: b[420].t, date: '2025-04-09', ret_1d: 0.105, rel_volume: 3.2 }] : [],
    actions: daily ? [{ t: b[300].t, date: '2024-12-20', type: 'dividend', text: 'Cash dividend 1.97' }] : [],
  }
}

const RESEARCH: Research = {
  comparison: '# Strategy comparison\n\n| strategy | CAGR | Sharpe | max DD |\n|---|---:|---:|---:|\n| noise-area | 11.2% | 1.31 | -9.8% |\n| orb | 6.4% | 0.82 | -14.1% |\n\nAt **1x costs**, 2016-2022.',
  reports: [
    { path: 'intraday/SUMMARY.md', dir: 'intraday', title: 'Intraday summary', kind: 'summary' },
    { path: 'intraday/trials.md', dir: 'intraday', title: 'Trials', kind: 'trials' },
    { path: 'momentum/report.md', dir: 'momentum', title: 'Momentum report', kind: 'report' },
  ],
  images: [{ path: 'intraday/equity.png', dir: 'intraday' }],
}

const TABLES = ['strategy', 'book', 'decision', 'order_', 'order_event', 'fill', 'cash_ledger', 'position', 'trade', 'equity_snapshot', 'reconciliation', 'alert', 'heartbeat', 'control', 'saved_query']
const SCHEMA: SqlSchema = {
  target: 'duckdb',
  tables: [
    { schema: 'main', name: 'bars_1min', kind: 'view', rows: null, note: 'Filter on symbol.', columns: [{ name: 'symbol', type: 'VARCHAR' }, { name: 'timestamp', type: 'TIMESTAMP WITH TIME ZONE' }, { name: 'open', type: 'DOUBLE' }, { name: 'high', type: 'DOUBLE' }, { name: 'low', type: 'DOUBLE' }, { name: 'close', type: 'DOUBLE' }, { name: 'volume', type: 'BIGINT' }] },
    { schema: 'main', name: 'securities', kind: 'view', rows: 11873, note: null, columns: [{ name: 'symbol', type: 'VARCHAR' }, { name: 'name', type: 'VARCHAR' }] },
    ...TABLES.map(n => ({ schema: 'live', name: n, kind: 'table' as const, rows: n === 'fill' ? 3 : 10, note: null, columns: [{ name: 'id', type: 'INTEGER' }, { name: 'ts', type: 'VARCHAR' }, { name: 'book_id', type: 'VARCHAR' }] })),
  ],
}
const EXAMPLES: SqlExample[] = [
  { id: 1, title: 'All books', level: 1, target: 'duckdb', sql: 'SELECT * FROM live.book;', note: 'SELECT and FROM.' },
  { id: 2, title: 'Fills per book', level: 2, target: 'duckdb', sql: 'SELECT book_id, count(*) AS fills, avg(slippage_bps) AS slip\nFROM live.fill\nGROUP BY book_id\nORDER BY fills DESC;', note: 'GROUP BY with aggregates.' },
  { id: 3, title: 'Daily returns of SPY', level: 4, target: 'duckdb', sql: "SELECT timestamp::DATE AS d, close / lag(close) OVER (ORDER BY timestamp) - 1 AS ret\nFROM bars_1day WHERE symbol = 'SPY'\nORDER BY d DESC LIMIT 20;", note: 'A window function: lag().' },
  { id: 4, title: 'Top fills (T-SQL)', level: 1, target: 'mssql', sql: 'SELECT TOP 20 * FROM fill ORDER BY ts DESC;', note: 'TOP instead of LIMIT.' },
]
let SAVED: SavedQueryRow[] = [{ id: 1, name: 'my slippage', sql: 'SELECT avg(slippage_bps) FROM live.fill;', note: null, created_at: minsAgo(500), updated_at: minsAgo(500) }]
const CONTROLS: ControlRow[] = BOOKS.length ? [{ id: 2, ts: minsAgo(40), book_id: 'rsi2', action: 'pause', status: 'done', done_at: minsAgo(39), note: 'manual' }] : []

function sqlRun(body: { sql: string; target: string }): SqlResult {
  if (/\berror\b/i.test(body.sql)) throw new Error('Parser Error: syntax error at or near "error"')
  const n = /\bbig\b/i.test(body.sql) ? 5000 : 40
  return {
    columns: [{ name: 'id', type: 'INTEGER' }, { name: 'ts', type: 'VARCHAR' }, { name: 'symbol', type: 'VARCHAR' }, { name: 'price', type: 'DOUBLE' }, { name: 'note', type: 'VARCHAR' }],
    rows: Array.from({ length: n }, (_, i) => [i + 1, minsAgo(i), ['SPY', 'QQQ', 'IWM'][i % 3], 500 + Math.sin(i) * 10, i % 4 ? 'x'.repeat(i % 7) : null]),
    row_count: n, truncated: n === 5000, elapsed_ms: 12.4, target: body.target,
  }
}

export async function mockRequest(method: string, path: string, body: unknown): Promise<unknown> {
  await new Promise(r => setTimeout(r, 120))
  const u = new URL(path, 'http://x')
  const p = u.pathname, q = u.searchParams
  const health: Health = { now: iso(new Date()), db: { dialect: 'sqlite', ok: true, name: 'mock' }, token_required: false, version: 'mock' }
  const tot = BOOKS.reduce((a, b) => a + (b.equity ?? 0), 0)
  if (p === '/api/health') return health
  if (p === '/api/version') return { now: iso(new Date()), stamp: 'm' + Math.floor(Date.now() / 30000) }
  if (p === '/api/overview') {
    const o: Overview = {
      now: iso(now), account: BOOKS.length ? { ts: minsAgo(1), equity: 100312.6, cash: 70312.6, position_value: 30000 } : null,
      totals: { capital: 30000 * BOOKS.length, equity: tot, day_pnl: BOOKS.length ? 117.4 : 0, day_pnl_pct: BOOKS.length ? 0.13 : null, total_pnl: tot - 30000 * BOOKS.length, total_pnl_pct: BOOKS.length ? 0.35 : null, open_positions: BOOKS.length ? 2 : 0, orders_today: BOOKS.length ? 8 : 0, fills_today: BOOKS.length ? 6 : 0, trades_today: BOOKS.length ? 2 : 0 },
      books: BOOKS, alerts: ALERTS, heartbeats: HB, market: { session_date: iso(now).slice(0, 10), is_open: true },
    }
    return o
  }
  if (p === '/api/books') return BOOKS
  let m = p.match(/^\/api\/books\/([^/]+)\/equity$/)
  if (m) {
    const daily = q.get('every') === 'day'
    return { points: daily ? Array.from({ length: 60 }, (_, i) => ({ t: T0 - (60 - i) * 86400, ts: '', equity: 30000 + i * 8 + Math.sin(i) * 90, cash: 0, position_value: 0 })) : B1.map(b => ({ t: b.t, ts: '', equity: 30230 + (b.c - 512) * 40, cash: 0, position_value: 0 })) }
  }
  m = p.match(/^\/api\/books\/([^/]+)$/)
  if (m) {
    const b = BOOKS.find(x => x.id === m![1])
    if (!b) throw new Error(`No book ${m[1]}.`)
    const d: BookDetail = { ...b, params: { k: 1, vol_window: 14, target_vol: 0.02 }, max_leverage: 1, max_daily_loss_pct: 3, max_orders_per_day: 200, created_at: minsAgo(9000), note: null,
      strategy: { id: b.strategy_id, title: b.title, description: 'Mock strategy.', module: 'trading_lab.strategies.x', research_ref: 'intraday' },
      stats: { trades: 41, open_trades: 1, wins: 22, losses: 18, win_rate: 0.55, avg_pnl: 6.1, avg_return_bps: 4.2, best_pnl: 180, worst_pnl: -121, profit_factor: 1.31, avg_slippage_bps: 0.9, max_drawdown_pct: -2.4, fees: 0 } }
    return d
  }
  const byBook = <T extends { book_id: string | null }>(rows: T[]) => list(q.get('book') ? rows.filter(r => r.book_id === q.get('book')) : rows)
  if (p === '/api/orders') return byBook(ORDERS)
  m = p.match(/^\/api\/orders\/(.+)$/)
  if (m) {
    const o = ORDERS.find(x => x.id === decodeURIComponent(m![1])) ?? ORDERS[0]
    const d: OrderDetail = { order: o, events: [{ id: 1, order_id: o.id, ts: o.created_at, event: 'created', status: 'new', payload: null }, { id: 2, order_id: o.id, ts: o.updated_at ?? o.created_at, event: o.status === 'filled' ? 'fill' : 'rejected', status: o.status, payload: { qty: '19', price: '511.02' } }], fills: FILLS.filter(f => f.order_id === o.id), decision: DECISIONS[0] ?? null }
    return d
  }
  if (p === '/api/fills') return byBook(FILLS)
  if (p === '/api/trades') return byBook(TRADES)
  if (p === '/api/decisions') return byBook(DECISIONS)
  if (p === '/api/alerts') return byBook(ALERTS)
  if (p === '/api/positions') return byBook(BOOKS.flatMap(b => b.positions))
  if (p === '/api/bars') return barsFor(q)
  if (p === '/api/symbols') {
    const all: SymbolInfo[] = [['SPY', 'SPDR S&P 500 ETF'], ['SPOT', 'Spotify'], ['QQQ', 'Invesco QQQ'], ['IWM', 'iShares Russell 2000'], ['AAPL', 'Apple Inc.']].map(([s, n], i) => ({ symbol: s, sid: i, name: n, exchange: 'ARCA', first_date: '2016-01-04', last_date: '2026-12-07', has_1min: true, in_books: s === 'SPY' ? ['nam'] : [] }))
    const t = (q.get('q') ?? '').toUpperCase()
    return all.filter(s => s.symbol.startsWith(t) || (s.name ?? '').toUpperCase().includes(t))
  }
  if (p === '/api/research') return RESEARCH
  if (p === '/api/research/file') return `# ${q.get('path')}\n\nSome text with a table:\n\n| a | b |\n|---|---:|\n| x | 1.25 |\n\n![chart](equity.png)\n`
  if (p === '/api/execution') {
    const e: Execution = { summary: { fills: FILLS.length, avg_slippage_bps: 0.8, median_slippage_bps: 0.8, total_cost: 1.92 },
      by_book: BOOKS.length ? [{ book_id: 'nam', fills: 3, avg_slippage_bps: 0.8, cost: 1.92 }] : [],
      by_hour: BOOKS.length ? [9, 10, 11, 12, 13, 14, 15].map(h => ({ hour_ny: h, fills: h % 3 + 1, avg_slippage_bps: Math.sin(h) * 2 })) : [],
      by_side: BOOKS.length ? [{ side: 'buy', fills: 2, avg_slippage_bps: 1.3 }, { side: 'sell', fills: 1, avg_slippage_bps: -0.3 }] : [], fills: FILLS }
    return e
  }
  if (p === '/api/data-health') {
    const d: DataHealth = { now: iso(now), datasets: [{ name: 'bars 1Min', path: 'bars/1Min/raw', files: 41210, size_mb: 18034, newest: minsAgo(900) }, { name: 'live bars', path: 'live/bars/1Min', files: 3, size_mb: 1.2, newest: minsAgo(1) }],
      last_bars: ['SPY', 'QQQ', 'IWM'].map((s, i) => ({ symbol: s, tf: '1Min', last_ts: minsAgo(i * 4), age_min: i * 4 })), heartbeats: HB,
      tables: TABLES.map(n => ({ name: n, rows: BOOKS.length ? 10 : 0 })), reconciliation: BOOKS.length ? [{ id: 1, ts: minsAgo(5), symbol: 'SPY', books_qty: 19, broker_qty: 19, diff: 0, ok: 1 }] : [], disk: { data_gb: 21.3 } }
    return d
  }
  if (p === '/api/controls') return CONTROLS
  if (p === '/api/control' && method === 'POST') {
    const b = body as { action: string; book_id: string | null; note: string }
    const row: ControlRow = { id: CONTROLS.length + 10, ts: iso(new Date()), book_id: b.book_id, action: b.action, status: 'pending', done_at: null, note: b.note }
    CONTROLS.unshift(row)
    return row
  }
  if (p === '/api/sql/targets') { const t: SqlTarget[] = [{ id: 'duckdb', label: 'DuckDB (Parquet + live)', dialect: 'duckdb', available: true }, { id: 'mssql', label: 'SQL Server (live)', dialect: 'sqlite', available: true }]; return t }
  if (p === '/api/sql/schema') return { ...SCHEMA, target: q.get('target') ?? 'duckdb' }
  if (p === '/api/sql/examples') return EXAMPLES
  if (p === '/api/sql' && method === 'POST') return sqlRun(body as { sql: string; target: string })
  if (p === '/api/sql/saved') {
    if (method === 'POST') { const b = body as { name: string; sql: string; note: string }; const r = { id: Date.now(), ...b, created_at: iso(new Date()), updated_at: iso(new Date()) }; SAVED = [r, ...SAVED]; return r }
    return SAVED
  }
  m = p.match(/^\/api\/sql\/saved\/(\d+)$/)
  if (m) {
    const id = Number(m[1])
    if (method === 'DELETE') { SAVED = SAVED.filter(s => s.id !== id); return { ok: true } }
    const b = body as { name: string; sql: string; note: string }
    SAVED = SAVED.map(s => (s.id === id ? { ...s, ...b, updated_at: iso(new Date()) } : s))
    return SAVED.find(s => s.id === id)
  }
  throw new Error(`mock: no fixture for ${method} ${p}`)
}
