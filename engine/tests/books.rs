//! Whatever strategies send, the books of their accounts stay whole: many random days, checked against the fills alone.
use std::collections::BTreeMap;
use tl_engine::account::{Account, Direction, Limits, Shorts, StrategyId, Way};
use tl_engine::engine::*;
use tl_engine::feed::VecFeed;
use tl_engine::fees::{Finra, Plan, Schedule};
use tl_engine::house::{AccountId, House};
use tl_engine::strategy::*;
use tl_engine::types::*;
use tl_engine::units::{Price, Shares, StockId, Usd};

const START: f64 = 3_000.0;
const SEATS: [(AccountId, StrategyId, Direction); 5] = [
    (AccountId(1), StrategyId(1), Direction::Long),
    (AccountId(1), StrategyId(2), Direction::Short),
    (AccountId(1), StrategyId(3), Direction::Both),
    (AccountId(2), StrategyId(1), Direction::Both),
    (AccountId(2), StrategyId(2), Direction::Both),
];

/// A small generator of numbers that are the same in every run.
struct Dice(u64);

impl Dice {
    fn below(&mut self, n: u64) -> u64 {
        self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) % n
    }
}

/// Sends anything: orders of every kind on both sides, exits of its own and of others' orders, cancels.
struct Anything {
    dice: Dice,
    sent: Vec<(OrderId, NewOrder)>,
}

impl Strategy for Anything {
    fn on_quote(&mut self, q: &Quote, ctx: &mut Ctx) {
        let d = &mut self.dice;
        if d.below(3) > 0 {
            return;
        }
        let side = if d.below(2) == 0 { Side::Buy } else { Side::Sell };
        let price = q.mid() * (0.97 + d.below(7) as f64 * 0.01);
        let until = ctx.now() + (1 + d.below(40) as i64) * SEC;
        let kind = match d.below(4) {
            0 => OrderKind::Market,
            1 => OrderKind::Stop { price, until, hours: Hours::All },
            _ => OrderKind::Limit { price, ttl: until - ctx.now() },
        };
        let mut order = NewOrder { sym: q.sym, side, qty: 1 + d.below(60) as u32, kind };
        match (d.below(5), self.sent.last().copied()) {
            (0 | 1, Some((id, parent))) => {
                let other = if parent.side == Side::Buy { Side::Sell } else { Side::Buy };
                order = NewOrder { sym: parent.sym, side: other, ..order };
                let id = if d.below(10) == 0 { id.saturating_sub(1) } else { id };
                ctx.exit(id, order);
            }
            (2, Some((id, _))) => ctx.cancel(id),
            _ => self.sent.push((ctx.order(order), order)),
        }
    }
}

fn market(dice: &mut Dice) -> Vec<Event> {
    let mut price = [10.0, 3.0];
    let mut events = Vec::new();
    for ms in 1..1500 {
        let sym = dice.below(2) as u32;
        let p = &mut price[sym as usize];
        *p = (*p * (0.985 + dice.below(31) as f64 * 0.001)).clamp(0.5, 50.0);
        let (ts, cents) = (ms * 100 * MS, (*p * 100.0).round() / 100.0);
        let size = 10 + dice.below(80) as u32;
        events.push(Event::Quote(Quote { ts, sym, bid: cents, ask: cents + 0.02, bid_size: size, ask_size: size }));
        events.push(Event::Trade(Trade { ts, sym, price: cents + 0.01, size, off_exchange: false, class: TradeClass::Regular }));
    }
    events
}

fn floor(seed: u64) -> Floor {
    let account = |id: AccountId| {
        let mine = || SEATS.iter().filter(move |s| s.0 == id);
        let limits = Limits { order: 0.3, stock: 0.8, from_price: 0.2, orders_a_minute: 1000, market_room: Some(0.1), day_loss: None };
        let a = Account::new(Usd::new(START), Schedule { plan: Plan::Tiered, finra: Finra::From2027 }, limits, mine().map(|s| (s.1, 0.7)).collect());
        a.with_shorts(Shorts { own: 0.5, own_all_to: Usd::new(3.0), own_a_share: Usd::new(1.0), night: 0.0, first_day: 0.0 }, mine().map(|s| (s.1, s.2)).collect())
    };
    let seat = |(i, s): (usize, &(AccountId, StrategyId, Direction))| {
        Seat { account: s.0, id: s.1, strategy: Box::new(Anything { dice: Dice(seed * 100 + i as u64), sent: Vec::new() }) }
    };
    Floor {
        name: "books".into(),
        delays: Delays { feed: 30 * MS, decide: 0, order: 100 * MS, report: 250 * MS },
        rules: FillRules { market: MarketRule::RestFollows { limit: 5 * SEC }, limit: LimitRule::Middle, stale_after: None },
        bars: None,
        house: House::new([AccountId(1), AccountId(2)].map(|id| (id, account(id))).into(), None),
        stocks: vec![StockId(70), StockId(30)],
        seats: SEATS.iter().enumerate().map(seat).collect(),
    }
}

