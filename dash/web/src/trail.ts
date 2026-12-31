// The way one came: each page opened with what it needs to look the same again. The browser numbers the pages of its
// history; the stops here have the same numbers. No browser in this file, so that the tests can run it.

export interface Stop {
  /** The address, with its filters. */
  at: string
  /** Opened with the buttons for the pages, not from inside another page. */
  tab: boolean
  scroll: number
  /** What was opened, typed or chosen on the page; `of` says for which trade or filter it holds. */
  kept: Record<string, { of: string; value: unknown }>
}
/** `last`: the stop where each page was seen last. */
export interface Trail { stops: Record<number, Stop>; last: Record<string, Stop> }

export const empty = (): Trail => ({ stops: {}, last: {} })

const NAMES: Record<string, string> = { '/trades': 'Trades', '/strategies': 'Strategies', '/chart': 'Chart', '/live': 'Live', '/report': 'Report' }
/** The first part of an address: which page it is. */
export const page = (at: string) => `/${at.split(/[?/]/)[1] ?? ''}`

/** Arrives at stop `i`: a new one when `pushed`, else one that was there before, unless it is unknown. */
export function arrive(trail: Trail, i: number, at: string, pushed: boolean, tab: boolean): void {
  if (pushed) for (const n of Object.keys(trail.stops)) if (Number(n) >= i) delete trail.stops[Number(n)]
  if (trail.stops[i]?.at !== at) {
    const old = tab ? trail.last[page(at)] : undefined
    trail.stops[i] = old?.at === at ? { ...structuredClone(old), tab } : { at, tab, scroll: 0, kept: {} }
  }
  trail.last[page(at)] = trail.stops[i]
}

/** The page shown changed its own address, as a filter does. */
export function changed(trail: Trail, i: number, at: string): void {
  trail.stops[i].at = at
  trail.last[page(at)] = trail.stops[i]
}

/** What to write on the way back from stop `i`; null when it was not opened from another page. */
export function backTo(trail: Trail, i: number): string | null {
  const from = trail.stops[i - 1], here = trail.stops[i]
  if (!from || !here || here.tab) return null
  return page(from.at) === page(here.at) ? 'Back' : NAMES[page(from.at)] ?? 'Back'
}

/** Where the button of a page leads: to how that page was left, or to its beginning when it is shown already. */
export const tabTo = (trail: Trail, root: string, shown: string) => page(shown) === root ? root : trail.last[root]?.at ?? root

/** What the page kept under a name, or its first value, which is kept from then on. */
export function recall<T>(stop: Stop, name: string, of: string, first: () => T): T {
  const k = stop.kept[name]
  if (k?.of === of) return k.value as T
  const value = first()
  stop.kept[name] = { of, value }
  return value
}
