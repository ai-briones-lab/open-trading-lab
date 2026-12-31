import { useRef, useState, type ReactNode } from 'react'
import { NavLink, Navigate, Route, Routes, useLocation } from 'react-router-dom'
import { Place, useArrival, useScroll, useTab } from './back'
import Chart from './Chart'
import Live from './Live'
import { ReportPage, Strategies } from './Strategies'
import Trades from './Trades'

function ThemeButton({ onChange }: { onChange: () => void }) {
  const flip = () => {
    const t = document.documentElement.dataset.theme === 'dark' ? 'light' : 'dark'
    document.documentElement.dataset.theme = t
    try { localStorage.setItem('tl.theme', t) } catch { /* private window: this visit only */ }
    onChange()
  }
  return <button className="theme" onClick={flip} aria-label="Light or dark">◐</button>
}

const Icon = ({ d }: { d: string }) => <svg viewBox="0 0 24 24" aria-hidden="true"><path d={d} /></svg>

/** Leads to the page as it was left; pressed on the page itself, to its beginning. */
function Tab({ root, top, children }: { root: string; top: () => void; children: ReactNode }) {
  const here = useLocation().pathname
  return <NavLink to={useTab(root)} state={{ tab: true }} onClick={() => { if (here === root) top() }}>{children}</NavLink>
}

export default function App() {
  const [theme, setTheme] = useState(0) // charts are drawn again in the new colours
  const i = useArrival(), main = useRef<HTMLElement>(null)
  useScroll(main, i)
  const top = () => { main.current!.scrollTop = 0 }
  return (
    <div className="app">
      <nav aria-label="Pages">
        <Tab root="/trades" top={top}><Icon d="M4 6h16M4 12h16M4 18h10" />Trades</Tab>
        <Tab root="/strategies" top={top}><Icon d="M5 4h9l5 5v11H5zM9 13h6M9 17h6" />Strategies</Tab>
        <Tab root="/chart" top={top}><Icon d="M7 4v3M7 15v4M5 7h4v8H5zM17 5v4M17 16v3M15 9h4v7h-4z" />Chart</Tab>
        <Tab root="/live" top={top}><Icon d="M3 12h4l3-8 4 16 3-8h4" />Live</Tab>
        <span className="grow" />
        <ThemeButton onChange={() => setTheme(x => x + 1)} />
      </nav>
      <main ref={main}>
        <Place.Provider value={i}><Routes key={i}>
          <Route path="/trades" element={<Trades key={theme} />} />
          <Route path="/strategies" element={<Strategies />} />
          <Route path="/report/*" element={<ReportPage />} />
          <Route path="/chart" element={<Chart key={theme} />} />
          <Route path="/live" element={<Live />} />
          <Route path="*" element={<Navigate to="/trades" replace />} />
        </Routes></Place.Provider>
      </main>
    </div>
  )
}
