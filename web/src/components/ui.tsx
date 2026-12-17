import { useEffect, useMemo, useState, type ReactNode } from 'react'
import type { Loaded } from '../hooks'

const BAD = new Set(['error', 'rejected', 'failed', 'blocked', 'closed', 'killed', 'offline', 'expired'])
const WARN = new Set(['warning', 'paused', 'pending', 'partially_filled', 'shadow', 'stale', 'canceled'])
const GOOD = new Set(['active', 'filled', 'done', 'ok', 'paper', 'live', 'open'])

export function Badge({ children, tone }: { children: ReactNode; tone?: 'accent' | 'warn' | 'bad' | 'dim' }) {
  let t = tone
  if (!t && typeof children === 'string') {
    const s = children.toLowerCase()
    t = BAD.has(s) ? 'bad' : WARN.has(s) ? 'warn' : GOOD.has(s) ? 'accent' : undefined
  }
  return <span className={'badge' + (t ? ` b-${t}` : '')}>{children}</span>
}

export const NO_BOOKS = 'No books yet. The trader has not been initialised.'

export function Empty({ children }: { children?: ReactNode }) { return <div className="state">{children ?? 'Nothing here yet.'}</div> }
export function ErrorBox({ error, onRetry }: { error: string; onRetry?: () => void }) {
  return <div className="state err">{error}{onRetry && <> <button className="link" onClick={onRetry}>retry</button></>}</div>
}
export function Loading() { return <div className="state">Loading…</div> }

/** Renders loading / error / content for a useApi result. Errors over stale data keep the data visible. */
export function Async<T>({ r, children }: { r: Loaded<T>; children: (d: T) => ReactNode }) {
  if (r.data !== null) return <>{r.error && <ErrorBox error={r.error} onRetry={r.reload} />}{children(r.data)}</>
  if (r.error) return <ErrorBox error={r.error} onRetry={r.reload} />
  return <Loading />
}

export function Tile({ k, v, s, cls }: { k: string; v: ReactNode; s?: ReactNode; cls?: string }) {
  return <div className="tile"><div className="k">{k}</div><div className={'v ' + (cls ?? '')}>{v}</div>{s !== undefined && <div className="s">{s}</div>}</div>
}

export function Panel({ title, right, children, flush }: { title?: ReactNode; right?: ReactNode; children: ReactNode; flush?: boolean }) {
  return (
    <section className="panel">
      {(title || right) && <div className="ph">{typeof title === 'string' ? <h2>{title}</h2> : title}<div className="grow" />{right}</div>}
      <div className={'pb' + (flush ? ' flush' : '')}>{children}</div>
    </section>
  )
}

export function Seg<T extends string>({ value, options, onChange }: { value: T; options: readonly T[] | { v: T; label: string }[]; onChange: (v: T) => void }) {
  const opts = (options as readonly (T | { v: T; label: string })[]).map(o => (typeof o === 'string' ? { v: o, label: o } : o))
  return <div className="seg" role="group">{opts.map(o => <button key={o.v} className={o.v === value ? 'on' : ''} aria-pressed={o.v === value} onClick={() => onChange(o.v)}>{o.label}</button>)}</div>
}

export function Tabs<T extends string>({ value, tabs, onChange }: { value: T; tabs: { v: T; label: ReactNode }[]; onChange: (v: T) => void }) {
  return <div className="tabs" role="tablist">{tabs.map(t => <button key={t.v} role="tab" aria-selected={t.v === value} className={t.v === value ? 'on' : ''} onClick={() => onChange(t.v)}>{t.label}</button>)}</div>
}

export interface Col<T> {
  key: string; label: ReactNode; num?: boolean; wrap?: boolean
  render?: (r: T) => ReactNode; sort?: (r: T) => number | string | null; cls?: (r: T) => string
}

