import { NavLink, Navigate, Route, Routes } from 'react-router-dom'
import { api, isMock } from './api'
import { useApi, useLive, useTheme } from './hooks'
import * as f from './format'
import Overview from './pages/Overview'
import Book from './pages/Book'
import Charts from './pages/Charts'
import Research from './pages/Research'
import Execution from './pages/Execution'
import Sql from './pages/Sql'
import DataHealth from './pages/DataHealth'
import Controls from './pages/Controls'

const NAV = [
  { to: '/', ico: 'OV', label: 'Overview' },
  { to: '/charts', ico: 'CH', label: 'Charts' },
  { to: '/execution', ico: 'EX', label: 'Execution' },
  { to: '/sql', ico: 'SQ', label: 'SQL' },
  { to: '/research', ico: 'RS', label: 'Research' },
  { to: '/data', ico: 'DH', label: 'Data health' },
  { to: '/controls', ico: 'CT', label: 'Controls' },
]

function BookLinks() {
  const r = useApi(() => api.books(), [])
  if (!r.data?.length) return null
  return (
    <div className="books">
      {r.data.map(b => (
        <NavLink key={b.id} to={`/book/${b.id}`} title={b.title}>
          <span className="mono">{b.id}</span><span className="grow" />
          <span className={f.signClass(b.day_pnl)}>{f.pnl(b.day_pnl, 0)}</span>
        </NavLink>
      ))}
    </div>
  )
}

export default function App() {
  const live = useLive()
  const { theme, toggle } = useTheme()
  const label = live.state === 'live' ? 'live' : live.state === 'stale' ? 'stale' : 'offline'
  return (
    <div className="app">
      <header className="topbar">
        <div className="brand">trading<span>·</span>lab</div>
        {isMock() && <span className="badge b-warn">mock data</span>}
        <div className="grow" />
        {live.health && <span className="dim">db {live.health.db.dialect}{live.health.db.ok ? '' : ' (down)'}</span>}
        <span className={`livedot ${live.state}`} title="Updates every 3 s"><i />{label}</span>
        <span className="mono" title="Server time, New York">{live.now ? f.dateTime(live.now) + ' NY' : '–'}</span>
        <button onClick={toggle} aria-label="Switch theme">{theme === 'dark' ? 'Light' : 'Dark'}</button>
      </header>
      <nav className="nav" aria-label="Pages">
        {NAV.map(n => (
          <NavLink key={n.to} to={n.to} end={n.to === '/'} title={n.label}>
            <span className="ico">{n.ico}</span><span className="label">{n.label}</span>
          </NavLink>
        ))}
        <BookLinks />
      </nav>
      <main className="main">
        <Routes>
          <Route path="/" element={<Overview />} />
          <Route path="/book/:id" element={<Book />} />
          <Route path="/charts" element={<Charts />} />
          <Route path="/research" element={<Research />} />
          <Route path="/execution" element={<Execution />} />
          <Route path="/sql" element={<Sql />} />
          <Route path="/data" element={<DataHealth />} />
          <Route path="/controls" element={<Controls />} />
          <Route path="*" element={<Navigate to="/" replace />} />
        </Routes>
      </main>
    </div>
  )
}
