//! The logbook: a run that stops anywhere goes on as if it had not, and a past that changes is found.
use rayon::prelude::*;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use tl_engine::account::{Account, Limits, Stop, StrategyId};
use tl_engine::engine::*;
use tl_engine::feed::{Feed, VecFeed};
use tl_engine::fees::{Finra, Plan, Schedule};
use tl_engine::house::{AccountId, House};
use tl_engine::journal::{Broken, Journal, Resume};
use tl_engine::strategy::*;
use tl_engine::types::*;
use tl_engine::units::{StockId, Usd};

const END: Ts = 100 * SEC;

/// Lives from what it remembers: buys at every third quote of a stock, more each time; sells after five seconds what was filled; cancels a purchase that waits.
struct Remembers {
    size: u32,
    quotes: BTreeMap<SymId, u32>,
    bought: BTreeMap<OrderId, Fill>,
}

fn limit(sym: SymId, side: Side, qty: u32, price: f64) -> NewOrder {
    NewOrder { sym, side, qty, kind: OrderKind::Limit { price, ttl: 40 * SEC } }
}

impl Strategy for Remembers {
    fn on_quote(&mut self, q: &Quote, ctx: &mut Ctx) {
        let n = self.quotes.entry(q.sym).or_default();
        *n += 1;
        if *n % 3 == 1 {
            let price = if *n % 2 == 0 { q.ask } else { q.bid };
            let id = ctx.order(limit(q.sym, Side::Buy, self.size + *n, price));
            ctx.timer(ctx.now() + 15 * SEC, id);
        }
    }
    fn on_fill(&mut self, f: &Fill, ctx: &mut Ctx) {
        if f.side == Side::Buy {
            let after = self.bought.len() as OrderId + 1000;
            self.bought.insert(after, *f);
            ctx.timer(ctx.now() + 5 * SEC, after);
        }
    }
    fn on_timer(&mut self, _at: Ts, tag: u64, ctx: &mut Ctx) {
        match self.bought.get(&tag) {
            Some(f) => {
                ctx.order(limit(f.sym, Side::Sell, f.qty, f.price * 0.97));
            }
            None => ctx.cancel(tag),
        }
    }
}

fn floor(size: u32, names: &[Name]) -> Floor {
    let limits = Limits { order: 1.0, stock: 1.0, from_price: 0.2, orders_a_minute: 100, market_room: None, day_loss: None };
    let account = Account::new(Usd::new(1000.0), Schedule { plan: Plan::Tiered, finra: Finra::Paused }, limits, BTreeMap::from([(StrategyId(1), 1.0)]));
    let strategy = Box::new(Remembers { size, quotes: BTreeMap::new(), bought: BTreeMap::new() });
    Floor {
        name: "test".into(),
        delays: Delays { feed: SEC / 10, decide: 0, order: SEC / 10, report: SEC },
        rules: FillRules { market: MarketRule::RestUnfilled, limit: LimitRule::Middle, stale_after: None },
        bars: Some(BarRule::both(0.5)),
        house: House::new(BTreeMap::from([(AccountId(1), account)]), None),
        stocks: (0..names.len() as u32).map(StockId).collect(),
        seats: vec![Seat { account: AccountId(1), id: StrategyId(1), strategy }],
    }
}

fn names(symbols: &[&str]) -> Vec<Name> {
    symbols.iter().map(|s| Name { symbol: s.to_string(), t_active: 0 }).collect()
}

