//! Orders and positions over several days, on minute bars: hand-made stocks with known answers.
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use tl_engine::account::{Account, Limits, PaidFor, StrategyId};
use tl_engine::engine::*;
use tl_engine::feed::VecFeed;
use tl_engine::fees::{Finra, Plan, Role, Schedule};
use tl_engine::house::{AccountId, House};
use tl_engine::strategy::*;
use tl_engine::types::*;
use tl_engine::units::{Shares, StockId, Usd};

const ACC: AccountId = AccountId(1);
const S: StrategyId = StrategyId(1);
const X: StockId = StockId(7);
const DAY: Ts = 86_400 * SEC;

/// Hours and minutes of a day; days begin at 0:00 New York here.
fn at(day: i64, h: i64, m: i64) -> Ts {
    day * DAY + (h * 60 + m) * MINUTE
}
/// The minute that begins at `began`.
fn bar(began: Ts, low: f64, high: f64, volume: f64) -> Event {
    Event::Bar(Bar { ts: began + MINUTE - 1, sym: 0, open: low, low, high, close: low, vwap: (low + high) / 2.0, volume })
}
fn day(d: i64) -> Vec<Event> {
    let e = |h, m, phase| Event::Phase { ts: at(d, h, m), phase };
    vec![e(4, 0, Phase::Day), e(9, 30, Phase::Open), e(16, 0, Phase::Close)]
}

struct Orders {
    at: Vec<(Ts, NewOrder)>,
    heard: Arc<Mutex<Vec<String>>>,
}
impl Strategy for Orders {
    fn on_start(&mut self, ctx: &mut Ctx) {
        for (i, o) in self.at.iter().enumerate() {
            ctx.timer(o.0, i as u64);
        }
    }
    fn on_timer(&mut self, _: Ts, tag: u64, ctx: &mut Ctx) {
        ctx.order(self.at[tag as usize].1);
    }
    fn on_split(&mut self, _: SymId, ratio: f64, _: &mut Ctx) {
        self.heard.lock().unwrap().push(format!("split {ratio}"));
    }
    fn on_gone(&mut self, _: SymId, _: f64, _: &mut Ctx) {
        self.heard.lock().unwrap().push("gone".into());
    }
    fn on_done(&mut self, id: OrderId, filled: u32, why: Done, _: &mut Ctx) {
        self.heard.lock().unwrap().push(format!("{id} {filled} {why:?}"));
    }
}

fn till(side: Side, qty: u32, price: f64, until: Ts, hours: Hours) -> NewOrder {
    NewOrder { sym: 0, side, qty, kind: OrderKind::Till { price, until, hours } }
}
fn buy(qty: u32, price: f64, until: Ts) -> NewOrder {
    till(Side::Buy, qty, price, until, Hours::Regular)
}
fn sell(qty: u32, price: f64, until: Ts) -> NewOrder {
    till(Side::Sell, qty, price, until, Hours::Regular)
}

/// Runs over days 0 to 9 with bars before the first order, so that a price is known; a third of what trades beyond a limit is ours.
fn run(orders: Vec<(Ts, NewOrder)>, events: Vec<Event>) -> (FloorResult, Vec<String>) {
    run_with(BarRule::both(0.25), orders, events)
}
fn run_with(rule: BarRule, orders: Vec<(Ts, NewOrder)>, mut events: Vec<Event>) -> (FloorResult, Vec<String>) {
    events.push(bar(at(0, 9, 35), 10.0, 10.0, 100.0));
    let heard = Arc::new(Mutex::new(vec![]));
    let limits = Limits { order: 1.0, stock: 1.0, from_price: 0.5, orders_a_minute: 100, market_room: None, day_loss: None };
    let account = Account::new(Usd::new(2000.0), Schedule { plan: Plan::Tiered, finra: Finra::Paused }, limits, BTreeMap::from([(S, 1.0)]));
    let floor = Floor {
        name: "days".into(),
        delays: Delays { feed: 0, decide: 0, order: 0, report: 0 },
        rules: FillRules { market: MarketRule::RestUnfilled, limit: LimitRule::MiddleOrQuote, stale_after: None },
        bars: Some(rule),
        house: House::new(BTreeMap::from([(ACC, account)]), None),
        stocks: vec![X],
        seats: vec![Seat { account: ACC, id: S, strategy: Box::new(Orders { at: orders, heard: heard.clone() }) }],
    };
    let names = [Name { symbol: "X".into(), t_active: 0 }];
    let (_, mut r) = run_floors(&mut VecFeed::new(events), &names, vec![floor], 0, at(10, 0, 0));
    let heard = heard.lock().unwrap().clone();
    (r.remove(0), heard)
}
fn fills(r: &FloorResult) -> Vec<(Ts, u32, f64, Role)> {
    r.lane.fills.iter().map(|f| (f.ts + 1, f.qty, f.price, f.role)).collect()
}
fn shares(r: &FloorResult) -> u64 {
    r.house.account(ACC).unwrap().position(S, X).map_or(0, |p| p.shares.count())
}

