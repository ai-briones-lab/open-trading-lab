//! The monthly portfolio on made-up days with known answers.
use std::collections::BTreeMap;
use tl_engine::account::{Account, Limits, StrategyId};
use tl_engine::barfeed::Watched;
use tl_engine::calendar::{Day, Session, CLOSE};
use tl_engine::dayfeed::{day_feed, Prices};
use tl_engine::engine::*;
use tl_engine::fees::{Finra, Plan, Schedule};
use tl_engine::history::{Change, Changed, End, Stock, StockDay};
use tl_engine::house::{AccountId, House};
use tl_engine::largest::{Counts, Largest, Rules, Worth};
use tl_engine::types::*;
use tl_engine::units::{StockId, Usd};

const D: Day = Day(19_905); // Monday, 2024-07-01

/// `prices[stock][day] = (open, close)`, `None` without trades. One account of $10,000 without a spread.
fn run(prices: &[Vec<Option<(f64, f64)>>], changes: &[(usize, Changed)], ended: &[(usize, End)], counts: Counts) -> (FloorResult, Vec<Worth>) {
    let days = prices[0].len() as i32;
    let sessions: Vec<Session> = (0..days).map(|i| Session { day: Day(D.0 + i), close: CLOSE }).collect();
    let mut stocks: Vec<Watched> = Vec::new();
    for (k, p) in prices.iter().enumerate() {
        let traded = (0..).zip(p).filter_map(|(i, x)| Some(StockDay::new(Day(D.0 + i), "X", (*x)?.1, 1.0))).collect();
        let of = |c: &&(usize, Changed)| c.0 == k;
        let stock = Stock { days: traded, changes: changes.iter().filter(of).map(|c| c.1).collect(), ended: ended.iter().find(|e| e.0 == k).map(|e| e.1) };
        stocks.push(Watched { sid: format!("X{k}"), stock, spans: vec![(D, Day(D.0 + days))] });
    }
    let raw: Vec<Vec<Prices>> =
        prices.iter().map(|p| (0..).zip(p).filter_map(|(i, x)| x.map(|(open, close)| Prices { day: Day(D.0 + i), open, close, volume: 1e7 })).collect()).collect();
    let (first, last) = (D, Day(D.0 + days - 1));
    let mut feed = day_feed(&stocks, &raw, &sessions, first, last).unwrap();
    let me = StrategyId(1);
    let limits = Limits { order: 1.0, stock: 1.0, from_price: 1.0, orders_a_minute: 1000, market_room: Some(0.0), day_loss: None };
    let account = Account::new(Usd::new(10_000.0), Schedule { plan: Plan::Tiered, finra: Finra::From2027 }, limits, BTreeMap::from([(me, 1.0)]));
    let (strategy, worth) = Largest::new(Rules { n: 2, invested: 0.9 }, counts);
    let floor = Floor {
        name: "x".into(),
        delays: Delays { feed: 0, decide: 0, order: 0, report: 0 },
        rules: FillRules { market: MarketRule::RestUnfilled, limit: LimitRule::Middle, stale_after: None },
        bars: Some(BarRule { market: Some(0.0), ..BarRule::both(1.0) }),
        house: House::new(BTreeMap::from([(AccountId(1), account)]), None),
        stocks: (0..prices.len() as u32).map(StockId).collect(),
        seats: vec![Seat { account: AccountId(1), id: me, strategy: Box::new(strategy) }],
    };
    let names: Vec<Name> = (0..prices.len()).map(|i| Name { symbol: format!("X{i}"), t_active: Ts::MIN }).collect();
    let (_, mut r) = run_floors(&mut feed, &names, vec![floor], D.at(0), Day(D.0 + days).at(0));
    let r = r.remove(0);
    assert!(r.misfits.is_empty());
    let w = worth.lock().unwrap().clone();
    (r, w)
}

fn fills(r: &FloorResult) -> Vec<(i32, SymId, Side, u32, f64)> {
    r.lane.fills.iter().map(|f| (f.ts.div_euclid(86_400 * SEC) as i32 - D.0, f.sym, f.side, f.qty, f.price)).collect()
}

