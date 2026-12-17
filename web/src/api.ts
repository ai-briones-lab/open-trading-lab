// Typed client for the dashboard API (src/trading_lab/live/api.py).
// All URLs are relative. With `?mock=1` in the page URL, requests go to the hand-written fixtures in mock.ts.

export type Json = null | boolean | number | string | Json[] | { [k: string]: Json }
export type JsonObject = { [k: string]: Json }

export interface List<T> { rows: T[]; total: number }

// ---- table rows (schema.py) ----
export interface StrategyRow { id: string; title: string; description: string | null; module: string | null; research_ref: string | null }
export interface BookRow {
  id: string; strategy_id: string; title: string; symbols: string[]; params: JsonObject; mode: string; status: string
  capital: number; max_leverage: number; max_daily_loss_pct: number; max_orders_per_day: number; created_at: string; note: string | null
}
export interface DecisionRow {
  id: number; book_id: string; ts: string; bar_ts: string | null; symbol: string; target_exposure: number | null
  target_qty: number | null; price: number | null; reason: string | null; inputs: JsonObject | null
}
export interface OrderRow {
  id: string; book_id: string; decision_id: number | null; broker_order_id: string | null; symbol: string; side: string; qty: number
  type: string; limit_price: number | null; stop_price: number | null; tif: string; status: string; created_at: string
  submitted_at: string | null; updated_at: string | null; filled_qty: number; filled_avg_price: number | null
  ref_price: number | null; ref_bid: number | null; ref_ask: number | null; reason: string | null
}
export interface OrderEventRow { id: number; order_id: string; ts: string; event: string; status: string | null; payload: Json }
export interface FillRow {
  id: number; order_id: string; book_id: string; broker_exec_id: string | null; ts: string; symbol: string; side: string
  qty: number; price: number; fee: number; ref_price: number | null; slippage_bps: number | null
}
export interface PositionRow { book_id: string; symbol: string; qty: number; avg_price: number | null; realized_pnl: number; updated_at: string }
export interface PositionLive extends PositionRow { last_price: number | null; market_value: number | null; unrealized_pnl: number | null }
export interface TradeRow {
  id: number; book_id: string; symbol: string; side: string; qty: number; entry_ts: string; entry_price: number
  exit_ts: string | null; exit_price: number | null; pnl: number | null; return_bps: number | null
  entry_decision_id: number | null; exit_decision_id: number | null
}
export interface ReconciliationRow { id: number; ts: string; symbol: string; books_qty: number; broker_qty: number; diff: number; ok: number }
export interface AlertRow { id: number; ts: string; level: string; book_id: string | null; kind: string; message: string; acked: number }
export interface ControlRow { id: number; ts: string; book_id: string | null; action: string; status: string; done_at: string | null; note: string | null }
export interface SavedQueryRow { id: number; name: string; sql: string; note: string | null; created_at: string; updated_at: string }

// ---- composite shapes ----
export interface Health { now: string; db: { dialect: string; ok: boolean; name: string }; token_required: boolean; version: string }
export interface Version { now: string; stamp: string }
export interface Heartbeat { name: string; ts: string; age_s: number; info: Json }

export interface BookSummary {
  id: string; strategy_id: string; title: string; symbols: string[]; mode: string; status: string
  capital: number; cash: number | null; position_value: number | null; equity: number | null; equity_ts: string | null
  day_pnl: number | null; day_pnl_pct: number | null; total_pnl: number | null; total_pnl_pct: number | null
  realized_pnl: number | null; orders_today: number; fills_today: number; trades_total: number; win_rate: number | null
  positions: PositionLive[]; spark: [number, number][]
}
export interface BookStats {
  trades: number; open_trades: number; wins: number; losses: number; win_rate: number | null; avg_pnl: number | null
  avg_return_bps: number | null; best_pnl: number | null; worst_pnl: number | null; profit_factor: number | null
  avg_slippage_bps: number | null; max_drawdown_pct: number | null; fees: number | null
}
export interface BookDetail extends BookSummary {
  params: JsonObject; max_leverage: number; max_daily_loss_pct: number; max_orders_per_day: number
  created_at: string; note: string | null; strategy: StrategyRow | null; stats: BookStats
}
export interface Overview {
  now: string
  account: { ts: string; equity: number; cash: number; position_value: number } | null
  totals: {
    capital: number; equity: number; day_pnl: number; day_pnl_pct: number | null; total_pnl: number; total_pnl_pct: number | null
    open_positions: number; orders_today: number; fills_today: number; trades_today: number
  }
  books: BookSummary[]; alerts: AlertRow[]; heartbeats: Heartbeat[]; market: { session_date: string; is_open: boolean }
}
export interface EquityPoint { t: number; ts: string; equity: number; cash: number; position_value: number }
export interface OrderDetail { order: OrderRow; events: OrderEventRow[]; fills: FillRow[]; decision: DecisionRow | null }

