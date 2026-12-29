//! What stops purchases in a run: prices that no longer arrive, a broker that differs, a hand. Sales go on, and only the account concerned stops.
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use tl_engine::account::{Account, Alert, Limits, Refusal, Stop, StrategyId};
use tl_engine::engine::*;
use tl_engine::feed::{Feed, Quiet, VecFeed};
use tl_engine::fees::{Finra, Plan, Schedule};
use tl_engine::house::{AccountId, House};
use tl_engine::strategy::*;
use tl_engine::types::*;
use tl_engine::units::{StockId, Usd};

const ONE: AccountId = AccountId(1);
const TWO: AccountId = AccountId(2);
const ME: StrategyId = StrategyId(1);

type Heard = Arc<Mutex<Vec<(AccountId, i64, Stop, bool)>>>;

/// Buys a share every ten seconds from the fifth on, and sells one two seconds later.
struct Steady {
    account: AccountId,
    heard: Heard,
}

impl Strategy for Steady {
    fn on_start(&mut self, ctx: &mut Ctx) {
        for s in (5..100).step_by(10) {
            ctx.timer(s * SEC, 0);
            ctx.timer((s + 2) * SEC, 1);
        }
    }
    fn on_timer(&mut self, _at: Ts, tag: u64, ctx: &mut Ctx) {
        let (side, price) = if tag == 0 { (Side::Buy, 10.0) } else { (Side::Sell, 9.9) };
        ctx.order(NewOrder { sym: 0, side, qty: 1 + (tag == 0) as u32, kind: OrderKind::Limit { price, ttl: SEC } });
    }
    fn on_stop(&mut self, why: Stop, on: bool, ctx: &mut Ctx) {
        self.heard.lock().unwrap().push((self.account, ctx.now() / SEC, why, on));
    }
}

fn quote(s: i64) -> Event {
    Event::Quote(Quote { ts: s * SEC, sym: 0, bid: 9.9, ask: 10.0, bid_size: 100, ask_size: 100 })
}

fn run(feed: &mut dyn Feed) -> (FloorResult, Vec<(AccountId, i64, Stop, bool)>) {
    let heard = Heard::default();
    let account = || {
        let limits = Limits { order: 1.0, stock: 1.0, from_price: 0.2, orders_a_minute: 100, market_room: None, day_loss: None };
        Account::new(Usd::new(1000.0), Schedule { plan: Plan::Tiered, finra: Finra::Paused }, limits, BTreeMap::from([(ME, 1.0)]))
    };
    let floor = Floor {
        name: "test".into(),
        delays: Delays { feed: 0, decide: 0, order: 0, report: 0 },
        rules: FillRules { market: MarketRule::RestUnfilled, limit: LimitRule::Middle, stale_after: None },
        bars: None,
        house: House::new(BTreeMap::from([(ONE, account()), (TWO, account())]), None),
        stocks: vec![StockId(7)],
        seats: [ONE, TWO].map(|a| Seat { account: a, id: ME, strategy: Box::new(Steady { account: a, heard: heard.clone() }) }).into(),
    };
    let (_, mut r) = run_floors(feed, &[Name { symbol: "X".into(), t_active: 0 }], vec![floor], 0, 100 * SEC);
    let heard = heard.lock().unwrap().clone();
    (r.remove(0), heard)
}

/// The seconds at which an account's purchases were refused, by the reason, and those of its sales that were not filled.
fn refused(r: &FloorResult, account: AccountId) -> (Vec<(i64, Stop)>, Vec<i64>) {
    // both send at the same moments, the first account first
    let mine = r.lane.orders.iter().enumerate().filter(|(i, _)| i % 2 == (account == TWO) as usize).map(|(_, o)| o);
    let (mut buys, mut sales) = (Vec::new(), Vec::new());
    for o in mine {
        match (o.order.side, o.done) {
            (_, Done::Filled) => {}
            (Side::Buy, Done::Refused(Refusal::Stopped(why))) => buys.push((o.decided / SEC, why)),
            (Side::Buy, other) => panic!("{other:?}"),
            (Side::Sell, _) => sales.push(o.decided / SEC),
        }
    }
    (buys, sales)
}

#[test]
fn prices_that_stop_arriving_stop_the_purchases_of_all_until_they_come_again() {
    let open = Event::Phase { ts: SEC, phase: Phase::Open };
    let events = [open].into_iter().chain((1..=30).chain(58..100).map(quote)).collect();
    let (r, heard) = run(&mut Quiet::new(VecFeed::new(events), 10 * SEC));
    for a in [ONE, TWO] {
        assert_eq!(refused(&r, a), (vec![(45, Stop::NoPrices), (55, Stop::NoPrices)], vec![]));
    }
    let want = |a| [(a, 40, Stop::NoPrices, true), (a, 58, Stop::NoPrices, false)];
    assert_eq!(heard, [want(ONE)[0], want(TWO)[0], want(ONE)[1], want(TWO)[1]]);
    let alerts: Vec<_> = r.alerts.iter().map(|&(t, a, Alert { why, on })| (a, t / SEC, why, on)).collect();
    assert_eq!(alerts, heard);
}

#[test]
fn a_stop_of_one_account_leaves_the_other_alone() {
    let stop = |s: i64, who, why, on| Event::Stop { ts: s * SEC, who, why, on };
    let mut events: Vec<Event> = (1..100).map(quote).collect();
    events.extend([stop(20, Some(TWO), Stop::BrokerDiffers, true), stop(40, Some(TWO), Stop::BrokerDiffers, false), stop(70, None, Stop::ByHand, true)]);
    let (r, heard) = run(&mut VecFeed::new(events));
    let by_hand = [(75, Stop::ByHand), (85, Stop::ByHand), (95, Stop::ByHand)];
    assert_eq!(refused(&r, ONE), (by_hand.into(), vec![]));
    assert_eq!(refused(&r, TWO).0, [&[(25, Stop::BrokerDiffers), (35, Stop::BrokerDiffers)][..], &by_hand].concat());
    assert_eq!(heard.iter().filter(|h| h.0 == ONE).count(), 1);
    assert_eq!(heard.iter().filter(|h| h.0 == TWO).count(), 3);
}

#[test]
fn silence_counts_only_in_regular_trading_and_the_order_of_the_stream_stays() {
    let phase = |s: i64, phase| Event::Phase { ts: s * SEC, phase };
    let halt = Event::Halt { ts: 45 * SEC, sym: 0 };
    let bar = Event::Bar(Bar { ts: 60 * SEC, sym: 0, open: 1.0, low: 1.0, high: 1.0, close: 1.0, vwap: 1.0, volume: 1.0 });
    let events = vec![quote(1), phase(20, Phase::Open), quote(30), halt, quote(60), bar, phase(70, Phase::Close), quote(90), phase(100, Phase::Day), phase(110, Phase::Open)];
    let mut feed = Quiet::new(VecFeed::new(events.clone()), 10 * SEC);
    let all: Vec<Event> = std::iter::from_fn(|| feed.next()).collect();
    assert!(all.windows(2).all(|w| w[0].key() <= w[1].key()));
    let stops: Vec<_> = all.iter().filter_map(|e| if let Event::Stop { ts, on, .. } = e { Some((ts / SEC, *on)) } else { None }).collect();
    // exactly the patience is not too long; a source that ends in regular trading is silent too
    assert_eq!(stops, vec![(40, true), (60, false), (120, true)]);
    assert_eq!(all.iter().filter(|e| !matches!(e, Event::Stop { .. })).count(), events.len());
}
