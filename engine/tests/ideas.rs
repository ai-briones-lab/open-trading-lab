//! Market orders on minute bars, and what a run of ideas makes of them: hand-made minutes with known answers.
use tl_engine::engine::*;
use tl_engine::feed::VecFeed;
use tl_engine::ideas::{summary, trips, Trip};
use tl_engine::strategy::*;
use tl_engine::types::*;

const DAY: Ts = 86_400 * SEC;

/// 2024-07-01 and the days after, New York time.
fn at(day: i64, h: i64, m: i64) -> Ts {
    1_719_806_400_000_000_000 + day * DAY + (h * 60 + m) * MINUTE
}
fn bar(began: Ts, open: f64, close: f64, volume: f64) -> Event {
    let (low, high) = (open.min(close), open.max(close));
    Event::Bar(Bar { ts: began + MINUTE - 1, sym: 0, open, low, high, close, vwap: (low + high) / 2.0, volume })
}
fn day(d: i64) -> Vec<Event> {
    let e = |h, m, phase| Event::Phase { ts: at(d, h, m), phase };
    vec![e(4, 0, Phase::Day), e(9, 30, Phase::Open), e(16, 0, Phase::Close)]
}

struct Orders(Vec<(Ts, NewOrder)>);
impl Strategy for Orders {
    fn on_start(&mut self, ctx: &mut Ctx) {
        for (i, o) in self.0.iter().enumerate() {
            ctx.timer(o.0, i as u64);
        }
    }
    fn on_timer(&mut self, _: Ts, i: u64, ctx: &mut Ctx) {
        ctx.order(self.0[i as usize].1);
    }
}

fn order(side: Side, qty: u32, kind: OrderKind) -> NewOrder {
    NewOrder { sym: 0, side, qty, kind }
}
/// A quarter of each minute's shares is ours, half the spread is 1%.
fn run(orders: Vec<(Ts, NewOrder)>, delay: Ts, mut events: Vec<Event>) -> LaneResult {
    events.sort_by_key(Event::key);
    let lane = Lane {
        name: "x".into(),
        delays: Delays { feed: 0, decide: 0, order: delay, report: 0 },
        rules: FillRules { market: MarketRule::RestUnfilled, limit: LimitRule::Middle, stale_after: None },
        strategy: Box::new(Orders(orders)),
    };
    let names = [Name { symbol: "X".into(), t_active: 0 }];
    let rule = BarRule { market: Some(0.01), ..BarRule::both(0.25) };
    run_bars(&mut VecFeed::new(events), &names, vec![(lane, rule)], at(0, 0, 0), at(5, 0, 0)).lanes.remove(0)
}
/// (minute the fill lies in, shares, price)
fn fills(r: &LaneResult) -> Vec<(Ts, u32, f64)> {
    r.fills.iter().map(|f| (f.ts + 1 - MINUTE, f.qty, f.price)).collect()
}
use OrderKind::{AtClose, Market};
use Side::{Buy, Sell};

#[test]
fn a_market_order_gets_the_opening_price_of_the_next_minute_that_trades() {
    // nobody trades at 10:00 and 10:01
    let events = [day(0), vec![bar(at(0, 9, 59), 9.0, 9.5, 1e4), bar(at(0, 10, 2), 10.0, 12.0, 1e4), bar(at(0, 10, 3), 20.0, 20.0, 1e4)]].concat();
    let r = run(vec![(at(0, 10, 0), order(Buy, 10, Market))], 0, events.clone());
    assert_eq!(fills(&r), vec![(at(0, 10, 2), 10, 10.0 * 1.01)]);
    let r = run(vec![(at(0, 10, 0), order(Sell, 10, Market))], 0, events);
    assert_eq!(fills(&r), vec![(at(0, 10, 2), 10, 10.0 * 0.99)]);
}

#[test]
fn an_order_that_comes_after_a_minute_began_waits_for_the_next() {
    let events = [day(0), vec![bar(at(0, 10, 0), 10.0, 10.0, 1e4), bar(at(0, 10, 1), 11.0, 11.0, 1e4)]].concat();
    let first = |delay| fills(&run(vec![(at(0, 10, 0), order(Buy, 1, Market))], delay, events.clone()))[0].0;
    assert_eq!(first(200 * MS), at(0, 10, 0), "a second is not seen on a bar");
    assert_eq!(first(SEC + 1), at(0, 10, 1));
}

