// Back to the page before this one, as it was left: with the button, the phone's gesture or the browser.
import { createContext, useContext, useLayoutEffect, useReducer, type ReactNode, type RefObject } from 'react'
import { Link, useLocation, useNavigate, useNavigationType } from 'react-router-dom'
import { arrive, backTo, changed, empty, recall, tabTo, type Trail } from './trail'

// kept in the tab: the phone drops a page it has not shown for a while and loads it again
const STORE = 'tl.trail'
function load(): Trail {
  try { return JSON.parse(sessionStorage.getItem(STORE) ?? '') as Trail } catch { return empty() /* a new tab, or a private one */ }
}
const trail = load()
const save = () => { try { sessionStorage.setItem(STORE, JSON.stringify(trail)) } catch { /* private window: until it is loaded again */ } }
window.addEventListener('pagehide', save)
document.addEventListener('visibilitychange', () => { if (document.hidden) save() })

let shown: number | null = null
/** The number of the page shown now. */
export const Place = createContext(0)

export function useArrival(): number {
  const l = useLocation(), pushed = useNavigationType() === 'PUSH'
  const i = (window.history.state as { idx?: number } | null)?.idx ?? 0, at = l.pathname + l.search
  if (i === shown) changed(trail, i, at)
  else arrive(trail, i, at, pushed && shown !== null, (l.state as { tab?: boolean } | null)?.tab === true)
  shown = i
  return i
}

export const useTab = (root: string) => { const l = useLocation(); return tabTo(trail, root, l.pathname) }

/** Like useState, but still there after coming back. Holds as long as `of` is the same. */
export function useKept<T>(name: string, first: () => T, of = ''): [T, (v: T) => void] {
  const stop = trail.stops[useContext(Place)]
  const [, draw] = useReducer((n: number) => n + 1, 0)
  const value = recall(stop, name, of, first)
  return [value, v => { if (stop.kept[name]?.value === v && stop.kept[name].of === of) return; stop.kept[name] = { of, value: v }; draw() }]
}

/** What the page before this one kept under a name. */
export function useBefore<T>(name: string): T | undefined {
  return trail.stops[useContext(Place) - 1]?.kept[name]?.value as T | undefined
}

/** Something to open and close. */
export function Fold({ name, start = false, className, children }: { name: string; start?: boolean; className?: string; children: ReactNode }) {
  const [open, set] = useKept(`fold ${name}`, () => start, String(start))
  return <details className={className} open={open} onToggle={e => set(e.currentTarget.open)}>{children}</details>
}

let shift = (_: number) => { /* set with the page */ }
/** Rows came in above what is seen: it stays where it is. Safari does not do this by itself. */
export const cameAbove = (pixels: number) => shift(pixels)

/** The page begins where it was left. What is not loaded yet is waited for, until the page is moved by hand. */
export function useScroll(box: RefObject<HTMLElement>, i: number): void {
  useLayoutEffect(() => {
    const el = box.current!, stop = trail.stops[i]
    let waiting = stop.scroll > 0
    const put = () => { if (waiting) el.scrollTop = stop.scroll }
    const free = () => { if (waiting) { waiting = false; stop.scroll = el.scrollTop } }
    const scrolled = () => { if (!waiting) stop.scroll = el.scrollTop }
    shift = by => { stop.scroll = el.scrollTop + by; el.scrollTop = stop.scroll }
    el.scrollTop = stop.scroll
    const sizes = new ResizeObserver(put), late = window.setTimeout(free, 10_000)
    for (const c of el.children) sizes.observe(c)
    const moves = ['pointerdown', 'mousedown', 'touchstart', 'wheel', 'keydown'] as const
    for (const m of moves) window.addEventListener(m, free, { passive: true, capture: true })
    el.addEventListener('scroll', scrolled, { passive: true })
    save()
    return () => {
      sizes.disconnect(); window.clearTimeout(late); el.removeEventListener('scroll', scrolled)
      for (const m of moves) window.removeEventListener(m, free, { capture: true })
    }
  }, [box, i])
}

/** `otherwise`: where a page leads that was opened by its address. */
export function Back({ otherwise }: { otherwise?: { to: string; label: string } }) {
  const i = useContext(Place), go = useNavigate(), label = backTo(trail, i)
  if (label !== null) return <button className="back" onClick={() => go(-1)}><b aria-hidden="true">‹</b>{label}</button>
  return otherwise ? <Link className="back" to={otherwise.to}><b aria-hidden="true">‹</b>{otherwise.label}</Link> : null
}

/** The way back above a page that scrolls: always in reach. */
export function BackBar({ otherwise, children }: { otherwise?: { to: string; label: string }; children?: ReactNode }) {
  const i = useContext(Place)
  return backTo(trail, i) === null && !otherwise ? null : <div className="back-bar"><Back otherwise={otherwise} />{children}</div>
}
