import { useState } from 'react'
import { command, useGet, type LiveBook, type LiveNow, type What } from './api'
import * as f from './format'

const ASK: Record<What, string> = {
  pause: 'open nothing new', resume: 'trade again', sell: 'sell everything at the market and pause',
}

/** Two presses for each command: the second one gives it. */
function Commands({ book, paused, said }: { book: string | null; paused: boolean; said: (text: string) => void }) {
  const [sure, setSure] = useState<What | null>(null)
  const give = (what: What) => {
    setSure(null)
    command(what, book).then(() => said(`Given: ${book ?? 'all books'}, ${ASK[what]}. The trader carries it out within seconds.`), (e: Error) => said(`Not given: ${e.message}`))
  }
  if (sure) return <div className="links"><span>{book ?? 'All books'}: {ASK[sure]}?</span><button onClick={() => give(sure)}>Yes</button><button onClick={() => setSure(null)}>No</button></div>
  return <div className="links">
    {(book === null || !paused) && <button onClick={() => setSure('pause')}>Pause</button>}
    {(book === null || paused) && <button onClick={() => setSure('resume')}>Resume</button>}
    <button onClick={() => setSure('sell')}>Sell all</button>
  </div>
}

function Book({ b, commands, said }: { b: LiveBook; commands: boolean; said: (text: string) => void }) {
  return <article>
    <div className="head"><b>{b.id}</b><span className="worth"><b>{f.usd(b.worth)}</b></span></div>
    <p className="note">{b.shadow ? 'Shadow: sends no orders' : 'Orders go to the broker'}; {f.count(b.trips)} round {b.trips === 1 ? 'trip' : 'trips'}</p>
    {b.paused && <p className="error">Paused: {b.paused}</p>}
    <div className="held"><span style={{ textAlign: 'left' }}>Today</span><span className={f.tone(b.today)}>{f.gainUsd(b.today)}</span></div>
    <div className="held"><span style={{ textAlign: 'left' }}>Since it began</span><span className={f.tone(b.all)}>{f.gainUsd(b.all)}</span></div>
    {b.holds.map(h => <div key={h.symbol} className="held">
      <div><b>{h.symbol}</b> {h.shares < 0 ? 'short ' : ''}{f.count(Math.abs(h.shares))}<br /><small>at {f.price(h.paid)}, now {f.price(h.last)}</small></div><span className={f.tone(h.gain)}>{f.gainUsd(h.gain)}</span>
    </div>)}
    {b.orders.map((o, i) => <p key={i} className="note">Open order: {o.buys ? 'buy' : 'sell'} {f.count(o.shares)} {o.symbol}, {f.count(o.filled)} filled</p>)}
    {commands && <Commands book={b.id} paused={b.paused !== null} said={said} />}
  </article>
}

export default function Live() {
  const s = useGet<LiveNow | null>('live', {}, 5), [note, setNote] = useState<string | null>(null)
  const x = s.data
  if (!x) return <div className="page">{s.error ? <p className="error">{s.error}</p> : !s.busy && <p className="note">No trader is shown. Start the dashboard with <code>--trader</code> and the folder of <code>tl-trader run</code>.</p>}</div>
  return <div className="page">
    {s.error && <p className="error">{s.error}</p>}
    <div className="numbers">
      <div><span>Books, together</span><b>{f.usd(x.books.reduce((a, b) => a + b.worth, 0))}</b></div>
      <div><span>Today</span><b className={f.tone(x.books.reduce((a, b) => a + b.today, 0))}>{f.gainUsd(x.books.reduce((a, b) => a + b.today, 0))}</b></div>
      {x.worth !== null && <div><span>Account at the broker</span><b>{f.usd(x.worth)}</b></div>}
      <div><span>Last minute, New York</span><b>{x.minute === null ? f.DASH : f.dayTime(x.minute)}</b></div>
    </div>
    {note && <p className="note" role="status">{note}</p>}
    <section><h2>Books</h2><div className="books">{x.books.map(b => <Book key={b.id} b={b} commands={x.commands} said={setNote} />)}</div>
      {x.commands && x.books.length > 1 && <><p className="note" style={{ marginTop: 10 }}>All books:</p><Commands book={null} paused={false} said={setNote} /></>}</section>
    {x.trips.length > 0 && <section><h2>Round trips <small>newest first, before fees</small></h2><div className="card list">{x.trips.map((t, i) => <div key={i} className="trade">
      <span className="what"><b>{t.symbol}</b><small>{t.book}</small></span><span><small>{f.dayTime(t.t_in)} to {f.time(t.t_out)}</small></span><span><small>{t.long ? 'long' : 'short'} {f.count(t.shares)}</small></span><span className={`gain ${f.tone(t.usd)}`}>{f.gainUsd(t.usd)}</span>
    </div>)}</div></section>}
    {x.alerts.length > 0 && <section><h2>Alerts <small>newest first</small></h2><div className="card list">{x.alerts.map((a, i) => <div key={i} className="report">{a.text}<small>{f.dayTime(a.t)}{a.book && `, ${a.book}`}</small></div>)}</div></section>}
  </div>
}
