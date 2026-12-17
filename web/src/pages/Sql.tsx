import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import type { SQLNamespace } from '@codemirror/lang-sql'
import { api, isMock, rowsOf, type SavedQueryRow, type SqlExample, type SqlResult, type SqlSchema, type SqlTargetId } from '../api'
import { useApi, useLocalStorage } from '../hooks'
import * as f from '../format'
import { Async, Badge, Empty, Tabs } from '../components/ui'
import { SqlEditor, type SqlEditorApi } from '../components/SqlEditor'
import { ResultsGrid, toCsv } from '../components/ResultsGrid'

const qKey = (t: string) => `tl.sql.q.${t}`
const DEFAULT_Q: Record<string, string> = {
  duckdb: '-- DuckDB: Parquet views and live.<table>\nSELECT * FROM live.book;\n',
  mssql: '-- The live database (read-only)\nSELECT * FROM book;\n',
}
const loadQ = (t: string) => localStorage.getItem(qKey(t)) ?? DEFAULT_Q[t] ?? ''
const quoteId = (s: string) => (/^[a-z_][a-z0-9_]*$/.test(s) ? s : `"${s.replace(/"/g, '""')}"`)

function SchemaTree({ schema, onInsert }: { schema: SqlSchema; onInsert: (s: string) => void }) {
  const [open, setOpen] = useState<Record<string, boolean>>({})
  const [filter, setFilter] = useState('')
  const groups = useMemo(() => {
    const m = new Map<string, SqlSchema['tables']>()
    const q = filter.toLowerCase()
    for (const t of schema.tables) {
      if (q && !t.name.toLowerCase().includes(q) && !t.columns.some(c => c.name.toLowerCase().includes(q))) continue
      if (!m.has(t.schema)) m.set(t.schema, [])
      m.get(t.schema)!.push(t)
    }
    return [...m.entries()]
  }, [schema, filter])
  const main = (s: string) => s === '' || s === 'main' || s === 'dbo'
  return <>
    <div style={{ padding: 6 }}><input value={filter} onChange={e => setFilter(e.target.value)} placeholder="Filter tables and columns" style={{ width: '100%' }} /></div>
    <div className="scroll">
      {groups.length === 0 && <Empty>No tables.</Empty>}
      {groups.map(([s, ts]) => <div key={s}>
        <div className="dim" style={{ padding: '6px 6px 2px', fontSize: 11, textTransform: 'uppercase' }}>{s || 'tables'}</div>
        {ts.map(t => {
          const key = s + '.' + t.name, isOpen = open[key] ?? !!filter
          const full = main(s) ? quoteId(t.name) : `${quoteId(s)}.${quoteId(t.name)}`
          return <div key={key}>
            <div className="schema-t" title={t.note ?? undefined}>
              <button className="link" style={{ color: 'var(--fg-3)', width: 12 }} aria-label={isOpen ? 'collapse' : 'expand'} onClick={() => setOpen(o => ({ ...o, [key]: !isOpen }))}>{isOpen ? '▾' : '▸'}</button>
              <span className="mono" onClick={() => onInsert(full)}>{t.name}</span>
              {t.kind === 'view' && <span className="dim" style={{ fontSize: 10 }}>view</span>}
              <span className="grow" /><span className="dim" style={{ fontSize: 11 }}>{t.rows === null ? '' : f.count(t.rows)}</span>
            </div>
            {isOpen && <>
              {t.note && <div className="dim" style={{ padding: '0 6px 2px 22px', fontSize: 11 }}>{t.note}</div>}
              {t.columns.map(c => <div key={c.name} className="schema-c" onClick={() => onInsert(quoteId(c.name))}>
                <span className="mono">{c.name}</span><span className="ty">{c.type.toLowerCase()}</span></div>)}
            </>}
          </div>
        })}
      </div>)}
    </div>
  </>
}

function Examples({ rows, onPick }: { rows: SqlExample[]; onPick: (e: SqlExample) => void }) {
  const levels = [...new Set(rows.map(r => r.level))].sort((a, b) => a - b)
  if (!rows.length) return <Empty>No examples.</Empty>
  return <div className="scroll">{levels.map(l => <div key={l}>
    <div className="dim" style={{ padding: '8px 8px 2px', fontSize: 11, textTransform: 'uppercase' }}>Level {l}</div>
    {rows.filter(r => r.level === l).map(e => (
      <div key={e.id} className="ex" tabIndex={0} onClick={() => onPick(e)} onKeyDown={k => { if (k.key === 'Enter') onPick(e) }}>
        <div className="row"><span>{e.title}</span><span className="grow" /><Badge tone="dim">{e.target}</Badge></div>
        {e.note && <div className="note">{e.note}</div>}
      </div>))}
  </div>)}</div>
}

