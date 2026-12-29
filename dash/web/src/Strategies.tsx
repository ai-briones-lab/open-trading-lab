import { useMemo, type MouseEvent } from 'react'
import { Link, useNavigate, useParams } from 'react-router-dom'
import DOMPurify from 'dompurify'
import { marked } from 'marked'
import { useGet, type ReportEntry, type ReportText, type Source, type Strategy } from './api'
import { BackBar, useKept } from './back'
import * as f from './format'

/** The backtests that are there, by name. */
function useTitles(): Map<string, string> {
  const s = useGet<Source[]>('sources')
  return useMemo(() => new Map((s.data ?? []).map(x => [x.id, x.title])), [s.data])
}

export function Strategies() {
  const s = useGet<Strategy[]>('strategies'), known = useTitles()
  return <div className="page">
    {s.error && <p className="error">{s.error}</p>}
    <section><h2>Strategies</h2><div className="books">{(s.data ?? []).map(x => <article key={x.path}>
      <Link to={`/report/${x.path}`}><b>{x.title}</b></Link><p className="about">{x.about}</p>
      {x.backtests.filter(id => known.has(id)).map(id => <Link key={id} className="held" to={`/trades?source=${id}`}><b>{known.get(id)}</b><span>Its trades</span></Link>)}
    </article>)}</div></section>
    <Reports />
  </div>
}

function Reports() {
  const r = useGet<ReportEntry[]>('reports')
  const [text, setText] = useKept('words', () => ''), [all, setAll] = useKept('all', () => false), [n, setN] = useKept('rows', () => 30)
  const words = text.toLowerCase().split(/\s+/).filter(Boolean)
  const hits = (r.data ?? []).filter(x => (all || x.result) && words.every(w => `${x.title} ${x.path}`.toLowerCase().includes(w)))
  if (r.data?.length === 0) return null
  return <section><h2>All reports <small>newest first</small></h2>
    <div className="find"><input value={text} placeholder="Search in titles" aria-label="Search in titles" onChange={e => setText(e.target.value)} /><label className="check"><input type="checkbox" checked={all} onChange={e => setAll(e.target.checked)} />Notes and lists too</label></div>
    {r.error && <p className="error">{r.error}</p>}
    <div className="card list">{hits.slice(0, n).map(x => <Link key={x.path} className="report" to={`/report/${x.path}`}>{x.title}<small>{x.path}, {f.day(x.changed)}</small></Link>)}</div>
    {r.data && hits.length === 0 && <p className="note">No report has these words in its title.</p>}
    {hits.length > n && <button className="more" onClick={() => setN(n + 50)}>Show more, {f.count(hits.length - n)} left</button>}
  </section>
}

/** A link in a report, from the folder it lies in; null when it leads elsewhere. */
export function inside(from: string, link: string): string | null {
  if (/^[a-z]+:|^\/|^#/i.test(link)) return null
  const parts = from.split('/').slice(0, -1)
  for (const p of link.split(/[?#]/)[0].split('/')) {
    if (p === '..') { if (parts.pop() === undefined) return null } else if (p !== '' && p !== '.') parts.push(p)
  }
  return parts.join('/')
}

export function ReportPage() {
  const path = useParams()['*'] ?? ''
  const go = useNavigate()
  const r = useGet<ReportText>(`reports/${path.split('/').map(encodeURIComponent).join('/')}`)
  const shown = r.data?.path === path ? r.data : null
  const known = useTitles()
  const html = useMemo(() => {
    if (!shown) return ''
    const t = document.createElement('template')
    t.innerHTML = DOMPurify.sanitize(marked.parse(shown.text.replace(/^Backtests:.*$/m, ''), { async: false, gfm: true }))
    t.content.querySelectorAll('img').forEach(x => { const p = inside(shown.path, x.getAttribute('src') ?? ''); if (p) x.src = `api/reports/${p}`; x.loading = 'lazy' })
    t.content.querySelectorAll('a').forEach(x => { const p = inside(shown.path, x.getAttribute('href') ?? ''); if (p?.endsWith('.md')) x.setAttribute('href', `#/report/${p}`); else if (p?.match(/\.(png|jpe?g)$/)) x.setAttribute('href', `api/reports/${p}`) })
    // a wide table scrolls by itself, not the page
    t.content.querySelectorAll('table').forEach(x => { const d = document.createElement('div'); d.className = 'wide-table'; x.replaceWith(d); d.append(x) })
    return t.innerHTML
  }, [shown])
  const backtests = shown?.path.startsWith('strategies/') ? /^Backtests:(.*)$/m.exec(shown.text)?.[1].split(',').map(b => b.trim()).filter(Boolean) ?? [] : []
  // the browser would open the link by itself, and the way back would not know of it
  const follow = (e: MouseEvent) => {
    const to = e.target instanceof Element ? e.target.closest('a')?.getAttribute('href') : null
    if (to?.startsWith('#/') && !e.metaKey && !e.ctrlKey && !e.shiftKey) { e.preventDefault(); go(to.slice(1)) }
  }
  return <div className="page reading">
    <BackBar otherwise={{ to: '/strategies', label: 'Strategies' }}>{backtests.filter(b => known.has(b)).map(b => <Link key={b} to={`/trades?source=${b}`}>Trades, {known.get(b)}</Link>)}</BackBar>
    {r.error && <p className="error">{r.error}</p>}
    {shown && <><div className="md" onClick={follow} dangerouslySetInnerHTML={{ __html: html }} />{backtests.length === 0 && <p className="note">{shown.path}, last changed {f.day(shown.changed)}</p>}</>}
  </div>
}
