import { useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react'
import { useNavigate } from 'react-router-dom'
import { useGet, type Explored, type Source, type Stats, type Trade } from './api'
import { BackBar, Fold, cameAbove, useKept } from './back'
import { address, useFilter, type Change, type Filter } from './filter'
import * as f from './format'

const PAGE = 100
const SORTS: [string, string][] = [['', 'Latest bought'], ['sold', 'Latest sold'], ['gain', 'Best gain'], ['gain-up', 'Worst gain'], ['dollars', 'Most dollars'], ['dollars-up', 'Most dollars lost']]

export default function Trades() {
  const [q, change] = useFilter()
  const sources = useGet<Source[]>('sources')
  const r = useGet<Explored>(sources.data ? 'explore' : null, { ...q, limit: PAGE }, 60)
  const source = sources.data?.find(s => s.id === q.source)
  // variants of one study hold the same trades many times: their sum says nothing
  const mixed = !q.source && (r.data?.sources.length ?? 0) > 1
  const [open, setOpen] = useKept('filters', () => false)
  return (
    <div className="page">
      <BackBar />
      <div className={open ? 'filters open' : 'filters'}>
        <Sources all={sources.data ?? []} q={q} change={change} />
        <Typed label="Stock" value={q.symbol ?? ''} set={v => change({ symbol: v.toUpperCase() })} width={90} />
        <button className="only-phone" aria-expanded={open} onClick={() => setOpen(!open)}>{open ? 'Fewer filters' : 'More filters'}</button>
        <label>From<input type="date" value={q.from ?? ''} onChange={e => change({ from: e.target.value })} /></label>
        <label>To<input type="date" value={q.to ?? ''} onChange={e => change({ to: e.target.value })} /></label>
        <Pick label="Result" value={q.outcome} set={v => change({ outcome: v })} of={[['', 'Any'], ['won', 'Won'], ['lost', 'Lost'], ['open', 'Still open']]} />
        <Pick label="Side" value={q.side} set={v => change({ side: v })} of={[['', 'Any'], ['long', 'Long'], ['short', 'Short']]} />
        <Pick label="Costs" value={q.cost} set={v => change({ cost: v })} of={[['', 'As assumed'], ['0', 'None'], ['2', 'Twice']]} />
        {!q.source && sources.data?.some(s => s.old) &&
          <label className="check"><input type="checkbox" checked={q.old === '1'} onChange={e => change({ old: e.target.checked ? '1' : '' })} />Old studies</label>}
        {Object.keys(q).length > 0 && <button onClick={() => change({ source: '', old: '', symbol: '', side: '', outcome: '', from: '', to: '', least: '', most: '', cost: '', sort: '', up: '' })}>Clear</button>}
      </div>
      {sources.data?.length === 0 && <p className="note">No backtest yet: run an example with the engine, then name its folder in the file of runs.</p>}
      {source?.note && <Fold name="note" className="note"><summary>How this backtest counts</summary>{source.note}</Fold>}
      {(r.error ?? sources.error) && <p className="error">{r.error ?? sources.error}</p>}
      {r.data && <>
        {!mixed && <Numbers x={r.data} />}
        {!q.source && r.data.sources.length > 1 && <BySource x={r.data} sources={sources.data ?? []} change={change} />}
        {!mixed && r.data.stats.trades > 1 && <div className="two"><Curve x={r.data} /><Months x={r.data} pick={(from, to) => change({ from, to }, true)} /></div>}
        <List first={r.data} q={q} sources={sources.data ?? []} change={change} />
      </>}
    </div>
  )
}

function Pick({ label, value, set, of }: { label: string; value?: string; set: (v: string) => void; of: [string, string][] }) {
  return <label>{label}<select value={value ?? ''} onChange={e => set(e.target.value)}>{of.map(([v, t]) => <option key={v} value={v}>{t}</option>)}</select></label>
}

/** Asks once the typing rests. */
function Typed({ label, value, set, width }: { label: string; value: string; set: (v: string) => void; width: number }) {
  const [text, setText] = useState(value)
  const sent = useRef(value)
  useEffect(() => { if (value !== sent.current) { sent.current = value; setText(value) } }, [value])
  useEffect(() => {
    const h = window.setTimeout(() => { const v = text.trim(); if (v.toUpperCase() !== sent.current) { sent.current = v.toUpperCase(); set(v) } }, 300)
    return () => window.clearTimeout(h)
  }, [text, set])
  return <label>{label}<input value={text} style={{ width }} autoCapitalize="characters" autoCorrect="off" spellCheck={false} onChange={e => setText(e.target.value)} /></label>
}

function Sources({ all, q, change }: { all: Source[]; q: Filter; change: (c: Filter) => void }) {
  const shown = all.filter(s => (!s.old || q.old === '1' || s.id === q.source))
  const groups = new Map<string, Source[]>()
  for (const s of shown) {
    groups.set(s.study, [...groups.get(s.study) ?? [], s])
  }
  return <label>Strategy<select className="wide" value={q.source ?? ''} onChange={e => change({ source: e.target.value })}>
    <option value="">All of them</option>
    {[...groups].map(([g, v]) => <optgroup key={g} label={g}>{v.map(s => <option key={s.id} value={s.id}>{s.title} ({f.count(s.trades)})</option>)}</optgroup>)}
  </select></label>
}

/** Each source by itself, under its study; a tap chooses it. */
function BySource({ x, sources, change }: { x: Explored; sources: Source[]; change: Change }) {
  const known = new Map(sources.map(s => [s.id, s]))
  const groups = new Map<string, { s: Source; stats: Stats }[]>()
  for (const p of x.sources) {
    const s = known.get(p.id)
    if (!s) continue
    groups.set(s.study, [...groups.get(s.study) ?? [], { s, stats: p.stats }])
  }
  return <section className="by">
    {[...groups].map(([g, v]) => <Fold key={g} name={g} start={v.length <= 12}><summary>{g}{v.length > 12 && <small> {v.length} of them</small>}</summary>
      <div className="part heads"><span /><span>Trades</span><span>Average</span><span>Median</span><span>Won</span></div>
      {v.map(({ s, stats: t }) => <button key={s.id} className="part" onClick={() => change({ source: s.id }, true)}>
        <b>{s.title}</b><span>{f.count(t.trades)}</span><span className={f.tone(t.mean)}>{f.pct(t.mean)}</span><span className={f.tone(t.median)}>{f.pct(t.median)}</span><span>{t.won === null ? f.DASH : `${(t.won * 100).toFixed(0)}%`}</span></button>)}</Fold>)}
  </section>
}

function Numbers({ x }: { x: Explored }) {
  const s = x.stats
  const cell = (k: string, v: string, hint: string, tone = '') => <div key={k} title={hint}><span>{k}</span><b className={tone}>{v}</b></div>
  return <div className="numbers">
    {cell('Closed trades', f.count(s.trades), 'Only closed trades count in the figures beside this one')}
    {s.open > 0 && cell('Open', f.count(s.open), 'Valued at the last price')}
    {cell('Average', f.pct(s.mean), 'Average gain of a trade, each with the same money', f.tone(s.mean))}
    {cell('Median', f.pct(s.median), 'Half of the trades did better', f.tone(s.median))}
    {cell('Won', s.won === null ? f.DASH : `${(s.won * 100).toFixed(0)}%`, 'Share of trades with a gain')}
    {cell('Without best 1%', f.pct(s.without_best), 'Average without the best 1% of the trades: does it hang on a few?', f.tone(s.without_best))}
    {cell('t by month', s.t === null ? f.DASH : s.t.toFixed(1), 'Of the monthly averages against zero: beyond 2 it is hardly chance')}
    {s.usd !== null && cell('Dollars', f.gainUsd(s.usd, 0), 'Sum of the trades that had a real size', f.tone(s.usd))}
  </div>
}

/** The place under the pointer, as a share of the width. */
function usePointer() {
  const [at, set] = useState<number | null>(null)
  const on = {
    onPointerMove: (e: React.PointerEvent<SVGSVGElement>) => { const b = e.currentTarget.getBoundingClientRect(); set(Math.min(1, Math.max(0, (e.clientX - b.left) / b.width))) },
    onPointerLeave: () => set(null),
  }
  return [at, on] as const
}

const W = 600, H = 150

function Curve({ x }: { x: Explored }) {
  const pts = useMemo(() => x.curve.filter((p): p is [number, number] => p[1] !== null), [x])
  const [at, on] = usePointer()
  if (pts.length < 2) return null
  const t0 = pts[0][0], t1 = pts[pts.length - 1][0], lo = Math.min(0, ...pts.map(p => p[1])), hi = Math.max(0, ...pts.map(p => p[1]))
  const px = (t: number) => (t - t0) / Math.max(1, t1 - t0) * W, py = (v: number) => H - 6 - (v - lo) / Math.max(1e-9, hi - lo) * (H - 12)
  const near = at === null ? null : pts.reduce((a, b) => Math.abs(px(b[0]) - at * W) < Math.abs(px(a[0]) - at * W) ? b : a)
  const last = pts[pts.length - 1]
  return <figure>
    <figcaption>Gains added up, the same money in every trade <b>{near ? `${f.day(near[0])}: ${f.pct(near[1], 0)}` : f.pct(last[1], 0)}</b></figcaption>
    <svg viewBox={`0 0 ${W} ${H}`} preserveAspectRatio="none" {...on} role="img" aria-label={`Sum of the gains, ${f.pct(last[1], 0)} at the end`}>
      <line x1={0} x2={W} y1={py(0)} y2={py(0)} className="zero" />
      <polyline className="curve" points={pts.map(p => `${px(p[0]).toFixed(1)},${py(p[1]).toFixed(1)}`).join(' ')} />
      {near && <line x1={px(near[0])} x2={px(near[0])} y1={0} y2={H} className="cross" />}
    </svg>
    <div className="ends"><span>{f.day(t0)}</span><span>{f.day(t1)}</span></div>
  </figure>
}

const lastDay = (m: string) => new Date(Date.UTC(Number(m.slice(0, 4)), Number(m.slice(5)), 0)).toISOString().slice(0, 10)

function Months({ x, pick }: { x: Explored; pick: (from: string, to: string) => void }) {
  const m = x.months
  const [at, on] = usePointer()
  if (m.length < 2) return null
  const v = m.map(b => b.mean ?? 0), lo = Math.min(0, ...v), hi = Math.max(0, ...v), w = W / m.length
  const py = (y: number) => H - 6 - (y - lo) / Math.max(1e-9, hi - lo) * (H - 12)
  const under = (share: number) => Math.min(m.length - 1, Math.max(0, Math.floor(share * m.length)))
  const i = at === null ? null : under(at), b = i === null ? null : m[i]
  const up = m.filter(b => (b.mean ?? 0) > 0).length
  return <figure>
    <figcaption>Average gain by month <b>{b ? `${b.month}: ${f.pct(b.mean, 1)}, ${f.count(b.trades)} trades` : `${up} of ${m.length} months up`}</b></figcaption>
    <svg viewBox={`0 0 ${W} ${H}`} preserveAspectRatio="none" {...on} role="img" aria-label={`Average gain by month, ${up} of ${m.length} months up`}
      onClick={e => { const r = e.currentTarget.getBoundingClientRect(), { month } = m[under((e.clientX - r.left) / r.width)]; pick(`${month}-01`, lastDay(month)) }}>
      {m.map((b, j) => <rect key={b.month} x={j * w} width={Math.max(1, w - Math.min(2, w / 3))} y={Math.min(py(v[j]), py(0))} height={Math.max(1, Math.abs(py(v[j]) - py(0)))} className={`${v[j] >= 0 ? 'bar-up' : 'bar-down'}${j === i ? ' lit' : ''}`} />)}
      <line x1={0} x2={W} y1={py(0)} y2={py(0)} className="zero" />
    </svg>
    <div className="ends"><span>{m[0].month}</span><span>Click a month to see its trades</span><span>{m[m.length - 1].month}</span></div>
  </figure>
}

const same = (a: Trade, b: Trade) => a.source === b.source && a.sid === b.sid && a.t_in === b.t_in && a.t_out === b.t_out

function List({ first, q, sources, change }: { first: Explored; q: Filter; sources: Source[]; change: Change }) {
  const key = JSON.stringify(q)
  const [pages, setPages] = useKept('pages', () => 1, key)
  const title = new Map(sources.map(s => [s.id, `${s.title} (${s.study})`]))
  const sort = `${q.sort ?? ''}${q.up === '1' ? '-up' : ''}`
  const box = useRef<HTMLDivElement>(null), top = useRef({ key, trade: first.trades[0] })
  // new trades come in above the ones looked at
  useLayoutEffect(() => {
    const old = top.current, row = box.current!.children[first.trades.findIndex(t => old.trade && same(t, old.trade))] as HTMLElement | undefined
    const above = row ? row.offsetTop - (box.current!.children[0] as HTMLElement).offsetTop : 0
    if (old.key === key && above > 0 && box.current!.getBoundingClientRect().top < 0) cameAbove(above)
    top.current = { key, trade: first.trades[0] }
  }, [key, first.trades])
  return <section>
    <div className="head"><h2>{f.count(first.total)} trades <small>New York time</small></h2>
      <Pick label="Order" value={sort} set={v => change({ sort: v.replace('-up', ''), up: v.endsWith('-up') ? '1' : '' })} of={SORTS} /></div>
    <div ref={box} className="card list trades">
      <Rows trades={first.trades} from={0} q={q} title={title} />
      {Array.from({ length: pages - 1 }, (_, n) => <Further key={`${key} ${n}`} from={(n + 1) * PAGE} q={q} title={title} />)}
    </div>
    {first.total === 0 && <p className="note">No trade fits these filters.</p>}
    {pages * PAGE < first.total && <button className="more" onClick={() => setPages(pages + 1)}>Show {Math.min(PAGE, first.total - pages * PAGE)} more</button>}
  </section>
}

interface Part { from: number; q: Filter; title: Map<string, string> }

function Further(p: Part) {
  const r = useGet<Explored>('explore', { ...p.q, offset: p.from, limit: PAGE }, 60)
  return <>{r.error && <p className="error pad">{r.error}</p>}{r.data ? <Rows {...p} trades={r.data.trades} /> : !r.error && <p className="note pad">Loading</p>}</>
}

function Rows({ trades, from, q, title }: Part & { trades: Trade[] }) {
  const go = useNavigate()
  return <>{trades.map((t, n) => <button key={n} className="trade" onClick={() => go(`/chart?${address(q, { i: from + n })}`)}>
    <span className="what"><b>{t.symbol}</b> {t.side === 'short' && <em>short</em>}<small>{title.get(t.source) ?? t.source}</small></span>
    <span className="when">{f.day(t.t_in)} <small>{f.time(t.t_in)}{t.t_out === null ? ', still open' : ` to ${f.day(t.t_out) === f.day(t.t_in) ? '' : `${f.day(t.t_out)} `}${f.time(t.t_out)}`}</small></span>
    <span className="paid">{t.px_in === null ? '' : `${f.price(t.px_in)} → ${f.price(t.px_out)}`}<small>{t.how}</small></span>
    <span className="gain"><b className={`pill ${f.tone(t.gain)}`}>{f.pct(t.gain)}</b>{t.usd !== null && <small className={f.tone(t.usd)}>{f.gainUsd(t.usd)}</small>}</span>
  </button>)}</>
}