#[test]
fn a_position_is_held_over_the_weekend_and_sold_at_its_limit() {
    let orders = vec![(at(0, 15, 51), buy(10, 10.0, at(0, 16, 0))), (at(0, 15, 59), sell(10, 12.0, at(9, 16, 0)))];
    let quiet = bar(at(3, 10, 0), 11.0, 11.9, 1e6);
    let events = [day(0), day(3), day(4), vec![bar(at(0, 15, 52), 9.0, 9.9, 1e4), quiet, bar(at(4, 11, 0), 12.5, 12.6, 1e4)]].concat();
    let (r, heard) = run(orders, events);
    assert_eq!(fills(&r), vec![(at(0, 15, 53), 10, 10.0, Role::Waited), (at(4, 11, 1), 10, 12.0, Role::Waited)]);
    assert_eq!(heard, vec!["1 10 Filled", "2 10 Filled"]);
    assert_eq!(shares(&r), 0);
}

#[test]
fn an_order_meets_only_minutes_that_began_after_it() {
    let early = NewOrder { ..buy(10, 10.0, at(0, 15, 55)) };
    let events = |m| [day(0), vec![bar(at(0, 15, m), 9.0, 9.9, 1e4)]].concat();
    assert_eq!(fills(&run(vec![(at(0, 15, 51), early)], events(50)).0), vec![]);
    assert_eq!(fills(&run(vec![(at(0, 15, 51) + 1, early)], events(51)).0), vec![]);
    assert_eq!(fills(&run(vec![(at(0, 15, 51), early)], events(51)).0).len(), 1);
    assert_eq!(fills(&run(vec![(at(0, 15, 51), early)], events(54)).0).len(), 1); // the last minute before its end
    assert_eq!(fills(&run(vec![(at(0, 15, 51), early)], events(55)).0), vec![]);
}

#[test]
fn a_bar_gives_its_share_of_what_lies_beyond_the_limit() {
    // 9 to 11, average 10, 400 shares: $4,000. Half lies below 10, a quarter of that is ours: $500, or 50 shares.
    let events = [day(0), vec![bar(at(0, 15, 51), 9.0, 11.0, 400.0)]].concat();
    assert_eq!(fills(&run(vec![(at(0, 15, 51), buy(100, 10.0, at(0, 16, 0)))], events.clone()).0)[0].1, 50);
    // two orders share it
    let two = vec![(at(0, 15, 51), buy(30, 10.0, at(0, 16, 0))), (at(0, 15, 51), buy(30, 10.0, at(0, 16, 0)))];
    assert_eq!(fills(&run(two, events).0).iter().map(|f| f.1).collect::<Vec<_>>(), vec![30, 20]);
    // only touched: nothing
    let events = [day(0), vec![bar(at(0, 15, 51), 10.0, 11.0, 400.0)]].concat();
    assert_eq!(fills(&run(vec![(at(0, 15, 51), buy(100, 10.0, at(0, 16, 0)))], events).0), vec![]);
}

#[test]
fn small_bars_add_up_to_whole_shares() {
    // each bar offers 10 x 9 x 0.25 = $22.50: two shares at 10, and $2.50 kept for later
    let small = |m| bar(at(0, 15, m), 9.0, 9.0, 10.0);
    let events = [day(0), (51..55).map(small).collect()].concat();
    let (r, _) = run(vec![(at(0, 15, 51), buy(100, 10.0, at(0, 16, 0)))], events);
    assert_eq!(fills(&r).iter().map(|f| f.1).collect::<Vec<_>>(), vec![2, 2, 2, 3]);
}