export type Timeframe = '1Min' | '5Min' | '15Min' | '1H' | '1D'
export interface Bar { t: number; o: number; h: number; l: number; c: number; v: number; vw: number | null }
export interface FillMarker { t: number; ts: string; side: string; qty: number; price: number; order_id: string; book_id: string; slippage_bps: number | null }
export interface TradeMarker {
  id: number; side: string; qty: number; entry_t: number; entry_price: number; exit_t: number | null
  exit_price: number | null; pnl: number | null; return_bps: number | null; book_id: string
}
export interface DecisionMarker { t: number; ts: string; target_exposure: number | null; target_qty: number | null; price: number | null; reason: string | null; book_id: string }
export interface Bars {
  symbol: string; tf: Timeframe; bars: Bar[]
  markers: { fills: FillMarker[]; trades: TradeMarker[]; decisions: DecisionMarker[] }
  lines: Record<string, { t: number; v: number }[]>
  spikes: { t: number; date: string; ret_1d: number; rel_volume: number | null }[]
  actions: { t: number; date: string; type: string; text: string }[]
}
export interface Pt { t: number; v: number }
export type IndicatorPane = 'price' | 'osc' | 'bp' | 'pct'
export interface GuideIndicator { key: string; label: string; pane: IndicatorPane; meaning: string; formula: string }
export interface StrategyGuide {
  title: string; summary: string; rule: string[]; indicators: GuideIndicator[]; params: JsonObject
  source: { paper: string | null; research: string | null; module: string | null; description: string | null }
}
export interface ExplainNow {
  t: number; bar: string; asof: string; complete: boolean; price: number | null; vwap: number | null
  target: number; position_qty: number; position_exposure: number
  values: Record<string, number | null>; sentence: string; triggers: string[]
}
export interface EvaluationRow { ts: string | null; bar_ts: string | null; t: number; symbol: string | null; exposure: number | null; reason: string | null; inputs: JsonObject }
export interface Explain {
  book_id: string; strategy_id: string; symbol: string; day: string | null; days: { prev: string | null; next: string | null }
  guide: StrategyGuide | null; series: Record<string, Pt[]>; levels: Record<string, number[]>
  target: Pt[]; actual: Pt[]; decisions: (DecisionRow & { t: number })[]; evaluations: EvaluationRow[]
  now: ExplainNow | null; checks: number[]
}
export interface SymbolInfo {
  symbol: string; sid: string | number | null; name: string | null; exchange: string | null
  first_date: string | null; last_date: string | null; has_1min: boolean; in_books: string[] | boolean
}
export interface Research {
  comparison: string | null
  reports: { path: string; dir: string; title: string; kind: 'summary' | 'report' | 'trials' | 'other' }[]
  images: { path: string; dir: string }[]
}
export interface Execution {
  summary: { fills: number; avg_slippage_bps: number | null; median_slippage_bps: number | null; total_cost: number | null }
  by_book: { book_id: string; fills: number; avg_slippage_bps: number | null; cost: number | null }[]
  by_hour: { hour_ny: number; fills: number; avg_slippage_bps: number | null }[]
  by_side: { side: string; fills: number; avg_slippage_bps: number | null; cost?: number | null }[]
  fills: FillRow[]
}
export interface DataHealth {
  now: string
  datasets: { name: string; path: string; files: number | null; size_mb: number | null; newest: string | null }[]
  last_bars: { symbol: string; tf: string; last_ts: string | null; age_min: number | null }[]
  heartbeats: Heartbeat[]; tables: { name: string; rows: number | null }[]
  reconciliation: ReconciliationRow[]; disk: { data_gb: number | null }
}
export type ControlAction = 'pause' | 'resume' | 'flatten' | 'kill'

export type SqlTargetId = 'duckdb' | 'mssql'
export interface SqlTarget { id: SqlTargetId; label: string; dialect: string; available: boolean }
export interface SqlResult {
  columns: { name: string; type: string }[]; rows: Json[][]; row_count: number; truncated: boolean; elapsed_ms: number; target: string
}
export interface SqlSchema {
  target: string
  tables: { schema: string; name: string; kind: 'table' | 'view'; rows: number | null; note: string | null; columns: { name: string; type: string }[] }[]
}
export interface SqlExample { id: string | number; title: string; level: number; target: string; sql: string; note: string | null }

// ---- transport ----
export class ApiError extends Error {
  constructor(public status: number, message: string) { super(message) }
}

export const isMock = (): boolean => new URLSearchParams(window.location.search).get('mock') === '1'

const TOKEN_KEY = 'tl.token'
export const getToken = (): string | null => localStorage.getItem(TOKEN_KEY)
export const setToken = (t: string | null): void => { if (t) localStorage.setItem(TOKEN_KEY, t); else localStorage.removeItem(TOKEN_KEY) }

let tokenRequired = false
export const setTokenRequired = (v: boolean): void => { tokenRequired = v }

