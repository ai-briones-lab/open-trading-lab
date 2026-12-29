import type { IChartApi } from 'lightweight-charts'

// lightweight-charts waits for the end of a touch it saw begin. When the phone takes the touch away (a system gesture, a third
// finger) that end never comes: the library then takes the next tap anywhere on the page for it and swallows it, so that a
// button does nothing, and it ignores the next drag. Here every touch on the chart gets its end, and the taps outside stay theirs.
export function endTouches(box: HTMLElement): () => void {
  const down = new Map<number, Touch>()
  const end = (at: EventTarget, lost: Touch[]) => {
    for (const t of lost) down.delete(t.identifier)
    at.dispatchEvent(new TouchEvent('touchend', { bubbles: true, cancelable: true, touches: [], targetTouches: [], changedTouches: lost }))
  }
  const start = (e: TouchEvent) => {
    const here = new Set(Array.from(e.touches, t => t.identifier))
    const lost = [...down.values()].filter(t => !here.has(t.identifier))
    if (lost.length) end(lost[0].target, lost)
    for (const t of e.changedTouches) down.set(t.identifier, t)
  }
  const ended = (e: TouchEvent) => { for (const t of e.changedTouches) down.delete(t.identifier) }
  const cancelled = (e: TouchEvent) => { if (e.target) end(e.target, [...e.changedTouches]) }
  const outside = (e: TouchEvent) => { if (!(e.target instanceof Node && box.contains(e.target))) e.stopPropagation() }
  const root = document.getElementById('root')!
  box.addEventListener('touchstart', start, { capture: true, passive: true })
  box.addEventListener('touchend', ended, { capture: true, passive: true })
  box.addEventListener('touchcancel', cancelled)
  root.addEventListener('touchend', outside)
  root.addEventListener('touchmove', outside, { passive: true })
  return () => {
    box.removeEventListener('touchstart', start, { capture: true }); box.removeEventListener('touchend', ended, { capture: true }); box.removeEventListener('touchcancel', cancelled)
    root.removeEventListener('touchend', outside); root.removeEventListener('touchmove', outside)
  }
}

/** Two fingers on the chart: what is under them stays under them. The library's own pinch zooms out many times slower than in. */
export function pinch(box: HTMLElement, chart: IChartApi, busy: (on: boolean) => void): () => void {
  let held: { apart: number; at: number; wide: number } | null = null
  const read = (e: TouchEvent) => {
    const left = box.getBoundingClientRect().left, [a, b] = [e.touches[0].clientX - left, e.touches[1].clientX - left]
    return { apart: Math.max(12, Math.hypot(a - b, e.touches[0].clientY - e.touches[1].clientY)), share: (a + b) / 2 / chart.timeScale().width() }
  }
  const start = (e: TouchEvent) => {
    const r = chart.timeScale().getVisibleLogicalRange()
    if (e.touches.length !== 2 || !r) { stop(); return }
    const { apart, share } = read(e), wide = r.to - r.from
    held = { apart, at: r.from + share * wide, wide }
    busy(true)
  }
  const move = (e: TouchEvent) => {
    if (!held || e.touches.length !== 2) return
    e.preventDefault()
    const { apart, share } = read(e), wide = Math.max(8, held.wide * held.apart / apart), from = held.at - share * wide
    chart.timeScale().setVisibleLogicalRange({ from, to: from + wide })
  }
  const stop = () => { if (held) { held = null; busy(false) } }
  const end = (e: TouchEvent) => { if (e.touches.length < 2) stop() }
  box.addEventListener('touchstart', start, { passive: true }); box.addEventListener('touchmove', move, { passive: false }); box.addEventListener('touchend', end); box.addEventListener('touchcancel', stop)
  return () => { box.removeEventListener('touchstart', start); box.removeEventListener('touchmove', move); box.removeEventListener('touchend', end); box.removeEventListener('touchcancel', stop) }
}