#[test]
fn a_minute_gives_its_share_and_the_rest_goes_on_until_the_close() {
    let minutes = vec![bar(at(0, 15, 58), 10.0, 10.0, 100.0), bar(at(0, 15, 59), 11.0, 11.0, 100.0)];
    let events = [day(0), minutes, day(1), vec![bar(at(1, 9, 30), 12.0, 12.0, 1e6)]].concat();
    // two orders share the 25 of a minute, first come first served
    let r = run(vec![(at(0, 15, 58), order(Buy, 30, Market)), (at(0, 15, 58), order(Buy, 30, Market))], 0, events);
    assert_eq!(fills(&r).iter().map(|f| f.1).collect::<Vec<_>>(), vec![25, 5, 20]);
    assert_eq!((r.orders[0].done, r.orders[1].done, r.orders[1].filled), (Done::Filled, Done::Expired, 20));
}

#[test]
fn outside_regular_trading_a_market_order_waits_for_the_open() {
    let events = [day(0), day(1), vec![bar(at(0, 17, 0), 9.0, 9.0, 1e4), bar(at(1, 8, 0), 9.0, 9.0, 1e4), bar(at(1, 9, 30), 12.0, 12.0, 1e4)]].concat();
    let r = run(vec![(at(0, 16, 30), order(Buy, 1, Market))], 0, events);
    assert_eq!(fills(&r), vec![(at(1, 9, 30), 1, 12.0 * 1.01)]);
}

#[test]
fn an_order_for_the_close_gets_the_last_regular_price() {
    let events = [day(0), vec![bar(at(0, 15, 57), 10.0, 14.0, 10.0), bar(at(0, 16, 5), 90.0, 90.0, 1e4)]].concat();
    let r = run(vec![(at(0, 15, 50), order(Sell, 500, AtClose))], 0, events.clone());
    assert_eq!(r.fills.iter().map(|f| (f.ts, f.qty, f.price)).collect::<Vec<_>>(), vec![(at(0, 16, 0), 500, 14.0 * 0.99)]);
    // before the open it waits for the day's close, not for the price before the open
    let early = [events.clone(), vec![bar(at(0, 8, 0), 50.0, 50.0, 1e4)]].concat();
    assert_eq!(fills(&run(vec![(at(0, 8, 30), order(Sell, 5, AtClose))], 0, early)), vec![(at(0, 16, 0) + 1 - MINUTE, 5, 14.0 * 0.99)]);
    // too late, and on a day without a price
    assert_eq!(run(vec![(at(0, 16, 0) + 1, order(Sell, 5, AtClose))], 0, events).orders[0].done, Done::NoQuote);
    assert_eq!(run(vec![(at(0, 15, 50), order(Sell, 5, AtClose))], 0, day(0)).orders[0].done, Done::NoQuote);
}

fn fill(side: Side, qty: u32, price: f64, ts: Ts) -> Fill {
    Fill { order: 1, sym: 0, side, qty, price, ts, quote: None, role: tl_engine::fees::Role::Took }
}

#[test]
fn a_turn_to_the_other_side_ends_one_trip_and_begins_the_next() {
    let f = [fill(Buy, 10, 10.0, at(0, 10, 0)), fill(Buy, 10, 12.0, at(0, 10, 1)), fill(Sell, 50, 22.0, at(0, 11, 0)), fill(Buy, 30, 11.0, at(0, 12, 0))];
    let t = trips(&f).unwrap();
    let long = Trip { sym: 0, side: Buy, shares: 20, opened: at(0, 10, 0), closed: at(0, 11, 0), entry: 11.0, exit: 22.0 };
    let short = Trip { sym: 0, side: Sell, shares: 30, opened: at(0, 11, 0), closed: at(0, 12, 0), entry: 22.0, exit: 11.0 };
    assert_eq!(t, vec![long, short]);
    assert_eq!((long.gain(), short.gain()), (1.0, 0.5));
    let s = summary(&t);
    assert_eq!((s.trips, s.mean, s.median, s.without_best, s.won, s.years), (2, 7500.0, 7500.0, 5000.0, 1.0, vec![(2024, 2, 7500.0)]));
}

#[test]
fn what_is_held_over_a_night_or_at_the_end_is_an_error() {
    assert!(trips(&[fill(Buy, 1, 1.0, at(0, 10, 0)), fill(Sell, 1, 1.0, at(1, 10, 0))]).is_err());
    assert!(trips(&[fill(Buy, 2, 1.0, at(0, 10, 0)), fill(Sell, 1, 1.0, at(0, 11, 0))]).is_err());
}