#[test]
fn an_opening_beyond_the_limit_gives_the_dearer_end_of_its_first_minute_and_only_there() {
    let orders = vec![(at(0, 15, 51), buy(10, 10.0, at(1, 15, 50)))];
    let open = |m| [day(0), day(1), vec![bar(at(1, 9, m), 8.0, 8.5, 1e4)]].concat();
    assert_eq!(fills(&run(orders.clone(), open(30)).0), vec![(at(1, 9, 31), 10, 8.5, Role::Took)]);
    assert_eq!(fills(&run(orders, open(31)).0), vec![(at(1, 9, 32), 10, 10.0, Role::Waited)]);
}

#[test]
fn an_order_for_regular_hours_sleeps_outside_them() {
    let events = [day(0), day(1), vec![bar(at(0, 17, 0), 8.0, 8.5, 1e4), bar(at(1, 9, 29), 8.0, 8.5, 1e4)]].concat();
    let until = at(1, 15, 50);
    assert_eq!(fills(&run(vec![(at(0, 15, 51), buy(10, 10.0, until))], events.clone()).0), vec![]);
    let (r, _) = run(vec![(at(0, 15, 51), till(Side::Buy, 10, 10.0, until, Hours::All))], events);
    assert_eq!(fills(&r)[0].0, at(0, 17, 1));
}

#[test]
fn yesterdays_quote_is_no_price_today() {
    let quote = Event::Quote(Quote { ts: at(0, 15, 59), sym: 0, bid: 9.9, ask: 10.0, bid_size: 500, ask_size: 500 });
    let orders = vec![(at(1, 9, 31), buy(10, 10.0, at(1, 9, 32)))];
    assert_eq!(fills(&run(orders, [day(0), day(1), vec![quote]].concat()).0), vec![]);
}

#[test]
fn a_reverse_split_ends_the_orders_and_pays_the_fraction() {
    let orders = vec![(at(0, 15, 51), buy(105, 10.0, at(0, 16, 0))), (at(0, 15, 59), sell(105, 14.0, at(9, 16, 0))), (at(1, 10, 0), sell(10, 90.0, at(9, 16, 0)))];
    let split = Event::Split { ts: at(1, 4, 0), sym: 0, ratio: 0.1 };
    let events = [day(0), day(1), vec![bar(at(0, 15, 52), 9.0, 9.0, 1e5), split, bar(at(1, 11, 0), 95.0, 96.0, 1e5)]].concat();
    let (r, heard) = run(orders, events);
    assert_eq!(heard, vec!["1 105 Filled", "2 0 Removed", "split 0.1", "3 10 Filled"]);
    let paid: Vec<_> = r.booked.iter().filter_map(|b| if let Entry::Paid(p) = b.2 { Some((p.why, p.shares, p.usd)) } else { None }).collect();
    assert_eq!(paid, vec![(PaidFor::Fraction, 0.5, Usd::new(45.0))]); // half a share at 9 x 10
    assert_eq!((shares(&r), r.lane.fills[1].qty), (0, 10));
}

#[test]
fn an_order_that_waited_for_the_open_gets_the_price_of_the_opening_not_its_limit() {
    let orders = vec![(at(0, 15, 51), buy(100, 10.0, at(0, 16, 0))), (at(0, 15, 59), sell(100, 12.0, at(9, 16, 0)))];
    let quote = Event::Quote(Quote { ts: at(1, 9, 30) + SEC, sym: 0, bid: 14.0, ask: 14.5, bid_size: 60, ask_size: 500 });
    let events = [day(0), day(1), vec![bar(at(0, 15, 52), 9.0, 9.0, 1e5), quote, bar(at(1, 9, 30), 13.0, 15.0, 1e5)]].concat();
    let f = fills(&run(orders, events).0);
    assert_eq!([(f[1].1, f[1].2), (f[2].1, f[2].2)], [(60, 14.0), (40, 13.0)]);
}