function Saved({ rows, onPick, onDelete }: { rows: SavedQueryRow[]; onPick: (s: SavedQueryRow) => void; onDelete: (s: SavedQueryRow) => void }) {
  if (!rows.length) return <Empty>No saved queries yet. Write one and press Save.</Empty>
  return <div className="scroll">{rows.map(s => (
    <div key={s.id} className="ex" tabIndex={0} onClick={() => onPick(s)} onKeyDown={k => { if (k.key === 'Enter') onPick(s) }}>
      <div className="row"><span>{s.name}</span><span className="grow" />
        <button className="link" style={{ color: 'var(--fg-3)' }} aria-label={`Delete ${s.name}`}
          onClick={e => { e.stopPropagation(); if (window.confirm(`Delete the saved query "${s.name}"?`)) onDelete(s) }}>delete</button></div>
      <div className="note">{s.note ? `${s.note} · ` : ''}{f.time(s.updated_at)}</div>
    </div>))}</div>
}

export default function Sql() {
  const targets = useApi(() => api.sqlTargets(), [], false)
  const [target, setTarget] = useLocalStorage<SqlTargetId>('tl.sql.target', 'duckdb')
  const schema = useApi(() => api.sqlSchema(target), [target], false)
  const examples = useApi(() => api.sqlExamples(), [], false)
  const saved = useApi(() => api.saved(), [], false)
  const [side, setSide] = useState<'schema' | 'examples' | 'saved'>('examples')
  const [results, setResults] = useState<Record<string, { res: SqlResult | null; error: string | null }>>({})
  const [running, setRunning] = useState(false)
  const [savedId, setSavedId] = useState<number | null>(null)
  const [saveForm, setSaveForm] = useState<{ name: string; note: string } | null>(null)
  const [toast, setToast] = useState<string | null>(null)
  const ed = useRef<SqlEditorApi>(null)
  const runRef = useRef<() => void>(() => {})
  const targetRef = useRef(target)
  targetRef.current = target

  const tlist = targets.data ?? []
  const tinfo = tlist.find(t => t.id === target)
  useEffect(() => { if (tlist.length && !tinfo) setTarget(tlist.find(t => t.available)?.id ?? tlist[0].id) }, [tlist, tinfo, setTarget])
  useEffect(() => { if (toast) { const h = window.setTimeout(() => setToast(null), 1800); return () => window.clearTimeout(h) } }, [toast])

  const ns = useMemo<SQLNamespace>(() => {
    const out: Record<string, Record<string, string[]> | string[]> = {}
    for (const t of schema.data?.tables ?? []) {
      const cols = t.columns.map(c => c.name)
      if (t.schema === '' || t.schema === 'main' || t.schema === 'dbo') out[t.name] = cols
      else { const s = (out[t.schema] ?? {}) as Record<string, string[]>; s[t.name] = cols; out[t.schema] = s }
    }
    return out as SQLNamespace
  }, [schema.data])

  const switchTarget = (t: SqlTargetId) => {
    if (t === target) return
    targetRef.current = t
    setTarget(t); setSavedId(null)
    ed.current?.setDoc(loadQ(t))
  }

  const run = useCallback(async () => {
    const q = ed.current?.query().trim()
    if (!q || running) return
    setRunning(true)
    try {
      const res = await api.sql(q, target)
      setResults(r => ({ ...r, [target]: { res, error: null } }))
    } catch (e) {
      setResults(r => ({ ...r, [target]: { res: r[target]?.res ?? null, error: e instanceof Error ? e.message : String(e) } }))
    } finally { setRunning(false) }
  }, [target, running])
  runRef.current = run

  const pickExample = (e: SqlExample) => {
    const t = (e.target === 'mssql' || e.target === 'duckdb') ? e.target : target
    targetRef.current = t
    if (t !== target) setTarget(t)
    setSavedId(null)
    ed.current?.setDoc(e.sql)
    ed.current?.focus()
  }
  const pickSaved = (s: SavedQueryRow) => { setSavedId(s.id); ed.current?.setDoc(s.sql); ed.current?.focus() }

  const doSave = async (asNew: boolean) => {
    if (!saveForm) return
    const q = ed.current?.query() ?? ''
    try {
      if (savedId !== null && !asNew) await api.updateQuery(savedId, saveForm.name, q, saveForm.note)
      else { const r = await api.saveQuery(saveForm.name, q, saveForm.note); if (r && typeof r.id === 'number') setSavedId(r.id) }
      setSaveForm(null); saved.reload(); setSide('saved'); setToast('Saved.')
    } catch (e) { setToast(e instanceof Error ? e.message : String(e)) }
  }
  const openSave = () => {
    const cur = rowsOf(saved.data).find(s => s.id === savedId)
    setSaveForm({ name: cur?.name ?? '', note: cur?.note ?? '' })
  }
  const exportCsv = (r: SqlResult) => {
    const blob = new Blob([toCsv(r)], { type: 'text/csv;charset=utf-8' })
    const a = document.createElement('a')
    a.href = URL.createObjectURL(blob)
    a.download = `query-${target}-${new Date().toISOString().slice(0, 19).replace(/[:T]/g, '')}.csv`
    a.click()
    window.setTimeout(() => URL.revokeObjectURL(a.href), 1000)
  }

  // mock only: `&autorun=1` runs the query once on load (for screenshots)
  useEffect(() => { if (isMock() && new URLSearchParams(window.location.search).get('autorun') === '1') window.setTimeout(() => runRef.current(), 300) }, [])

  const cur = results[target]
  const exRows = examples.data ?? []

  return (
    <div className="sql">
      <aside className="panel side">
        <Tabs value={side} onChange={setSide} tabs={[{ v: 'examples', label: 'Examples' }, { v: 'schema', label: 'Schema' }, { v: 'saved', label: 'Saved' }]} />
        {side === 'schema' && <Async r={schema}>{s => <SchemaTree schema={s} onInsert={t => ed.current?.insert(t)} />}</Async>}
        {side === 'examples' && <Async r={examples}>{() => <Examples rows={exRows} onPick={pickExample} />}</Async>}
        {side === 'saved' && <Async r={saved}>{d => <Saved rows={rowsOf(d)} onPick={pickSaved}
          onDelete={s => api.deleteQuery(s.id).then(() => { if (savedId === s.id) setSavedId(null); saved.reload() }).catch(e => setToast(String(e.message ?? e)))} />}</Async>}
      </aside>
      <div className="centre">
        <div className="row">
          <div className="seg" role="group" aria-label="Target">
            {(tlist.length ? tlist : [{ id: 'duckdb' as const, label: 'DuckDB', dialect: 'duckdb', available: true }]).map(t => (
              <button key={t.id} className={t.id === target ? 'on' : ''} disabled={!t.available} title={t.available ? t.dialect : `${t.label} is not available`}
                onClick={() => switchTarget(t.id)}>{t.label}</button>))}
          </div>
          {tinfo && <span className="dim">dialect {tinfo.dialect}</span>}
          <div className="grow" />
          {toast && <span className="muted">{toast}</span>}
          {savedId !== null && <span className="dim">editing saved #{savedId}</span>}
          <button onClick={openSave}>Save</button>
          <button className="primary" onClick={run} disabled={running} title="Ctrl+Enter / Cmd+Enter; runs the selection when there is one">{running ? 'Running…' : 'Run ⌃↵'}</button>
        </div>
        {saveForm && <div className="row panel" style={{ padding: 8 }}>
          <input autoFocus placeholder="Name" value={saveForm.name} onChange={e => setSaveForm({ ...saveForm, name: e.target.value })} onKeyDown={e => { if (e.key === 'Enter' && saveForm.name.trim()) doSave(false) }} />
          <input className="grow" placeholder="Note (optional)" value={saveForm.note} onChange={e => setSaveForm({ ...saveForm, note: e.target.value })} />
          <button className="primary" disabled={!saveForm.name.trim()} onClick={() => doSave(false)}>{savedId !== null ? 'Update' : 'Save'}</button>
          {savedId !== null && <button disabled={!saveForm.name.trim()} onClick={() => doSave(true)}>Save as new</button>}
          <button onClick={() => setSaveForm(null)}>Cancel</button>
        </div>}
        <div className="editor">
          <SqlEditor ref={ed} initial={loadQ(target)} dialect={tinfo?.dialect ?? target} schema={ns}
            onChange={t => localStorage.setItem(qKey(targetRef.current), t)} onRun={() => runRef.current()} />
        </div>
        <div className="results">
          {cur?.error && <div className="err" role="alert">{cur.error}</div>}
          {cur?.res ? <>
            <div className="row" style={{ padding: '4px 0' }}>
              <span><b>{f.count(cur.res.row_count)}</b> rows</span>
              {cur.res.truncated && <Badge tone="warn">truncated</Badge>}
              <span className="dim">{cur.res.elapsed_ms.toFixed(cur.res.elapsed_ms < 10 ? 1 : 0)} ms · {cur.res.target}</span>
              {cur.error && <span className="dim">(results of the previous run)</span>}
              <div className="grow" />
              <span className="dim">click a cell, Ctrl+C or double-click copies it</span>
              <button onClick={() => exportCsv(cur.res!)} disabled={!cur.res.rows.length}>CSV</button>
            </div>
            {cur.res.columns.length === 0 ? <Empty>The statement returned no columns.</Empty> :
              <ResultsGrid result={cur.res} onCopied={t => setToast(`Copied ${t.length > 24 ? t.slice(0, 24) + '…' : t || '(empty)'}`)} />}
          </> : !cur?.error && <Empty>Write a query and press Ctrl+Enter. Pick an example on the left to start.</Empty>}
        </div>
      </div>
    </div>
  )
}
