//! Strategies with accounts on one market: hand-made days with known answers.
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use tl_engine::account::{Account, Limits, Refusal, StrategyId};
use tl_engine::engine::*;
use tl_engine::feed::VecFeed;
use tl_engine::fees::{Finra, Plan, Schedule};
use tl_engine::house::{AccountId, House};
use tl_engine::strategy::*;
use tl_engine::types::*;
use tl_engine::units::{Shares, StockId, Usd};

const ONE: AccountId = AccountId(1);
const TWO: AccountId = AccountId(2);
const X: StockId = StockId(500);

type Heard = Arc<Mutex<Vec<(usize, OrderId, u32, Done)>>>;

/// Sends its orders at their seconds and writes down how they ended.
struct Plain {
    me: usize,
    orders: Vec<(i64, NewOrder)>,
    cancel: Option<(i64, OrderId)>,
    heard: Heard,
}

impl Strategy for Plain {
    fn on_start(&mut self, ctx: &mut Ctx) {
        for (i, (s, _)) in self.orders.iter().enumerate() {
            ctx.timer(s * SEC, i as u64);
        }
        if let Some((s, _)) = self.cancel {
            ctx.timer(s * SEC, 99);
        }
    }
    fn on_timer(&mut self, _at: Ts, tag: u64, ctx: &mut Ctx) {
        match (tag, self.cancel) {
            (99, Some((_, id))) => ctx.cancel(id),
            _ => {
                ctx.order(self.orders[tag as usize].1);
            }
        }
    }
    fn on_done(&mut self, order: OrderId, filled: u32, why: Done, _ctx: &mut Ctx) {
        self.heard.lock().unwrap().push((self.me, order, filled, why));
    }
}

fn limit(side: Side, qty: u32, price: f64) -> NewOrder {
    NewOrder { sym: 0, side, qty, kind: OrderKind::Limit { price, ttl: 1000 * SEC } }
}
fn quote(s: i64, bid: f64, ask: f64, size: u32) -> Event {
    Event::Quote(Quote { ts: s * SEC, sym: 0, bid, ask, bid_size: size, ask_size: size })
}
fn account(dollars: f64) -> Account {
    let limits = Limits { order: 1.0, stock: 1.0, from_price: 0.2, orders_a_minute: 100, market_room: None, day_loss: None };
    let may_use = BTreeMap::from([(StrategyId(1), 1.0), (StrategyId(2), 1.0)]);
    Account::new(Usd::new(dollars), Schedule { plan: Plan::Tiered, finra: Finra::Paused }, limits, may_use)
}

/// One seat for each entry: account, strategy, orders by second.
fn run(seats: Vec<(AccountId, u16, Vec<(i64, NewOrder)>)>, cancel: Option<(usize, i64, OrderId)>, events: Vec<Event>, report: Ts) -> (FloorResult, Vec<(usize, OrderId, u32, Done)>) {
    let heard = Heard::default();
    let seat = |(me, (account, id, orders)): (usize, (AccountId, u16, _))| {
        let cancel = cancel.filter(|c| c.0 == me).map(|c| (c.1, c.2));
        Seat { account, id: StrategyId(id), strategy: Box::new(Plain { me, orders, cancel, heard: heard.clone() }) }
    };
    let floor = Floor {
        name: "test".into(),
        delays: Delays { feed: 0, decide: 0, order: 0, report },
        rules: FillRules { market: MarketRule::RestUnfilled, limit: LimitRule::Middle, stale_after: None },
        bars: None,
        house: House::new(BTreeMap::from([(ONE, account(1000.0)), (TWO, account(1000.0))]), None),
        stocks: vec![X],
        seats: seats.into_iter().enumerate().map(seat).collect(),
    };
    let names = [Name { symbol: "X".into(), t_active: 0 }];
    let (_, mut r) = run_floors(&mut VecFeed::new(events), &names, vec![floor], 0, 100 * SEC);
    let heard = heard.lock().unwrap().clone();
    (r.remove(0), heard)
}