#[test]
fn an_opening_is_charged_as_waiting_only_where_the_rule_says_so() {
    let orders = vec![(at(0, 15, 51), buy(100, 10.0, at(0, 16, 0))), (at(0, 15, 59), sell(100, 12.0, at(9, 16, 0)))];
    let quote = Event::Quote(Quote { ts: at(1, 9, 30) + SEC, sym: 0, bid: 14.0, ask: 14.5, bid_size: 60, ask_size: 500 });
    let events = [day(0), day(1), vec![bar(at(0, 15, 52), 9.0, 9.0, 1e5), quote, bar(at(1, 9, 30), 13.0, 15.0, 1e5)]].concat();
    let f = |opening_waits| fills(&run_with(BarRule { opening_waits, ..BarRule::both(0.25) }, orders.clone(), events.clone()).0);
    let (took, waited) = (f(false), f(true));
    let same = |x: &[(Ts, u32, f64, Role)]| x.iter().map(|f| (f.0, f.1, f.2)).collect::<Vec<_>>();
    assert_eq!(same(&took), same(&waited));
    assert_eq!((took[1].3, took[2].3, waited[1].3, waited[2].3), (Role::Took, Role::Took, Role::Waited, Role::Waited));
}

#[test]
fn an_opening_beyond_the_limit_pays_only_the_limit_where_the_side_asks_for_it() {
    let orders = vec![(at(0, 15, 51), buy(100, 10.0, at(1, 16, 0))), (at(1, 15, 59), sell(100, 12.0, at(9, 16, 0)))];
    let quote = Event::Quote(Quote { ts: at(2, 9, 30) + SEC, sym: 0, bid: 14.0, ask: 14.5, bid_size: 60, ask_size: 500 });
    let events = [day(0), day(1), day(2), vec![bar(at(1, 9, 30), 8.0, 9.0, 1e5), quote, bar(at(2, 9, 30), 13.0, 15.0, 1e5)]].concat();
    let sell_only = BarRule { sell: BarShare { limit_only: true, ..BarRule::both(0.25).sell }, ..BarRule::both(0.25) };
    let f = |rule| fills(&run_with(rule, orders.clone(), events.clone()).0).iter().map(|f| (f.1, f.2)).collect::<Vec<_>>();
    assert_eq!(f(BarRule::both(0.25)), vec![(100, 9.0), (60, 14.0), (40, 13.0)]);
    assert_eq!(f(sell_only), vec![(100, 9.0), (60, 12.0), (40, 12.0)]);
}

#[test]
fn a_dividend_is_paid_to_the_holder_and_the_order_stays() {
    let orders = vec![(at(0, 15, 51), buy(100, 10.0, at(0, 16, 0))), (at(0, 15, 59), sell(100, 14.0, at(9, 16, 0)))];
    let pays = Event::Dividend { ts: at(1, 4, 0), sym: 0, a_share: 0.25 };
    let (r, heard) = run(orders, [day(0), day(1), vec![bar(at(0, 15, 52), 9.0, 9.0, 1e5), pays, bar(at(1, 11, 0), 15.0, 16.0, 1e5)]].concat());
    assert_eq!(heard, vec!["1 100 Filled", "2 100 Filled"]);
    let paid: Vec<_> = r.booked.iter().filter_map(|b| if let Entry::Paid(p) = b.2 { Some((p.why, p.shares, p.usd)) } else { None }).collect();
    assert_eq!(paid, vec![(PaidFor::Dividend, 100.0, Usd::new(25.0))]);
}

#[test]
fn a_stock_that_ends_pays_what_it_is_worth() {
    let orders = vec![(at(0, 15, 51), buy(100, 10.0, at(0, 16, 0))), (at(0, 15, 59), sell(100, 14.0, at(9, 16, 0)))];
    let events = [day(0), day(1), vec![bar(at(0, 15, 52), 9.0, 9.0, 1e5), Event::Gone { ts: at(1, 4, 0), sym: 0, a_share: 3.5 }]].concat();
    let (r, heard) = run(orders, events);
    assert_eq!(heard, vec!["1 100 Filled", "2 0 Removed", "gone"]);
    let a = r.house.account(ACC).unwrap();
    let Entry::Trade(b) = r.booked[0].2 else { panic!() };
    assert_eq!(a.free(), Usd::new(2000.0 - 1000.0 + 350.0) - b.fee);
    assert_eq!(b.shares, Shares::new(100));
}