/// Every kind of event, some at the same moment. The stocks are the last two names.
fn events(first: SymId) -> Vec<Event> {
    let (a, b) = (first, first + 1);
    let quote = |s: i64, sym, bid: f64| Event::Quote(Quote { ts: s * SEC, sym, bid, ask: bid + 0.1 + 0.2, bid_size: 40, ask_size: 30 });
    let trade = |s: i64, sym, price, class| Event::Trade(Trade { ts: s * SEC, sym, price, size: 25, off_exchange: s % 2 == 0, class });
    let mut out = vec![
        Event::Phase { ts: SEC / 2, phase: Phase::Day },
        Event::Phase { ts: SEC, phase: Phase::Open },
        trade(9, a, 9.5, TradeClass::Regular),
        trade(11, b, 1.0 / 3.0, TradeClass::Special),
        trade(12, b, 4.0, TradeClass::Late),
        Event::Halt { ts: 20 * SEC, sym: a },
        Event::Resume { ts: 22 * SEC, sym: a },
        Event::Dividend { ts: 30 * SEC, sym: a, a_share: 0.07 },
        Event::Split { ts: 41 * SEC, sym: b, ratio: 1.0 / 3.0 },
        Event::Bar(Bar { ts: 60 * SEC - 1, sym: a, open: 10.1, low: 9.0, high: 10.7, close: 10.3, vwap: 10.0 + 1e-13, volume: 900.0 }),
        Event::Gone { ts: 80 * SEC, sym: b, a_share: 6.0 },
        Event::Phase { ts: 90 * SEC, phase: Phase::Close },
        Event::Stop { ts: 33 * SEC, who: None, why: Stop::NoPrices, on: true },
        Event::Stop { ts: 37 * SEC, who: None, why: Stop::NoPrices, on: false },
        Event::Stop { ts: 71 * SEC, who: Some(AccountId(1)), why: Stop::ByHand, on: true },
    ];
    out.extend((2..70).step_by(2).map(|s| quote(s, a, 10.0 + (s % 7) as f64 / 10.0)));
    out.extend((2..70).step_by(3).map(|s| quote(s, b, 5.0 + (s % 5) as f64 / 10.0)));
    out.sort_by_key(Event::key);
    out
}

/// A folder of its own, gone at the end of the test.
struct Folder(PathBuf);

