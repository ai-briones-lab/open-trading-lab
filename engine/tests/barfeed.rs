//! Files of minute bars and quotes as one stream over several days: hand-made stocks with known answers.
use arrow_array::{ArrayRef, Float64Array, LargeStringArray, RecordBatch, TimestampNanosecondArray};
use parquet::arrow::ArrowWriter;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tl_engine::barfeed::*;
use tl_engine::calendar::{Day, Session};
use tl_engine::engine::*;
use tl_engine::feed::Feed;
use tl_engine::history::{Change, Changed, End, Stock, StockDay};
use tl_engine::strategy::*;
use tl_engine::types::*;

/// A folder of this test alone, gone at the end.
struct Folder(PathBuf);
impl Folder {
    fn new(name: &str) -> Folder {
        let p = std::env::temp_dir().join(format!("tl-barfeed-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&p).unwrap();
        Folder(p)
    }
}
impl Drop for Folder {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).unwrap();
    }
}

fn write(path: &Path, cols: Vec<(&str, ArrayRef)>) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let b = RecordBatch::try_from_iter(cols).unwrap();
    let mut w = ArrowWriter::try_new(std::fs::File::create(path).unwrap(), b.schema(), None).unwrap();
    w.write(&b).unwrap();
    w.close().unwrap();
}
fn numbers(x: impl Iterator<Item = f64>) -> ArrayRef {
    Arc::new(Float64Array::from_iter_values(x))
}
/// (day, minute, price): each a minute with this one price.
fn bars(root: &Path, ticker: &str, month: &str, x: &[(Day, i64, f64)]) {
    let ts: ArrayRef = Arc::new(TimestampNanosecondArray::from_iter_values(x.iter().map(|b| b.0.at(b.1))).with_timezone("UTC"));
    let p = || numbers(x.iter().map(|b| b.2));
    let cols = vec![("timestamp", ts), ("open", p()), ("low", p()), ("high", p()), ("close", p()), ("vwap", p()), ("volume", numbers(x.iter().map(|_| 100.0)))];
    write(&root.join(ticker).join(format!("{month}.parquet")), cols);
}

fn d(day: u32) -> Day {
    Day::civil(2024, 7, day)
}
const EARLY_END: Session = Session { day: Day(19907), close: 780 };
/// 1, 2, 3 (closes at 13:00), 5 and 8 July 2024.
fn sessions() -> Vec<Session> {
    assert_eq!(EARLY_END.day, d(3));
    let s = |x| Session { day: d(x), close: 960 };
    vec![s(1), s(2), EARLY_END, s(5), s(8)]
}
fn stock(days: &[(u32, &str)], changes: &[(u32, Change)], ended: Option<End>) -> Stock {
    let one = |&(x, t): &(u32, &str)| StockDay::new(d(x), t, 10.0, 1.0);
    Stock { days: days.iter().map(one).collect(), changes: changes.iter().map(|&(x, what)| Changed { day: d(x), what }).collect(), ended }
}
fn feed(root: &Path, quotes: bool, stocks: Vec<Watched>) -> BarFeed {
    let from = Sources { bars: root.join("min"), quotes: quotes.then(|| root.join("q")), halts: None };
    BarFeed::open(from, stocks, &sessions(), d(1), d(8), Permit::Backtest).unwrap()
}
fn all(f: &mut BarFeed) -> Vec<Event> {
    std::iter::from_fn(|| f.next()).collect()
}
/// (day of July, minute, stock, price) of the bars.
fn seen(e: &[Event]) -> Vec<(i32, i64, SymId, f64)> {
    let one = |e: &Event| match e {
        Event::Bar(b) => {
            let day = (b.began() - d(1).at(0)).div_euclid(1440 * MINUTE) as i32;
            Some((day + 1, (b.began() - Day(d(1).0 + day).at(0)) / MINUTE, b.sym, b.close))
        }
        _ => None,
    };
    e.iter().filter_map(one).collect()
}

