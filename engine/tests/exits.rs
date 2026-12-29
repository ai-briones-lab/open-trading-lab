//! Stops, and exits that share the shares of one order: on bars and on ticks, with known answers.
use tl_engine::engine::*;
use tl_engine::feed::VecFeed;
use tl_engine::strategy::*;
use tl_engine::types::*;

fn at(h: i64, m: i64) -> Ts {
    1_719_806_400_000_000_000 + (h * 60 + m) * MINUTE
}
fn bar(m: i64, [open, high, low, close]: [f64; 4]) -> Event {
    Event::Bar(Bar { ts: at(10, m + 1) - 1, sym: 0, open, low, high, close, vwap: (low + high) / 2.0, volume: 1e6 })
}
fn quote(ts: Ts, bid: f64, size: u32) -> Event {
    Event::Quote(Quote { ts, sym: 0, bid, ask: bid + 0.1, bid_size: size, ask_size: size })
}
fn print(ts: Ts, price: f64) -> Event {
    Event::Trade(Trade { ts, sym: 0, price, size: 1000, off_exchange: false, class: TradeClass::Regular })
}

/// Sends its orders by the clock: (when, the order it closes, order).
struct Orders(Vec<(Ts, Option<OrderId>, NewOrder)>);
impl Strategy for Orders {
    fn on_start(&mut self, ctx: &mut Ctx) {
        for (i, o) in self.0.iter().enumerate() {
            ctx.timer(o.0, i as u64);
        }
    }
    fn on_timer(&mut self, _: Ts, i: u64, ctx: &mut Ctx) {
        let (_, parent, o) = self.0[i as usize];
        match parent {
            Some(p) => ctx.exit(p, o),
            None => ctx.order(o),
        };
    }
}
type Out = (Vec<(OrderId, u32, f64)>, Vec<Done>);

fn run(orders: Vec<(Ts, Option<OrderId>, NewOrder)>, mut events: Vec<Event>, bars: bool) -> Out {
    let phase = |h, m, phase| Event::Phase { ts: at(h, m), phase };
    events.extend([phase(4, 0, Phase::Day), phase(9, 30, Phase::Open), phase(16, 0, Phase::Close)]);
    events.sort_by_key(Event::key);
    let lane = Lane {
        name: "x".into(),
        delays: Delays { feed: 0, decide: 0, order: 0, report: 0 },
        rules: FillRules { market: MarketRule::RestFollows { limit: MINUTE }, limit: LimitRule::Middle, stale_after: None },
        strategy: Box::new(Orders(orders)),
    };
    let names = [Name { symbol: "X".into(), t_active: 0 }];
    let feed = &mut VecFeed::new(events);
    let r = if bars {
        run_bars(feed, &names, vec![(lane, BarRule { market: Some(0.0), ..BarRule::both(1.0) })], at(0, 0), at(20, 0))
    } else {
        run_day(feed, &names, vec![lane], at(0, 0), at(20, 0))
    };
    let l = &r.lanes[0];
    (l.fills.iter().map(|f| (f.order, f.qty, f.price)).collect(), l.orders.iter().map(|o| o.done).collect())
}
fn o(side: Side, qty: u32, kind: OrderKind) -> NewOrder {
    NewOrder { sym: 0, side, qty, kind }
}
fn stop(price: f64) -> OrderKind {
    OrderKind::Stop { price, until: at(16, 0), hours: Hours::Regular }
}
fn limit(price: f64) -> OrderKind {
    OrderKind::Till { price, until: at(16, 0), hours: Hours::Regular }
}
use OrderKind::{AtClose, Market};
use Side::{Buy, Sell};

/// Bought at 10:00 with a stop at 9, a limit at 11 and an order for the close.
fn bracket(minutes: Vec<Event>) -> Out {
    let t = at(10, 0);
    let all = [(t, None, o(Buy, 10, Market)), (t, Some(1), o(Sell, 10, stop(9.0))), (t, Some(1), o(Sell, 10, limit(11.0))), (t, Some(1), o(Sell, 10, AtClose))];
    run(all.to_vec(), minutes, true)
}
const FLAT: [f64; 4] = [10.0, 10.0, 10.0, 10.0];

#[test]
fn a_stop_pays_its_price_or_the_opening_beyond_it_and_ends_the_other_exits() {
    let gone = vec![Done::Filled, Done::Filled, Done::NothingLeft, Done::NothingLeft];
    let r = bracket(vec![bar(0, FLAT), bar(1, [10.0, 10.0, 8.0, 10.0]), bar(2, [10.0, 12.0, 10.0, 12.0])]);
    assert_eq!(r, (vec![(1, 10, 10.0), (2, 10, 9.0)], gone.clone()));
    let r = bracket(vec![bar(0, FLAT), bar(1, [8.5, 12.0, 8.0, 10.0])]);
    assert_eq!(r, (vec![(1, 10, 10.0), (2, 10, 8.5)], gone.clone()));
    // in the minute of the purchase too
    assert_eq!(bracket(vec![bar(0, [10.0, 10.0, 8.0, 9.5])]).0, vec![(1, 10, 10.0), (2, 10, 9.0)]);
}

#[test]
fn when_a_minute_reaches_both_the_stop_counts_unless_it_opened_beyond_the_limit() {
    assert_eq!(bracket(vec![bar(0, FLAT), bar(1, [10.0, 12.0, 8.0, 10.0])]).0[1], (2, 10, 9.0));
    let r = bracket(vec![bar(0, FLAT), bar(1, [11.5, 12.0, 8.0, 10.0])]);
    assert_eq!((r.0[1], r.1), ((3, 10, 11.0), vec![Done::Filled, Done::NothingLeft, Done::Filled, Done::NothingLeft]));
}

