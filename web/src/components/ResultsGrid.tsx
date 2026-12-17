import { useEffect, useMemo, useRef, useState } from 'react'
import type { Json, SqlResult } from '../api'
import { isNumberType } from '../format'

const ROW_H = 22
const HEAD_H = 26
const OVERSCAN = 20

export function cellText(v: Json): string {
  if (v === null) return 'NULL'
  if (typeof v === 'object') return JSON.stringify(v)
  return String(v)
}

function csvCell(v: Json): string {
  if (v === null) return ''
  const s = typeof v === 'object' ? JSON.stringify(v) : String(v)
  return /[",\n\r]/.test(s) ? `"${s.replace(/"/g, '""')}"` : s
}

export function toCsv(r: SqlResult): string {
  return [r.columns.map(c => csvCell(c.name)).join(','), ...r.rows.map(row => row.map(csvCell).join(','))].join('\r\n')
}

function fmtNum(v: Json): string {
  if (typeof v !== 'number') return cellText(v)
  if (Number.isInteger(v)) return String(v)
  return Math.abs(v) >= 1e6 || Math.abs(v) < 1e-4 && v !== 0 ? v.toPrecision(8) : String(Math.round(v * 1e6) / 1e6)
}

/** A virtualised result grid: sticky header, click-to-sort, NULLs dim, numbers right-aligned, click a cell then Ctrl+C or double-click to copy. */
export function ResultsGrid({ result, onCopied }: { result: SqlResult; onCopied?: (text: string) => void }) {
  const box = useRef<HTMLDivElement>(null)
  const [scroll, setScroll] = useState(0)
  const [height, setHeight] = useState(400)
  const [sort, setSort] = useState<{ col: number; dir: 1 | -1 } | null>(null)
  const [sel, setSel] = useState<{ r: number; c: number } | null>(null)

  useEffect(() => { setSort(null); setSel(null); setScroll(0); if (box.current) box.current.scrollTop = 0 }, [result])
  useEffect(() => {
    const el = box.current
    if (!el) return
    const ro = new ResizeObserver(() => setHeight(el.clientHeight))
    ro.observe(el)
    return () => ro.disconnect()
  }, [])

  const numeric = useMemo(() => result.columns.map((c, i) =>
    isNumberType(c.type) || (c.type === '' && result.rows.slice(0, 50).every(r => r[i] === null || typeof r[i] === 'number'))), [result])

  const rows = useMemo(() => {
    const idx = result.rows.map((_, i) => i)
    if (!sort) return idx
    const { col, dir } = sort
    return idx.sort((a, b) => {
      const x = result.rows[a][col], y = result.rows[b][col]
      if (x === y) return 0
      if (x === null) return 1
      if (y === null) return -1
      if (typeof x === 'number' && typeof y === 'number') return (x - y) * dir
      return String(x).localeCompare(String(y), undefined, { numeric: true }) * dir
    })
  }, [result, sort])

  const first = Math.max(0, Math.floor(scroll / ROW_H) - OVERSCAN)
  const last = Math.min(rows.length, Math.ceil((scroll + height) / ROW_H) + OVERSCAN)

  const copy = (text: string) => {
    navigator.clipboard?.writeText(text).then(() => onCopied?.(text)).catch(() => {
      const ta = document.createElement('textarea'); ta.value = text; document.body.appendChild(ta); ta.select()
      try { document.execCommand('copy'); onCopied?.(text) } finally { ta.remove() }
    })
  }
  const selValue = sel ? result.rows[rows[sel.r]]?.[sel.c] : undefined

  const onKey = (e: React.KeyboardEvent) => {
    if (!sel) return
    if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'c' && selValue !== undefined) { copy(selValue === null ? '' : cellText(selValue)); e.preventDefault(); return }
    const mv: Record<string, [number, number]> = { ArrowDown: [1, 0], ArrowUp: [-1, 0], ArrowLeft: [0, -1], ArrowRight: [0, 1] }
    const d = mv[e.key]
    if (!d) return
    e.preventDefault()
    const r = Math.max(0, Math.min(rows.length - 1, sel.r + d[0])), c = Math.max(0, Math.min(result.columns.length - 1, sel.c + d[1]))
    setSel({ r, c })
    const el = box.current
    if (el) {
      const top = r * ROW_H, bottom = top + ROW_H + HEAD_H
      if (top < el.scrollTop) el.scrollTop = top
      else if (bottom > el.scrollTop + el.clientHeight) el.scrollTop = bottom - el.clientHeight
    }
  }

  return (
    <div className="grid-v" ref={box} tabIndex={0} onScroll={e => setScroll((e.target as HTMLDivElement).scrollTop)} onKeyDown={onKey} aria-label="Query results">
      <table>
        <thead><tr>
          <th style={{ cursor: 'default' }}>#</th>
          {result.columns.map((c, i) => (
            <th key={i} className={numeric[i] ? 'num' : ''} title={`${c.name} ${c.type}`}
              onClick={() => setSort(s => (s?.col === i ? (s.dir === 1 ? { col: i, dir: -1 } : null) : { col: i, dir: 1 }))}>
              {c.name}<span className="ty">{c.type.toLowerCase()}</span>{sort?.col === i ? (sort.dir === 1 ? ' ▲' : ' ▼') : ''}
            </th>))}
        </tr></thead>
        <tbody>
          {first > 0 && <tr style={{ height: first * ROW_H }}><td colSpan={result.columns.length + 1} style={{ padding: 0, border: 'none' }} /></tr>}
          {rows.slice(first, last).map((ri, k) => {
            const r = first + k, row = result.rows[ri]
            return <tr key={ri}>
              <td className="rn">{ri + 1}</td>
              {row.map((v, c) => (
                <td key={c} className={(v === null ? 'null ' : '') + (numeric[c] ? 'num ' : '') + (sel && sel.r === r && sel.c === c ? 'sel' : '')}
                  title={typeof v === 'string' && v.length > 40 ? v : undefined}
                  onClick={() => setSel({ r, c })} onDoubleClick={() => copy(v === null ? '' : cellText(v))}>
                  {v === null ? 'NULL' : numeric[c] ? fmtNum(v) : cellText(v)}
                </td>))}
            </tr>
          })}
          {last < rows.length && <tr style={{ height: (rows.length - last) * ROW_H }}><td colSpan={result.columns.length + 1} style={{ padding: 0, border: 'none' }} /></tr>}
        </tbody>
      </table>
    </div>
  )
}