#[test]
fn shares_on_offer_go_to_one_account_only() {
    let buy = |s| vec![(s, limit(Side::Buy, 60, 10.0))];
    let (r, heard) = run(vec![(ONE, 1, buy(2)), (TWO, 1, buy(3))], None, vec![quote(1, 9.9, 10.0, 100)], 0);
    let held = |a| r.house.account(a).unwrap().position(StrategyId(1), X).unwrap().shares;
    assert_eq!((held(ONE), held(TWO)), (Shares::new(60), Shares::new(40)));
    assert_eq!(heard, vec![(0, 1, 60, Done::Filled)]);
}

#[test]
fn a_strategy_hears_only_of_its_own_orders_and_cannot_cancel_others() {
    let buy = |s| vec![(s, limit(Side::Buy, 10, 9.0))];
    let (r, heard) = run(vec![(ONE, 1, buy(2)), (ONE, 2, buy(3))], Some((1, 4, 1)), vec![quote(1, 9.9, 10.0, 100)], 0);
    assert_eq!(heard, vec![]);
    assert!(r.lane.orders.iter().all(|o| o.done == Done::EndOfRun));
    let (_, heard) = run(vec![(ONE, 1, buy(2)), (ONE, 2, buy(3))], Some((1, 4, 2)), vec![quote(1, 9.9, 10.0, 100)], 0);
    assert_eq!(heard, vec![(1, 2, 0, Done::Cancelled)]);
}

#[test]
fn a_refused_order_never_reaches_the_market() {
    let market = NewOrder { kind: OrderKind::Market, ..limit(Side::Buy, 1, 1.0) };
    let orders = vec![(2, limit(Side::Buy, 200, 10.0)), (3, market), (4, limit(Side::Sell, 1, 10.0)), (5, limit(Side::Buy, 1, f64::NAN))];
    let (r, heard) = run(vec![(ONE, 1, orders)], None, vec![quote(1, 9.9, 10.0, 1000)], 0);
    let why: Vec<Done> = heard.iter().map(|h| h.3).collect();
    let want = [Refusal::OrderTooLarge, Refusal::NeedsLimit, Refusal::NotHeld, Refusal::BadLimit].map(Done::Refused);
    assert_eq!(why, want);
    assert!(r.lane.fills.is_empty() && r.booked.is_empty());
}

#[test]
fn the_money_of_a_sale_is_there_when_the_report_is() {
    // buys for all its money at 2, sells at 10, and wants to buy again before (12) and after (17) the report 5 s later
    let all = limit(Side::Buy, 99, 10.0);
    let orders = vec![(2, all), (10, limit(Side::Sell, 99, 9.9)), (12, limit(Side::Buy, 50, 9.85)), (17, limit(Side::Buy, 50, 9.85))];
    let (r, heard) = run(vec![(ONE, 1, orders)], None, vec![quote(1, 9.9, 10.0, 1000)], 5 * SEC);
    assert_eq!(heard[2], (0, 3, 0, Done::Refused(Refusal::StockFull))); // still holds the 99 as far as it knows
    assert_eq!(r.lane.orders[3].done, Done::EndOfRun); // accepted, waits at 9.85
    assert_eq!(r.booked.iter().map(|b| b.0 / SEC).collect::<Vec<_>>(), vec![7, 15]);
}

#[test]
fn the_accounts_add_up_to_their_bookings() {
    let orders = vec![(2, limit(Side::Buy, 30, 10.0)), (10, limit(Side::Sell, 20, 9.9))];
    let (r, _) = run(vec![(ONE, 1, orders)], None, vec![quote(1, 9.9, 10.0, 1000)], 0);
    let cash = r.booked.iter().fold(Usd::new(1000.0), |c, (_, _, e)| match e {
        Entry::Trade(b) if b.side == Side::Buy => c - b.shares.at(b.price) - b.fee,
        Entry::Trade(b) => c + b.shares.at(b.price) - b.fee,
        Entry::Paid(p) => c + p.usd,
    });
    let a = r.house.account(ONE).unwrap();
    assert_eq!(a.free(), cash);
    assert_eq!(a.worth(), cash + Usd::new(99.0));
}