export type Query = Record<string, string | number | boolean | null | undefined>
export function qs(q?: Query): string {
  if (!q) return ''
  const p = new URLSearchParams()
  for (const [k, v] of Object.entries(q)) if (v !== undefined && v !== null && v !== '') p.set(k, String(v))
  const s = p.toString()
  return s ? `?${s}` : ''
}

async function request<T>(method: string, path: string, body?: unknown): Promise<T> {
  if (isMock()) {
    const { mockRequest } = await import('./mock')
    return mockRequest(method, path, body) as Promise<T>
  }
  const headers: Record<string, string> = { Accept: 'application/json' }
  if (body !== undefined) headers['Content-Type'] = 'application/json'
  if (method !== 'GET') {
    let tok = getToken()
    if (tokenRequired && !tok) {
      tok = window.prompt('This server needs an access token for changes (X-Token). It is kept in this browser.')
      if (tok) setToken(tok)
    }
    if (tok) headers['X-Token'] = tok
  }
  let res: Response
  try {
    res = await fetch(path, { method, headers, body: body === undefined ? undefined : JSON.stringify(body) })
  } catch {
    throw new ApiError(0, 'The server cannot be reached.')
  }
  if (!res.ok) {
    let msg = `${res.status} ${res.statusText}`
    try {
      const j = await res.json()
      if (j && typeof j.detail === 'string') msg = j.detail
      else if (j && j.detail) msg = JSON.stringify(j.detail)
    } catch { /* not json */ }
    if (res.status === 401 || res.status === 403) setToken(null)
    throw new ApiError(res.status, msg)
  }
  const ct = res.headers.get('content-type') ?? ''
  return (ct.includes('json') ? res.json() : res.text()) as Promise<T>
}

export const get = <T>(path: string, q?: Query): Promise<T> => request<T>('GET', path + qs(q))

export const api = {
  health: () => get<Health>('/api/health'),
  version: () => get<Version>('/api/version'),
  overview: () => get<Overview>('/api/overview'),
  books: (status?: string) => get<BookSummary[]>('/api/books', { status }),
  book: (id: string) => get<BookDetail>(`/api/books/${encodeURIComponent(id)}`),
  explain: (id: string, q: Query) => get<Explain>(`/api/books/${encodeURIComponent(id)}/explain`, q),
  equity: (id: string, q: Query) => get<{ points: EquityPoint[] }>(`/api/books/${encodeURIComponent(id)}/equity`, q),
  orders: (q: Query) => get<List<OrderRow>>('/api/orders', q),
  order: (id: string) => get<OrderDetail>(`/api/orders/${encodeURIComponent(id)}`),
  fills: (q: Query) => get<List<FillRow>>('/api/fills', q),
  trades: (q: Query) => get<List<TradeRow>>('/api/trades', q),
  decisions: (q: Query) => get<List<DecisionRow>>('/api/decisions', q),
  alerts: (q: Query) => get<List<AlertRow>>('/api/alerts', q),
  positions: (q: Query) => get<List<PositionRow>>('/api/positions', q),
  bars: (q: Query) => get<Bars>('/api/bars', q),
  symbols: (q: string, limit = 20) => get<SymbolInfo[]>('/api/symbols', { q, limit }),
  research: () => get<Research>('/api/research'),
  researchFile: (path: string) => get<string>('/api/research/file', { path }),
  execution: (q: Query) => get<Execution>('/api/execution', q),
  dataHealth: () => get<DataHealth>('/api/data-health'),
  controls: (limit = 100) => get<ControlRow[] | List<ControlRow>>('/api/controls', { limit }),
  control: (action: ControlAction, book_id: string | null, note: string) => request<ControlRow>('POST', '/api/control', { action, book_id, note }),
  sqlTargets: () => get<SqlTarget[]>('/api/sql/targets'),
  sql: (sql: string, target: SqlTargetId, limit?: number) => request<SqlResult>('POST', '/api/sql', { sql, target, limit }),
  sqlSchema: (target: SqlTargetId) => get<SqlSchema>('/api/sql/schema', { target }),
  sqlExamples: () => get<SqlExample[]>('/api/sql/examples'),
  saved: () => get<SavedQueryRow[] | List<SavedQueryRow>>('/api/sql/saved'),
  saveQuery: (name: string, sql: string, note: string) => request<SavedQueryRow>('POST', '/api/sql/saved', { name, sql, note }),
  updateQuery: (id: number, name: string, sql: string, note: string) => request<SavedQueryRow>('PUT', `/api/sql/saved/${id}`, { name, sql, note }),
  deleteQuery: (id: number) => request<unknown>('DELETE', `/api/sql/saved/${id}`),
}

/** Lists may arrive as `{rows,total}` (contract) or a bare array; accept both. */
export function rowsOf<T>(x: T[] | List<T> | null | undefined): T[] {
  if (!x) return []
  return Array.isArray(x) ? x : x.rows ?? []
}

export const researchFileUrl = (path: string): string => (isMock() ? '' : `/api/research/file${qs({ path })}`)
