import { useMemo } from 'react'
import { useSearchParams } from 'react-router-dom'
import { api, researchFileUrl, type Research as R } from '../api'
import { useApi } from '../hooks'
import { Async, Badge, Empty, Panel } from '../components/ui'
import { Markdown } from '../components/Markdown'

const dirOf = (p: string) => (p.includes('/') ? p.slice(0, p.lastIndexOf('/')) : '')

function Tree({ data, sel, onSel }: { data: R; sel: string; onSel: (p: string) => void }) {
  const groups = useMemo(() => {
    const m = new Map<string, { path: string; label: string; kind: string }[]>()
    const add = (dir: string, x: { path: string; label: string; kind: string }) => { if (!m.has(dir)) m.set(dir, []); m.get(dir)!.push(x) }
    for (const r of data.reports) add(r.dir, { path: r.path, label: r.title || r.path.split('/').pop()!, kind: r.kind })
    for (const i of data.images) add(i.dir, { path: i.path, label: i.path.split('/').pop()!, kind: 'image' })
    const order = { summary: 0, report: 1, trials: 2, other: 3, image: 4 } as Record<string, number>
    return [...m.entries()].sort((a, b) => a[0].localeCompare(b[0])).map(([d, xs]) => [d, xs.sort((a, b) => (order[a.kind] ?? 9) - (order[b.kind] ?? 9) || a.label.localeCompare(b.label))] as const)
  }, [data])
  return (
    <div className="tree">
      <button className={sel === '' ? 'on' : ''} onClick={() => onSel('')}>COMPARISON.md</button>
      {groups.map(([d, xs]) => (
        <div key={d}>
          <div className="dir">{d || '(root)'}</div>
          {xs.map(x => <button key={x.path} className={sel === x.path ? 'on' : ''} title={x.path} onClick={() => onSel(x.path)}>
            {x.kind === 'image' ? <span className="dim">img </span> : null}{x.label}
          </button>)}
        </div>))}
    </div>
  )
}

function Doc({ path, onOpen }: { path: string; onOpen: (p: string) => void }) {
  const isImg = /\.png$/i.test(path)
  const r = useApi(() => (isImg ? Promise.resolve('') : api.researchFile(path)), [path])
  if (isImg) return <div className="md"><h3 className="mono">{path}</h3><img src={researchFileUrl(path)} alt={path} /></div>
  return <Async r={r}>{t => <Markdown text={t} dir={dirOf(path)} onOpen={onOpen} />}</Async>
}

export default function Research() {
  const [sp, setSp] = useSearchParams()
  const sel = sp.get('path') ?? ''
  const setSel = (p: string) => setSp(p ? { path: p } : {}, { replace: false })
  const r = useApi(() => api.research(), [], false)
  return (
    <div>
      <div className="page-head"><h1>Research</h1>{sel && <span className="mono dim">{sel}</span>}</div>
      <Async r={r}>{d => (
        <div className="grid" style={{ gridTemplateColumns: '240px minmax(0,1fr)' }}>
          <Panel title="Reports"><div style={{ maxHeight: 'calc(100vh - 140px)', overflowY: 'auto', overflowX: 'hidden', position: 'sticky', top: 0 }}><Tree data={d} sel={sel} onSel={setSel} /></div></Panel>
          <Panel>
            {sel ? <Doc path={sel} onOpen={setSel} /> :
              d.comparison ? <><Badge tone="dim">COMPARISON.md</Badge><Markdown text={d.comparison} onOpen={setSel} /></> :
                <Empty>No COMPARISON.md in the results folder yet.</Empty>}
          </Panel>
        </div>
      )}</Async>
    </div>
  )
}