fn on(day: i32, list: &[(SymId, f64)]) -> (Day, Vec<(SymId, f64)>) {
    (Day(D.0 + day), list.to_vec())
}

#[test]
fn the_largest_by_shares_times_close_are_bought_at_the_next_close_and_sold_at_the_open() {
    // day 0: 10, 20 and 30 dollars with 9, 5 and 1 shares: 90, 100 and 30. Day 2: the third is now the largest, the second the smallest.
    let p = vec![vec![Some((10.0, 10.0)); 5], vec![Some((20.0, 20.0)); 5], vec![Some((30.0, 30.0)); 5]];
    let (r, w) = run(&p, &[], &[], Counts::from([on(0, &[(0, 9.0), (1, 5.0), (2, 1.0)]), on(2, &[(0, 9.0), (1, 1.0), (2, 9.0)])]));
    let f = fills(&r);
    assert_eq!(f[..2], [(1, 0, Side::Buy, 450, 10.0), (1, 1, Side::Buy, 225, 20.0)]);
    // what is held and stays in is corrected for the fees only: a part of 4,499 instead of 4,500 is one share less
    assert_eq!((f[2], f[3]), ((3, 0, Side::Sell, 1, 10.0), (3, 1, Side::Sell, 225, 20.0)));
    assert_eq!(f[4], (3, 2, Side::Buy, 149, 30.0));
    assert_eq!((f.len(), w[0].stocks, w[1].stocks, w[4].stocks), (5, 0, 2, 2));
}

#[test]
fn a_ranking_uses_no_price_that_came_later() {
    // the third stock rises tenfold on the day after the ranking: too late
    let mut p = vec![vec![Some((10.0, 10.0)); 3]; 3];
    p[2] = vec![Some((10.0, 10.0)), Some((100.0, 100.0)), Some((100.0, 100.0))];
    let (r, _) = run(&p, &[], &[], Counts::from([on(0, &[(0, 3.0), (1, 2.0), (2, 1.0)])]));
    assert_eq!(fills(&r).iter().map(|f| f.1).collect::<Vec<_>>(), [0, 1]);
}

#[test]
fn a_stock_without_trades_on_the_day_of_the_ranking_is_not_ranked() {
    let mut p = vec![vec![Some((10.0, 10.0)); 4]; 3];
    p[0][1] = None;
    let (r, _) = run(&p, &[], &[], Counts::from([on(1, &[(0, 3.0), (1, 2.0), (2, 1.0)])]));
    assert_eq!(fills(&r).iter().map(|f| f.1).collect::<Vec<_>>(), [1, 2]);
}

#[test]
fn a_split_before_the_purchase_changes_the_number_and_not_the_money() {
    // two for one on day 1
    let p = vec![vec![Some((10.0, 10.0)), Some((5.0, 5.0)), Some((5.0, 5.0))], vec![Some((20.0, 20.0)); 3]];
    let split = Changed { day: Day(D.0 + 1), what: Change::Split(2.0) };
    let (r, _) = run(&p, &[(0, split)], &[], Counts::from([on(0, &[(0, 1.0), (1, 1.0)])]));
    assert_eq!(fills(&r), [(1, 0, Side::Buy, 900, 5.0), (1, 1, Side::Buy, 225, 20.0)]);
}

#[test]
fn a_dividend_and_the_end_of_a_stock_come_as_cash() {
    let p = vec![vec![Some((10.0, 10.0)), Some((10.0, 10.0)), Some((9.0, 9.0)), None, None], vec![Some((20.0, 20.0)); 5]];
    let paid = Changed { day: Day(D.0 + 2), what: Change::Dividend(1.0) };
    let end = End { known: Day(D.0 + 3), a_share: 12.0 };
    let (r, w) = run(&p, &[(0, paid)], &[(0, end)], Counts::from([on(0, &[(0, 3.0), (1, 1.0)])]));
    let gained = |a: usize, b: usize| w[b].worth.dollars() - w[a].worth.dollars();
    assert_eq!(fills(&r).len(), 2);
    assert!(gained(1, 2).abs() < 0.01, "450 shares lost 1 and were paid 1");
    assert!((gained(2, 3) - 450.0 * 3.0).abs() < 0.01 && w[3].stocks == 1);
}