/** A dense table with click-to-sort headers. */
export function DataTable<T>({ rows, cols, onRow, empty, rowKey, maxHeight }: {
  rows: T[]; cols: Col<T>[]; onRow?: (r: T) => void; empty?: ReactNode; rowKey?: (r: T, i: number) => string | number; maxHeight?: number
}) {
  const [sort, setSort] = useState<{ key: string; dir: 1 | -1 } | null>(null)
  const sorted = useMemo(() => {
    if (!sort) return rows
    const c = cols.find(x => x.key === sort.key)
    if (!c) return rows
    const f = c.sort ?? ((r: T) => (r as Record<string, unknown>)[c.key] as number | string | null)
    return [...rows].sort((a, b) => {
      const x = f(a), y = f(b)
      if (x === y) return 0
      if (x === null || x === undefined) return 1
      if (y === null || y === undefined) return -1
      return (x < y ? -1 : 1) * sort.dir
    })
  }, [rows, cols, sort])
  if (!rows.length) return <Empty>{empty}</Empty>
  return (
    <div className="tbl-wrap" style={maxHeight ? { maxHeight } : undefined}>
      <table className="t">
        <thead><tr>{cols.map(c => (
          <th key={c.key} className={'sortable' + (c.num ? ' num' : '')}
            onClick={() => setSort(s => (s?.key === c.key ? (s.dir === 1 ? { key: c.key, dir: -1 } : null) : { key: c.key, dir: 1 }))}>
            {c.label}{sort?.key === c.key ? (sort.dir === 1 ? ' ▲' : ' ▼') : ''}
          </th>))}</tr></thead>
        <tbody>{sorted.map((r, i) => (
          <tr key={rowKey ? rowKey(r, i) : i} className={onRow ? 'click' : ''} onClick={onRow ? () => onRow(r) : undefined}
            tabIndex={onRow ? 0 : undefined} onKeyDown={onRow ? e => { if (e.key === 'Enter') onRow(r) } : undefined}>
            {cols.map(c => (
              <td key={c.key} className={[c.num ? 'num' : '', c.wrap ? 'wrap' : '', c.cls ? c.cls(r) : ''].join(' ')}>
                {c.render ? c.render(r) : String((r as Record<string, unknown>)[c.key] ?? '–')}
              </td>))}
          </tr>))}</tbody>
      </table>
    </div>
  )
}

export function useEscape(onClose: () => void) {
  useEffect(() => {
    const h = (e: KeyboardEvent) => { if (e.key === 'Escape') onClose() }
    window.addEventListener('keydown', h)
    return () => window.removeEventListener('keydown', h)
  }, [onClose])
}

export function Drawer({ onClose, children }: { onClose: () => void; children: ReactNode }) {
  useEscape(onClose)
  return <><div className="scrim" onClick={onClose} /><aside className="drawer" role="dialog" aria-modal="true">{children}</aside></>
}

export function Confirm({ title, body, confirmLabel, danger, onConfirm, onCancel, busy, error }: {
  title: string; body: ReactNode; confirmLabel: string; danger?: boolean; onConfirm: () => void; onCancel: () => void; busy?: boolean; error?: string | null
}) {
  useEscape(onCancel)
  return (
    <>
      <div className="scrim" onClick={onCancel} />
      <div className="dialog" role="alertdialog" aria-modal="true" aria-label={title}>
        <h3>{title}</h3>
        <div>{body}</div>
        {error && <div className="state err">{error}</div>}
        <div className="row" style={{ justifyContent: 'flex-end' }}>
          <button onClick={onCancel} autoFocus>Cancel</button>
          <button className={danger ? 'danger' : 'primary'} onClick={onConfirm} disabled={busy}>{busy ? 'Sending…' : confirmLabel}</button>
        </div>
      </div>
    </>
  )
}

export function Sparkline({ points, width = 120, height = 28 }: { points: [number, number][]; width?: number; height?: number }) {
  if (points.length < 2) return <svg width={width} height={height} aria-hidden />
  const xs = points.map(p => p[0]), ys = points.map(p => p[1])
  const x0 = Math.min(...xs), x1 = Math.max(...xs), y0 = Math.min(...ys), y1 = Math.max(...ys)
  const sx = (x: number) => (x1 === x0 ? 0 : ((x - x0) / (x1 - x0)) * (width - 2) + 1)
  const sy = (y: number) => (y1 === y0 ? height / 2 : height - 2 - ((y - y0) / (y1 - y0)) * (height - 4))
  const d = points.map((p, i) => `${i ? 'L' : 'M'}${sx(p[0]).toFixed(1)},${sy(p[1]).toFixed(1)}`).join('')
  return <svg width={width} height={height} aria-label="equity today"><path d={d} fill="none" stroke="var(--accent)" strokeWidth="1.3" /></svg>
}

/** Key/value chips for a JSON object (decision inputs, heartbeat info). */
export function Chips({ obj }: { obj: unknown }) {
  if (obj === null || obj === undefined) return <span className="dim">–</span>
  if (typeof obj !== 'object' || Array.isArray(obj)) return <span className="mono">{JSON.stringify(obj)}</span>
  return <>{Object.entries(obj as Record<string, unknown>).map(([k, v]) => (
    <span className="chip" key={k}><b>{k}</b><span className="mono">{typeof v === 'number' ? fmtChip(v) : typeof v === 'string' ? v : JSON.stringify(v)}</span></span>
  ))}</>
}
function fmtChip(v: number): string {
  if (Number.isInteger(v)) return String(v)
  const a = Math.abs(v)
  return a >= 100 ? v.toFixed(2) : a >= 1 ? v.toFixed(3) : v.toPrecision(3)
}