#[test]
fn positions_and_cash_are_those_of_the_fills_and_nobody_is_on_both_sides() {
    let names = ["X", "Y"].map(|s| Name { symbol: s.into(), t_active: 0 });
    let (mut fills, mut shorts, mut refused) = (0, 0, std::collections::BTreeSet::new());
    for seed in 1..=60 {
        // long after the last event: every report has come
        let events = market(&mut Dice(seed));
        let mut last = BTreeMap::new();
        for e in &events {
            if let Event::Quote(q) = e {
                last.insert(StockId([70, 30][q.sym as usize]), (Price::new(q.bid).unwrap(), Price::new(q.ask).unwrap()));
            }
        }
        let (_, mut r) = run_floors(&mut VecFeed::new(events), &names, vec![floor(seed)], 0, 400 * SEC);
        let r = r.remove(0);
        assert!(r.misfits.is_empty(), "seed {seed}: {:?}", r.misfits);
        // what each strategy holds after each booking, by the bookings alone
        let mut held: BTreeMap<(AccountId, StockId, StrategyId), i64> = BTreeMap::new();
        let mut cash = BTreeMap::from([(AccountId(1), Usd::new(START)), (AccountId(2), Usd::new(START))]);
        for (_, account, e) in &r.booked {
            let Entry::Trade(b) = e else { panic!("nothing is paid here") };
            let (n, value) = (b.shares.count() as i64, b.shares.at(b.price));
            let (sign, paid) = if b.side == Side::Buy { (1, Usd::ZERO - value) } else { (-1, value) };
            *held.entry((*account, b.stock, b.strategy)).or_default() += sign * n;
            *cash.get_mut(account).unwrap() += paid - b.fee;
            for (&(a, stock, s), &n) in &held {
                let may = SEATS.iter().find(|x| (x.0, x.1) == (a, s)).unwrap().2;
                assert!(!(may == Direction::Long && n < 0) && !(may == Direction::Short && n > 0), "seed {seed}");
                let others = held.iter().filter(|(k, _)| (k.0, k.1) == (a, stock));
                assert!(others.into_iter().all(|(_, &m)| m * n >= 0), "seed {seed}: both sides in one account");
            }
        }
        for ((a, stock, s), n) in &held {
            let p = r.house.account(*a).unwrap().position(*s, *stock);
            assert_eq!(p.map_or(0, |p| if p.way == Way::Long { p.shares.count() as i64 } else { -(p.shares.count() as i64) }), *n, "seed {seed}");
            shorts += (*n < 0) as usize;
        }
        for (a, cash) in cash {
            let account = r.house.account(a).unwrap();
            let all = held.iter().filter(|(k, _)| k.0 == a);
            // the broker's statement of the same fills, everything ended
            let said = all.fold(BTreeMap::new(), |mut m, (k, n)| {
                *m.entry(k.1).or_default() += n;
                m
            });
            let ended = r.lane.orders.iter().all(|o| o.done != Done::EndOfRun);
            assert!(ended, "seed {seed}: an order is still open");
            assert_eq!(account.differences(&tl_engine::account::Statement { open: BTreeMap::new(), held: said }), vec![], "seed {seed}");
            let worth = held.iter().filter(|(k, _)| k.0 == a).fold(cash, |sum, (k, &n)| {
                let (bid, ask) = last[&k.1];
                let shares = Shares::new(n.unsigned_abs());
                if n < 0 { sum - shares.at(ask) } else { sum + shares.at(bid) }
            });
            assert_eq!(account.worth(), worth, "seed {seed}");
        }
        fills += r.booked.len();
        refused.extend(r.lane.orders.iter().filter_map(|o| if let Done::Refused(why) = o.done { Some(why) } else { None }));
    }
    assert!(fills > 2000 && shorts > 20, "{fills} fills, {shorts} shorts: the days test too little");
    assert!(refused.len() >= 6, "{refused:?}");
}
