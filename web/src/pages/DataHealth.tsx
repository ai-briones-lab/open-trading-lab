import { api } from '../api'
import { useApi } from '../hooks'
import * as f from '../format'
import { Async, Badge, DataTable, Panel, Tile } from '../components/ui'
import { HeartbeatsTable } from './Overview'

export default function DataHealth() {
  const r = useApi(() => api.dataHealth(), [])
  return (
    <div>
      <div className="page-head"><h1>Data health</h1>{r.data && <span className="dim">as of {f.time(r.data.now)}</span>}</div>
      <Async r={r}>{d => <>
        <div className="tiles">
          <Tile k="Data on disk" v={d.disk.data_gb === null ? '–' : `${d.disk.data_gb.toFixed(1)} GB`} />
          <Tile k="Datasets" v={f.count(d.datasets.length)} />
          <Tile k="Reconciliation" v={d.reconciliation.length === 0 ? '–' : d.reconciliation.every(x => x.ok) ? 'ok' : 'mismatch'}
            cls={d.reconciliation.some(x => !x.ok) ? 'warn' : ''} s={d.reconciliation[0] ? f.time(d.reconciliation[0].ts) : 'no checks yet'} />
        </div>
        <div className="grid g2" style={{ marginBottom: 10 }}>
          <Panel title="Last bars" flush><DataTable rows={d.last_bars} rowKey={x => x.symbol + x.tf} empty="No bars." cols={[
            { key: 'symbol', label: 'Symbol', render: x => <span className="mono">{x.symbol}</span> },
            { key: 'tf', label: 'Timeframe' },
            { key: 'last_ts', label: 'Last bar', render: x => f.time(x.last_ts) },
            { key: 'age_min', label: 'Age', num: true, render: x => <span className={x.age_min !== null && x.age_min > 15 ? 'warn' : ''}>{f.age(x.age_min === null ? null : x.age_min * 60)}</span> },
          ]} /></Panel>
          <Panel title="Heartbeats" flush><HeartbeatsTable rows={d.heartbeats} /></Panel>
          <Panel title="Datasets" flush><DataTable rows={d.datasets} rowKey={x => x.name} empty="No datasets found." cols={[
            { key: 'name', label: 'Dataset' },
            { key: 'path', label: 'Path', render: x => <span className="mono dim">{x.path}</span> },
            { key: 'files', label: 'Files', num: true, render: x => f.count(x.files) },
            { key: 'size_mb', label: 'Size', num: true, render: x => x.size_mb === null ? '–' : x.size_mb >= 1024 ? `${(x.size_mb / 1024).toFixed(1)} GB` : `${x.size_mb.toFixed(1)} MB` },
            { key: 'newest', label: 'Newest', render: x => f.time(x.newest) },
          ]} /></Panel>
          <Panel title="Tables" flush><DataTable rows={d.tables} rowKey={x => x.name} cols={[
            { key: 'name', label: 'Table', render: x => <span className="mono">{x.name}</span> },
            { key: 'rows', label: 'Rows', num: true, render: x => f.count(x.rows) },
          ]} /></Panel>
        </div>
        <Panel title="Reconciliation (books against broker)" flush><DataTable rows={d.reconciliation} rowKey={x => x.id} empty="No reconciliation yet." cols={[
          { key: 'ts', label: 'Time', render: x => f.time(x.ts) },
          { key: 'symbol', label: 'Symbol', render: x => <span className="mono">{x.symbol}</span> },
          { key: 'books_qty', label: 'Books', num: true, render: x => f.qty(x.books_qty) },
          { key: 'broker_qty', label: 'Broker', num: true, render: x => f.qty(x.broker_qty) },
          { key: 'diff', label: 'Diff', num: true, render: x => <span className={x.diff ? 'warn' : ''}>{f.qty(x.diff)}</span> },
          { key: 'ok', label: '', render: x => <Badge tone={x.ok ? 'accent' : 'bad'}>{x.ok ? 'ok' : 'mismatch'}</Badge> },
        ]} /></Panel>
      </>}</Async>
    </div>
  )
}