#[test]
fn bars_come_under_the_ticker_of_the_day_and_only_when_watched() {
    let f = Folder::new("ticker");
    let min = f.0.join("min");
    // OLD becomes NEW on the 2nd; the ticker OLD is another company's from then on
    bars(&min, "OLD", "2024-07", &[(d(1), 600, 1.0), (d(2), 600, 99.0)]);
    bars(&min, "NEW", "2024-07", &[(d(1), 600, 98.0), (d(2), 200, 97.0), (d(2), 600, 2.0), (d(2), 1200, 96.0), (d(5), 600, 3.0)]);
    let s = stock(&[(1, "OLD"), (2, "NEW"), (5, "NEW")], &[(2, Change::NewTicker)], None);
    let w = Watched { sid: "OLD".into(), stock: s, spans: vec![(d(1), d(2)), (d(8), d(8))] };
    let e = all(&mut feed(&f.0, false, vec![w]));
    assert_eq!(seen(&e), [(1, 600, 0, 1.0), (2, 600, 0, 2.0)]);
    let i = e.iter().position(|e| matches!(e, Event::Split { ratio: 1.0, .. })).unwrap();
    assert_eq!((e[i].ts(), e[i + 1]), (d(2).at(240), Event::Phase { ts: d(2).at(240), phase: Phase::Day }));
}

#[test]
fn the_stream_is_in_order_and_a_short_day_closes_early() {
    let f = Folder::new("order");
    for (t, p) in [("A", 1.0), ("B", 2.0)] {
        bars(&f.0.join("min"), t, "2024-07", &[(d(3), 779, p), (d(3), 780, p), (d(5), 959, p), (d(5), 960, p)]);
    }
    let w = |sid: &str| Watched { sid: sid.into(), stock: stock(&[(3, sid), (5, sid)], &[], None), spans: vec![(d(1), d(8))] };
    let e = all(&mut feed(&f.0, false, vec![w("A"), w("B")]));
    assert!(e.windows(2).all(|x| x[0].key() <= x[1].key()));
    assert_eq!(e.iter().filter(|e| matches!(e, Event::Phase { .. })).count(), 15);
    let close = |x: u32, m| e.iter().position(|e| *e == Event::Phase { ts: d(x).at(m), phase: Phase::Close }).unwrap();
    for i in [close(3, 780), close(5, 960)] {
        assert!(matches!(e[i - 1], Event::Bar(b) if b.sym == 1 && b.ts == e[i].ts() - 1), "the last minute is over before the close");
        assert!(matches!(e[i + 1], Event::Bar(b) if b.sym == 0));
    }
}

#[test]
fn a_dividend_a_split_and_the_end_come_before_the_first_trade() {
    let f = Folder::new("events");
    bars(&f.0.join("min"), "A", "2024-07", &[(d(1), 600, 1.0), (d(2), 240, 9.0)]);
    let s = stock(&[(1, "A"), (2, "A")], &[(2, Change::Dividend(0.1)), (2, Change::Split(0.1))], Some(End { known: d(3), a_share: 4.0 }));
    let e = all(&mut feed(&f.0, false, vec![Watched { sid: "A".into(), stock: s.clone(), spans: vec![(d(1), d(8))] }]));
    let i = e.iter().position(|e| matches!(e, Event::Dividend { .. })).unwrap();
    assert_eq!(e[i..i + 2], [Event::Dividend { ts: d(2).at(240), sym: 0, a_share: 0.1 }, Event::Split { ts: d(2).at(240), sym: 0, ratio: 0.1 }]);
    assert!(matches!(e[i + 2], Event::Phase { phase: Phase::Day, .. }) && matches!(e[i + 3], Event::Bar(b) if b.close == 9.0));
    // it is known to have ended on the next trading day, not on its last one
    assert!(e.contains(&Event::Gone { ts: d(3).at(240), sym: 0, a_share: 4.0 }));
    let e = all(&mut feed(&f.0, false, vec![Watched { sid: "A".into(), stock: s, spans: vec![(d(1), d(1))] }]));
    assert!(!e.iter().any(|e| matches!(e, Event::Gone { .. } | Event::Split { .. } | Event::Dividend { .. })));
}