#[test]
fn nothing_is_sold_that_was_not_bought_and_the_rest_goes_at_the_close() {
    // the price is under the stop before anything is bought: 10:00 has no trades, the purchase is filled at 10:01
    let r = bracket(vec![bar(1, FLAT), bar(5, [10.0, 10.5, 9.5, 10.5])]);
    assert_eq!(r, (vec![(1, 10, 10.0), (4, 10, 10.5)], vec![Done::Filled, Done::Expired, Done::Expired, Done::Filled]));
    // never bought: all of it ends
    assert_eq!(bracket(vec![]), (vec![], vec![Done::Expired, Done::Expired, Done::Expired, Done::NoQuote]));
}

#[test]
fn a_short_is_stopped_above() {
    let t = at(10, 0);
    let r = run(vec![(t, None, o(Sell, 5, Market)), (t, Some(1), o(Buy, 5, stop(11.0)))], vec![bar(0, FLAT), bar(1, [10.0, 11.0, 9.0, 9.0])], true);
    assert_eq!(r.0, vec![(1, 5, 10.0), (2, 5, 11.0)]);
}

#[test]
fn on_ticks_a_print_sets_the_stop_off_and_the_quotes_fill_it() {
    let (t, s) = (at(10, 0), SEC);
    let orders = vec![(t, None, o(Buy, 10, Market)), (t, Some(1), o(Sell, 10, stop(9.0))), (t, Some(1), o(Sell, 10, limit(12.0)))];
    // a quote below the stop is no trade; the print at 9 is; 4 shares at the bid of that moment, the rest at the next
    let events = vec![quote(t - s, 10.0, 100), quote(t + s, 8.9, 100), quote(t + 2 * s, 9.0, 4), print(t + 3 * s, 9.0), quote(t + 4 * s, 8.8, 100), print(t + 5 * s, 13.0)];
    let r = run(orders, events, false);
    assert_eq!(r, (vec![(1, 10, 10.1), (2, 4, 9.0), (2, 6, 8.8)], vec![Done::Filled, Done::Filled, Done::NothingLeft]));
}

#[test]
fn two_exits_never_close_more_than_was_opened() {
    let (t, s) = (at(10, 0), SEC);
    // the market exit gets 6 of 10, the limit only the other 4
    let orders = vec![(t, None, o(Buy, 10, Market)), (t, Some(1), o(Sell, 10, limit(12.0))), (t + 2 * s, Some(1), o(Sell, 6, Market)), (t + 9 * s, Some(1), o(Sell, 10, Market))];
    let r = run(orders, vec![quote(t - s, 10.0, 100), print(t + 3 * s, 13.0), quote(t + 8 * s, 13.0, 100)], false);
    assert_eq!(r, (vec![(1, 10, 10.1), (3, 6, 10.0), (2, 4, 12.0)], vec![Done::Filled, Done::NothingLeft, Done::Filled, Done::NothingLeft]));
}

#[test]
fn a_stop_is_moved_by_a_new_one_beside_it_and_the_end_of_the_old() {
    // both are there from 10:02 on; the old one ends at its time
    let old = OrderKind::Stop { price: 9.0, until: at(10, 2), hours: Hours::Regular };
    let orders = vec![(at(10, 0), None, o(Buy, 10, Market)), (at(10, 0), Some(1), o(Sell, 10, old)), (at(10, 2), Some(1), o(Sell, 10, stop(9.8)))];
    let r = run(orders, vec![bar(0, FLAT), bar(1, [10.0, 10.0, 9.7, 10.0]), bar(2, [10.0, 10.0, 9.5, 10.0])], true);
    assert_eq!(r, (vec![(1, 10, 10.0), (3, 10, 9.8)], vec![Done::Filled, Done::Expired, Done::Filled]));
}

#[test]
fn an_exit_on_the_side_of_its_order_or_for_no_order_is_rejected() {
    let t = at(10, 0);
    let r = run(vec![(t, None, o(Buy, 1, Market)), (t, Some(1), o(Buy, 1, stop(11.0))), (t, Some(9), o(Sell, 1, Market))], vec![bar(0, FLAT)], true);
    assert_eq!(r.1, vec![Done::Filled, Done::Rejected, Done::Rejected]);
}

#[test]
fn an_exit_for_the_close_is_taken_while_its_order_waits_for_the_open() {
    let buy = (at(9, 0), None, o(Side::Buy, 100, OrderKind::Market));
    let out = (at(9, 0), Some(1), o(Side::Sell, 100, OrderKind::AtClose));
    let r = run(vec![buy, out], vec![bar(0, [10.0, 10.0, 10.0, 10.0]), bar(1, [11.0, 12.0, 11.0, 12.0])], true);
    assert_eq!(r, (vec![(1, 100, 10.0), (2, 100, 12.0)], vec![Done::Filled, Done::Filled]));
    // the order is never filled: nothing to give back
    let low = (at(9, 0), None, o(Side::Buy, 100, OrderKind::Limit { price: 5.0, ttl: 90 * MINUTE }));
    assert_eq!(run(vec![low, out], vec![bar(0, [10.0; 4])], true), (vec![], vec![Done::Expired, Done::NothingLeft]));
}