impl Folder {
    fn new(test: &str) -> Folder {
        // in memory where that is possible: every run waits for the disk, and there are thousands
        let memory = PathBuf::from("/dev/shm");
        let path = if memory.is_dir() { memory } else { std::env::temp_dir() }.join(format!("tl-journal-{test}-{}", std::process::id()));
        std::fs::create_dir_all(&path).unwrap();
        Folder(path)
    }
    fn file(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn run(path: &Path, feed: &mut dyn Feed, size: u32, end: Ts) -> Result<FloorResult, Broken> {
    let names = names(&["A", "B"]);
    let mut log = Journal::open(path, "setup\nof two lines")?;
    run_logged(feed, &names, floor(size, &names), 0, end, &mut log).map(|r| r.1)
}

fn plain(path: &Path, events: Vec<Event>) -> Result<FloorResult, Broken> {
    run(path, &mut VecFeed::new(events), 10, END)
}

fn same(a: &FloorResult, b: &FloorResult) -> bool {
    a.lane == b.lane && a.booked == b.booked
}

#[test]
fn the_logbook_has_every_kind_of_record_and_changes_nothing() {
    let f = Folder::new("kinds");
    let r = plain(&f.file("j"), events(0)).unwrap();
    let names = names(&["A", "B"]);
    let (_, mut without) = run_floors(&mut VecFeed::new(events(0)), &names, vec![floor(10, &names)], 0, END);
    assert!(same(&r, &without.remove(0)));
    let text = std::fs::read_to_string(f.file("j")).unwrap();
    let kinds: std::collections::BTreeSet<&str> = text.lines().map(|l| l.split('\t').nth(1).unwrap()).collect();
    let want = "alert bar booked cancel dividend done fill gone halt journal order paid phase quote refused resume split stop trade";
    assert_eq!(kinds.into_iter().collect::<Vec<_>>().join(" "), want);
}

#[test]
fn a_run_cut_off_after_any_byte_goes_on_as_if_it_had_not_been() {
    let f = Folder::new("cut");
    let r = plain(&f.file("whole"), events(0)).unwrap();
    let whole = std::fs::read(f.file("whole")).unwrap();
    let names = names(&["A", "B"]);
    (0..=whole.len()).into_par_iter().for_each(|n| {
        let cut = f.file(&n.to_string());
        // the source gives everything again
        std::fs::write(&cut, &whole[..n]).unwrap();
        let again = plain(&cut, events(0)).unwrap();
        assert!(same(&again, &r) && std::fs::read(&cut).unwrap() == whole, "again, cut after {n} bytes");
        // the source has only what is not on file
        std::fs::write(&cut, &whole[..n]).unwrap();
        let later = |last: Option<&Event>| {
            // events equal in time, kind and stock do not occur here, so the last one says where to go on
            let had = last.map_or(0, |l| events(0).iter().position(|e| e == l).unwrap() + 1);
            VecFeed::new(events(0).split_off(had))
        };
        let mut feed = Resume::new(&cut, &names, later).unwrap();
        let resumed = run(&cut, &mut feed, 10, END).unwrap();
        assert!(same(&resumed, &r) && std::fs::read(&cut).unwrap() == whole, "resumed, cut after {n} bytes");
        std::fs::remove_file(&cut).unwrap();
    });
}

#[test]
fn a_book_that_grows_by_a_day_keeps_what_it_has() {
    let f = Folder::new("grows");
    let whole = plain(&f.file("whole"), events(0)).unwrap();
    let mut last = None;
    for s in 1..=100 {
        let until: Vec<Event> = events(0).into_iter().filter(|e| e.ts() < s * SEC).collect();
        last = Some(run(&f.file("j"), &mut VecFeed::new(until), 10, s * SEC).unwrap());
    }
    assert!(same(&last.unwrap(), &whole));
    assert_eq!(std::fs::read(f.file("j")).unwrap(), std::fs::read(f.file("whole")).unwrap());
}

#[test]
fn a_stock_that_comes_in_changes_the_numbers_of_the_others_and_not_the_past() {
    let f = Folder::new("numbers");
    plain(&f.file("j"), events(0)).unwrap();
    let names = names(&["0", "A", "B"]);
    let mut log = Journal::open(&f.file("j"), "setup\nof two lines").unwrap();
    run_logged(&mut VecFeed::new(events(1)), &names, floor(10, &names), 0, END, &mut log).unwrap();
}

#[test]
fn a_changed_past_is_found_where_it_changed() {
    let f = Folder::new("changed");
    let path = f.file("j");
    plain(&path, events(0)).unwrap();
    let whole = std::fs::read(&path).unwrap();
    for i in 0..events(0).len() {
        let mut less = events(0);
        less.remove(i);
        assert!(plain(&path, less).is_err(), "without event {i}");
    }
    let mut other = events(0);
    let i = other.iter().position(|e| matches!(e, Event::Bar(_))).unwrap();
    if let Event::Bar(b) = &mut other[i] {
        b.vwap = 10.0;
    }
    let Err(Broken::Differs { on_file, now, .. }) = plain(&path, other) else { panic!("the smallest change of a price is one") };
    assert!(on_file.starts_with("bar\t59999999999\tA\t") && on_file != now, "{on_file} {now}");
    // the same prices, another decision
    let Err(Broken::Differs { on_file, now, .. }) = run(&path, &mut VecFeed::new(events(0)), 11, END) else { panic!("another size") };
    assert!(on_file.starts_with("order\t") && now.starts_with("order\t"), "{on_file} {now}");
    // a shorter run, another setup
    let short = run(&path, &mut VecFeed::new(events(0).into_iter().filter(|e| e.ts() < 50 * SEC).collect()), 10, 50 * SEC);
    assert!(matches!(short, Err(Broken::MoreOnFile { .. })));
    assert!(matches!(Journal::open(&path, "another").err(), Some(Broken::Differs { line: 1, .. })));
    assert_eq!(std::fs::read(&path).unwrap(), whole, "a run that is refused writes nothing");
}

#[test]
fn damage_in_the_middle_is_an_error() {
    let f = Folder::new("damage");
    let path = f.file("j");
    plain(&path, events(0)).unwrap();
    let whole = std::fs::read(&path).unwrap();
    let names = names(&["A", "B"]);
    for i in (0..whole.len() - 1).step_by(7) {
        let mut bad = whole.clone();
        bad[i] ^= 1;
        std::fs::write(&path, &bad).unwrap();
        assert!(plain(&path, events(0)).is_err(), "byte {i}");
        assert!(Resume::new(&path, &names, |_| VecFeed::new(Vec::new())).is_err(), "byte {i}");
    }
}

#[test]
fn two_runs_do_not_write_one_logbook() {
    let f = Folder::new("two");
    let _first = Journal::open(&f.file("j"), "").unwrap();
    assert!(matches!(Journal::open(&f.file("j"), "").err(), Some(Broken::InUse(_))));
}
