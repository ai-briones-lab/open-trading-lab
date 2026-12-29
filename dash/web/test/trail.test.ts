import assert from 'node:assert/strict'
import { test } from 'node:test'
import { arrive, backTo, changed, empty, recall, tabTo } from '../src/trail.ts'

const LIST = '/trades?source=qqq&sort=gain'

test('a trade of a list leads back to the list, with its filters, place and what was open', () => {
  const t = empty()
  arrive(t, 0, '/', false, false)
  arrive(t, 1, '/trades', true, true)
  changed(t, 1, LIST)
  t.stops[1].scroll = 900
  recall(t.stops[1], 'pages', 'x', () => 3)
  arrive(t, 2, '/chart?source=qqq&sort=gain&i=7', true, false)
  assert.equal(backTo(t, 2), 'Trades')
  changed(t, 2, '/chart?source=qqq&sort=gain&i=9') // the next trades, on the same page
  arrive(t, 1, LIST, false, false)
  assert.equal(t.stops[1].scroll, 900)
  assert.equal(recall(t.stops[1], 'pages', 'x', () => 0), 3)
})

test('what was kept for one filter does not hold for another', () => {
  const t = empty()
  arrive(t, 0, LIST, false, false)
  recall(t.stops[0], 'pages', 'a', () => 3)
  assert.equal(recall(t.stops[0], 'pages', 'b', () => 0), 0)
})

test('a page opened anew begins at its top, also under a number used before', () => {
  const t = empty()
  arrive(t, 0, '/strategies', false, false)
  arrive(t, 1, '/report/a.md', true, false)
  t.stops[1].scroll = 500
  arrive(t, 2, '/report/b.md', true, false)
  assert.equal(backTo(t, 2), 'Back') // from a report to a report
  arrive(t, 0, '/strategies', false, false)
  arrive(t, 1, '/report/a.md', true, false)
  assert.equal(t.stops[1].scroll, 0)
  assert.equal(t.stops[2], undefined)
})

test('the button of a page leads to how it was left, a second press to its beginning', () => {
  const t = empty()
  arrive(t, 0, LIST, false, false)
  t.stops[0].scroll = 700
  arrive(t, 1, '/chart?i=3', true, false)
  assert.equal(tabTo(t, '/trades', '/chart'), LIST)
  arrive(t, 2, LIST, true, true)
  assert.equal(t.stops[2].scroll, 700)
  assert.equal(backTo(t, 2), null) // not opened from the chart
  t.stops[2].scroll = 10
  assert.equal(t.stops[0].scroll, 700) // a copy: the older one stays as it was
  assert.equal(tabTo(t, '/trades', '/trades'), '/trades')
  assert.equal(tabTo(t, '/strategies', '/trades'), '/strategies')
})

test('a stop that is not known, or holds another address, begins anew', () => {
  const t = empty()
  arrive(t, 4, '/chart?symbol=SPY', false, false)
  assert.equal(backTo(t, 4), null)
  t.stops[4].scroll = 5
  arrive(t, 4, '/trades', false, false)
  assert.equal(t.stops[4].scroll, 0)
})
