import { useState } from 'react'
import { api, rowsOf, type BookSummary, type ControlAction } from '../api'
import { useApi } from '../hooks'
import * as f from '../format'
import { Async, Badge, Confirm, DataTable, Empty, NO_BOOKS, Panel } from '../components/ui'

const openPos = (b: BookSummary | null | undefined) => (b?.positions ?? []).filter(p => p.qty !== 0)

interface Pending { action: ControlAction; book: BookSummary | null }

function describe(p: Pending, books: BookSummary[]) {
  const b = p.book
  switch (p.action) {
    case 'pause': return <>Book <b className="mono">{b?.id}</b> stops placing new orders. Its open positions ({openPos(b).length}) stay as they are.</>
    case 'resume': return <>Book <b className="mono">{b?.id}</b> starts trading again from its next decision.</>
    case 'flatten': return <>The trader cancels the working orders of book <b className="mono">{b?.id}</b> and closes all its positions
      {b && openPos(b).length > 0 ? <> ({openPos(b).map(x => `${f.qty(x.qty)} ${x.symbol}`).join(', ')})</> : ' (it holds none now)'}. The book stays active unless you also pause it.</>
    case 'kill': return <>Every book ({books.map(x => x.id).join(', ') || 'none'}) is flattened (working orders cancelled, positions closed) and paused. Nothing trades again until you resume each book.
      Open positions: {books.reduce((n, x) => n + openPos(x).length, 0)}.</>
  }
}

export default function Controls() {
  const books = useApi(() => api.books(), [])
  const ctl = useApi(() => api.controls(100), [])
  const [pending, setPending] = useState<Pending | null>(null)
  const [note, setNote] = useState('')
  const [busy, setBusy] = useState(false)
  const [err, setErr] = useState<string | null>(null)

  const send = async () => {
    if (!pending) return
    setBusy(true); setErr(null)
    try {
      await api.control(pending.action, pending.action === 'kill' ? null : pending.book?.id ?? null, note || 'dashboard')
      setPending(null); setNote(''); ctl.reload()
    } catch (e) { setErr(e instanceof Error ? e.message : String(e)) } finally { setBusy(false) }
  }
  const all = books.data ?? []

  return (
    <div>
      <div className="page-head"><h1>Controls</h1><span className="dim">Commands are queued; the trader executes them on its next loop.</span></div>
      <div className="grid g2">
        <Panel title="Books" right={<button className="danger" disabled={!all.length} onClick={() => setPending({ action: 'kill', book: null })}>Kill all</button>} flush>
          <Async r={books}>{bs => bs.length === 0 ? <Empty>{NO_BOOKS}</Empty> :
            <table className="t"><tbody>{bs.map(b => (
              <tr key={b.id}>
                <td className="mono">{b.id}</td><td>{b.title}</td><td><Badge>{b.mode}</Badge> <Badge>{b.status}</Badge></td>
                <td className="num">{openPos(b).length} pos</td>
                <td className="num" style={{ whiteSpace: 'nowrap' }}>
                  {b.status === 'paused'
                    ? <button onClick={() => setPending({ action: 'resume', book: b })}>Resume</button>
                    : <button onClick={() => setPending({ action: 'pause', book: b })} disabled={b.status === 'closed'}>Pause</button>}{' '}
                  <button onClick={() => setPending({ action: 'flatten', book: b })} disabled={b.status === 'closed'}>Flatten</button>
                </td>
              </tr>))}</tbody></table>}
          </Async>
        </Panel>
        <Panel title="Recent commands" flush>
          <Async r={ctl}>{d => <DataTable rows={rowsOf(d)} rowKey={x => x.id} empty="No commands yet." cols={[
            { key: 'ts', label: 'Sent', render: x => f.time(x.ts) },
            { key: 'action', label: 'Action', render: x => <span className="mono">{x.action}</span> },
            { key: 'book_id', label: 'Book', render: x => x.book_id ? <span className="mono">{x.book_id}</span> : <span className="dim">all</span> },
            { key: 'status', label: 'Status', render: x => <Badge>{x.status}</Badge> },
            { key: 'done_at', label: 'Done', render: x => f.time(x.done_at) },
            { key: 'note', label: 'Note', wrap: true, render: x => <span className="dim">{x.note ?? ''}</span> },
          ]} />}</Async>
        </Panel>
      </div>
      {pending && (
        <Confirm
          title={pending.action === 'kill' ? 'Kill switch: stop all trading' : `${pending.action[0].toUpperCase()}${pending.action.slice(1)} book ${pending.book?.id}`}
          danger={pending.action === 'kill' || pending.action === 'flatten'}
          confirmLabel={pending.action === 'kill' ? 'Kill all books' : `${pending.action[0].toUpperCase()}${pending.action.slice(1)} ${pending.book?.id}`}
          body={<div className="stack">
            <div>{describe(pending, all)}</div>
            <label className="stack" style={{ gap: 2 }}><span className="dim">Note (stored with the command)</span>
              <input value={note} onChange={e => setNote(e.target.value)} placeholder="why" /></label>
          </div>}
          busy={busy} error={err} onConfirm={send} onCancel={() => { setPending(null); setErr(null) }} />
      )}
    </div>
  )
}