#[test]
fn quotes_of_the_day_and_what_is_missing() {
    let f = Folder::new("quotes");
    bars(&f.0.join("min"), "A", "2024-07", &[(d(1), 600, 1.0)]);
    let t: ArrayRef = Arc::new(TimestampNanosecondArray::from_iter_values([d(1).at(951), d(1).at(951) + SEC, d(1).at(951)]).with_timezone("UTC"));
    let sym: ArrayRef = Arc::new(LargeStringArray::from_iter_values(["A", "A", "OTHER"]));
    let p = |x: [f64; 3]| numbers(x.into_iter());
    let cols = vec![("symbol", sym), ("t", t), ("bp", p([1.0, 1.1, 5.0])), ("ap", p([1.2, 1.3, 6.0])), ("bs", p([100.0, 200.0, 1.0])), ("as_", p([300.0, 400.0, 1.0]))];
    write(&f.0.join("q/2024/2024-07-01.parquet"), cols);
    let w = Watched { sid: "A".into(), stock: stock(&[(1, "A"), (2, "A")], &[], None), spans: vec![(d(1), d(2))] };
    let mut feed = feed(&f.0, true, vec![w]);
    let q: Vec<Quote> = all(&mut feed).iter().filter_map(|e| if let Event::Quote(q) = e { Some(*q) } else { None }).collect();
    assert_eq!(q.len(), 2);
    assert_eq!(q[1], Quote { ts: d(1).at(951) + SEC, sym: 0, bid: 1.1, ask: 1.3, bid_size: 200, ask_size: 400 });
    assert_eq!(*feed.gaps(), Gaps { no_bars: vec![("A".into(), d(2))], no_quotes: vec![d(2)] });
}

#[test]
fn the_holdout_and_a_price_on_a_closed_day_are_refused() {
    let from = || Sources { bars: "/nonexistent".into(), quotes: None, halts: None };
    assert!(BarFeed::open(from(), vec![], &sessions(), d(1), Day::civil(2026, 1, 1), Permit::Backtest).is_err());
    // a delayed book runs there from its own first day, never before it
    let own = Permit::Since(Day::civil(2026, 1, 5));
    let open = |first, last| BarFeed::open(from(), vec![], &sessions(), first, last, own);
    assert!(open(Day::civil(2026, 1, 5), Day::civil(2026, 1, 9)).is_ok());
    assert!(open(Day::civil(2026, 1, 2), Day::civil(2026, 1, 9)).is_err());
    let w = Watched { sid: "A".into(), stock: stock(&[(4, "A")], &[], None), spans: vec![(d(1), d(8))] };
    assert!(BarFeed::open(from(), vec![w], &sessions(), d(1), d(8), Permit::Backtest).is_err());
}

/// Buys a share with every bar.
struct Eager;
impl Strategy for Eager {
    fn on_bar(&mut self, b: &Bar, ctx: &mut Ctx) {
        ctx.order(NewOrder { sym: b.sym, side: Side::Buy, qty: 1, kind: OrderKind::Market });
    }
}

#[test]
fn before_the_books_first_day_a_strategy_sees_the_bars_and_cannot_trade() {
    let f = Folder::new("warm");
    bars(&f.0, "A", "2024-07", &[(d(1), 600, 1.0), (d(1), 601, 1.0), (d(2), 600, 2.0), (d(2), 601, 2.0)]);
    let watched = || vec![Watched { sid: "A".into(), stock: stock(&[(1, "A"), (2, "A")], &[], None), spans: vec![(d(1), d(2))] }];
    let open = |first, last, own| BarFeed::open(Sources { bars: f.0.clone(), quotes: None, halts: None }, watched(), &sessions(), first, last, Permit::WarmUp(own));
    let mut feed = open(d(1), d(2), d(2)).unwrap();
    let names = feed.names();
    let lane = Lane {
        name: "x".into(),
        delays: Delays { feed: 0, decide: 0, order: 0, report: 0 },
        rules: FillRules { market: MarketRule::RestUnfilled, limit: LimitRule::Middle, stale_after: None },
        strategy: Box::new(Eager),
    };
    let r = run_bars(&mut feed, &names, vec![(lane, BarRule { market: Some(0.0), ..BarRule::both(1.0) })], d(1).at(0), d(3).at(0));
    let done: Vec<Done> = r.lanes[0].orders.iter().map(|o| o.done).collect();
    assert_eq!(done, [Done::Rejected, Done::Rejected, Done::Filled, Done::Expired]);
    // the book's own first day must be part of the run
    assert!(open(d(1), d(2), d(3)).is_err());
}

#[test]
fn a_warm_up_is_short() {
    let sessions: Vec<Session> = (0..=WARM_UP as i32 + 1).map(|i| Session { day: Day(d(1).0 + i), close: 960 }).collect();
    let open = |first: usize| {
        let from = Sources { bars: "/nonexistent".into(), quotes: None, halts: None };
        BarFeed::open(from, vec![], &sessions, sessions[first].day, sessions[WARM_UP + 1].day, Permit::WarmUp(sessions[WARM_UP + 1].day)).is_ok()
    };
    assert_eq!((open(0), open(1)), (false, true));
}
