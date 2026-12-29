//! The nightly update against a made-up Alpaca, in a folder of its own.
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Mutex;
use tl_engine::calendar::Day;
use tl_prices::alpaca::{GetError, Host, Source};
use tl_prices::columns::Table;
use tl_prices::download::{daily, minute_path, minutes, Utc, Window};
use tl_prices::files::Store;
use tl_prices::{loose, nightly, Ticker};

/// Two bars a page; refuses a list with the ticker BAD.
#[derive(Default)]
struct Fake {
    /// ticker -> (time, close)
    bars: BTreeMap<String, Vec<(String, f64)>>,
    actions: Vec<(&'static str, Value)>,
    assets: Vec<Value>,
    asked: Mutex<Vec<String>>,
}

impl Source for Fake {
    fn get(&self, host: Host, path: &str, q: &[(&str, &str)]) -> Result<String, GetError> {
        let of = |k: &str| q.iter().find(|x| x.0 == k).map(|x| x.1).unwrap_or("");
        self.asked.lock().unwrap().push(format!("{path} {} {} {}", of("symbols"), of("start"), of("end")));
        let (from, to) = (of("start"), of("end"));
        let body = match (host, path) {
            (Host::Trading, "/v2/assets") => json!(self.assets),
            (Host::Trading, "/v2/calendar") => json!([{"date": "2016-01-04", "open": "09:30", "close": "16:00"}, {"date": "2016-11-25", "open": "09:30", "close": "13:00"}]),
            (Host::Data, "/v1/corporate-actions") => {
                let there = self.actions.iter().filter(|a| a.1["process_date"].as_str().is_some_and(|d| d >= from && d <= to));
                let mut by: BTreeMap<&str, Vec<&Value>> = BTreeMap::new();
                there.for_each(|a| by.entry(a.0).or_default().push(&a.1));
                json!({"corporate_actions": by, "next_page_token": null})
            }
            (Host::Data, "/v2/stocks/bars") => {
                if of("symbols").split(',').any(|s| s == "BAD") {
                    return Err(GetError::Refused("invalid symbol: BAD".into()));
                }
                let frame = |t: &str| (of("timeframe") == "1Day") == (t.ends_with("T04:00:00Z") || t.ends_with("T05:00:00Z"));
                let asked: Vec<&str> = of("symbols").split(',').collect();
                let all: Vec<_> = self.bars.iter().filter(|b| asked.contains(&b.0.as_str())).flat_map(|(s, v)| v.iter().map(move |b| (s, b)))
                    .filter(|(_, b)| frame(&b.0) && b.0.as_str() >= from && b.0.as_str() <= to).collect();
                let at: usize = of("page_token").parse().unwrap_or(0);
                let mut by: BTreeMap<&str, Vec<Value>> = BTreeMap::new();
                for (s, (t, c)) in all.iter().skip(at).take(2) {
                    by.entry(s).or_default().push(json!({"t": t, "o": c, "h": c, "l": c, "c": c, "v": 100, "n": 1, "vw": c}));
                }
                json!({"bars": by, "next_page_token": if at + 2 < all.len() { json!((at + 2).to_string()) } else { json!(null) }})
            }
            _ => return Err(GetError::Failed(path.into())),
        };
        Ok(body.to_string())
    }
}

/// An empty data folder, removed again at the end of the test.
struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Folder {
        let p = std::env::temp_dir().join(format!("tl-prices-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&p).unwrap();
        Folder(p)
    }
    fn store(&self) -> Store {
        Store { data: self.0.clone(), out: self.0.clone() }
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).unwrap();
    }
}

fn at(s: &str) -> Utc {
    Utc::parse(s).unwrap()
}
fn list(x: &[&str]) -> Vec<Ticker> {
    x.iter().map(|t| Ticker::from(*t)).collect()
}
fn closes(store: &Store, path: &str) -> Vec<f64> {
    Table::read_all(&store.find(path).unwrap()).unwrap().number("close").unwrap().into_iter().flatten().collect()
}

#[test]
fn times_are_read_and_written() {
    assert_eq!(at("2026-12-29T01:44:04.833041+00:00").exact(), "2026-12-29T01:44:04.833041+00:00");
    assert_eq!(at("2026-12-29T01:44:04Z").text(), "2026-12-29T01:44:04Z");
    assert!(Utc::parse("2026-12-29T01:44:04").is_err());
    // the clock goes back at 2:00 on 2026-11-01 and forward at 2:00 on 2026-03-08: midnight still has the hour of the day before
    assert_eq!(Utc::midnight(Day::civil(2026, 11, 1)).text(), "2026-11-01T04:00:00Z");
    assert_eq!(Utc::midnight(Day::civil(2026, 11, 2)).text(), "2026-11-02T05:00:00Z");
    assert_eq!(Utc::midnight(Day::civil(2026, 3, 8)).text(), "2026-03-08T05:00:00Z");
}

#[test]
fn minutes_join_what_the_month_holds_and_close_it_when_it_is_over() {
    let f = Folder::new("minutes");
    let store = f.store();
    let mut s = Fake::default();
    let bars = [("2026-11-30T15:00:00Z", 1.0), ("2026-11-30T15:01:00Z", 2.0), ("2026-12-01T04:59:00Z", 3.0), ("2026-12-01T05:01:00Z", 4.0), ("2026-12-01T15:00:00Z", 5.0)];
    s.bars.insert("A".into(), bars.iter().map(|b| (b.0.into(), b.1)).collect());
    s.bars.insert("B".into(), vec![("2026-11-30T15:00:00Z".into(), 9.0)]);
    let first = Window { from: at("2026-11-01T04:00:00Z"), to: at("2026-11-30T15:01:00Z") };
    assert_eq!(minutes(&s, &store, &list(&["A", "B"]), first, 200, 2), (2, vec![]));
    assert!(!store.complete(&minute_path("A", "2026-11")).unwrap());
    let next = Window { from: first.to, to: at("2026-12-02T01:00:00Z") };
    assert_eq!(minutes(&s, &store, &list(&["A", "B"]), next, 200, 2), (4, vec![]));
    // 04:59 UTC on 1 December is still November in New York
    assert_eq!(closes(&store, &minute_path("A", "2026-11")), [1.0, 2.0, 3.0]);
    assert_eq!(closes(&store, &minute_path("A", "2026-12")), [4.0, 5.0]);
    assert!(store.complete(&minute_path("A", "2026-11")).unwrap() && !store.complete(&minute_path("A", "2026-12")).unwrap());
    // B did not trade again: its month is closed all the same, with its bar
    assert!(store.complete(&minute_path("B", "2026-11")).unwrap());
    assert_eq!(closes(&store, &minute_path("B", "2026-11")), [9.0]);
}

#[test]
fn a_refused_ticker_costs_only_itself() {
    let f = Folder::new("refused");
    let store = f.store();
    let mut s = Fake::default();
    for t in ["A", "C", "D"] {
        s.bars.insert(t.into(), vec![("2026-12-01T15:00:00Z".into(), 1.0)]);
    }
    let w = Window { from: at("2026-12-01T05:00:00Z"), to: at("2026-12-02T01:00:00Z") };
    assert_eq!(minutes(&s, &store, &list(&["A", "BAD", "C", "D"]), w, 200, 1), (3, vec![]));
}

#[test]
fn daily_bars_replace_those_of_the_same_days_and_keep_the_others() {
    let f = Folder::new("daily");
    let store = f.store();
    store.write_text("bars/1Day/raw/universe.txt", "A\nB\n").unwrap();
    let mut s = Fake::default();
    s.bars.insert("A".into(), vec![("2026-12-28T05:00:00Z".into(), 1.0), ("2026-12-29T05:00:00Z".into(), 2.0)]);
    s.bars.insert("B".into(), vec![("2026-12-28T05:00:00Z".into(), 7.0)]);
    let all = list(&["A", "B", "NEW"]);
    assert_eq!(daily(&s, &store, &all, at("2026-12-28T12:00:00Z"), at("2026-12-29T01:00:00Z"), 1).unwrap(), 2);
    s.bars.get_mut("A").unwrap()[0].1 = 1.5; // corrected at the source
    assert_eq!(daily(&s, &store, &all, at("2026-12-29T01:00:00Z"), at("2026-12-30T01:00:00Z"), 1).unwrap(), 3);
    assert_eq!(closes(&store, "bars/1Day/raw/year=2026/part-0000.parquet"), [1.5, 2.0, 7.0]);
    assert!(s.asked.lock().unwrap().iter().all(|a| !a.contains("NEW")));
}

fn ready(store: &Store, through: &str) {
    store.write_text("bars/1Day/raw/universe.txt", "SPY\n").unwrap();
    store.write_text("bars/1Min/market/universe.txt", "SPY\n").unwrap();
    let state = json!({"through": format!("{through}T01:00:00+00:00"), "daily_through": format!("{through}T01:00:00+00:00"), "corp_actions_through": through});
    store.write_text("bars/1Min/market/nightly.json", &state.to_string()).unwrap();
}

#[test]
fn a_dividend_paid_next_year_is_there_and_moves_with_its_day() {
    let f = Folder::new("actions");
    let store = f.store();
    let today = Utc::now().date();
    let year = today.ymd().0;
    ready(&store, &today.to_string());
    let dividend = |id: &str, day: String| ("cash_dividends", json!({"id": id, "symbol": "SPY", "rate": 1, "process_date": day, "ex_date": today.to_string()}));
    let asset = json!({"symbol": "SPY", "exchange": "ARCA", "status": "active", "name": "SPDR", "attributes": ["ptp"], "maintenance_margin_requirement": 30});
    let mut s = Fake { assets: vec![asset], actions: vec![dividend("a", format!("{year}-12-31")), dividend("b", format!("{}-01-15", year + 1)), dividend("c", format!("{year}-12-31"))], ..Default::default() };
    assert_eq!(nightly::update(&s, &store, 2).unwrap(), Vec::<String>::new());
    let ids = |y: i32| -> Vec<String> {
        let rows = store.find(&format!("corporate_actions/{y}.parquet")).map(|p| loose::read(&p).unwrap()).unwrap_or_default();
        rows.iter().map(|r| r["id"].as_str().unwrap().to_string()).collect()
    };
    assert_eq!((ids(year), ids(year + 1)), (vec!["a".to_string(), "c".to_string()], vec!["b".to_string()]));
    s.actions[0] = dividend("a", format!("{}-01-02", year + 1)); // paid two days later
    nightly::update(&s, &store, 2).unwrap();
    let mut next = ids(year + 1);
    next.sort();
    assert_eq!((ids(year), next), (vec!["c".to_string()], vec!["a".to_string(), "b".to_string()]));
}

#[test]
fn a_part_that_fails_keeps_its_place() {
    struct NoMinutes(Fake);
    impl Source for NoMinutes {
        fn get(&self, host: Host, path: &str, q: &[(&str, &str)]) -> Result<String, GetError> {
            if q.contains(&("timeframe", "1Min")) { Err(GetError::Failed("down".into())) } else { self.0.get(host, path, q) }
        }
    }
    let f = Folder::new("fails");
    let store = f.store();
    let day = Day(Utc::now().date().0 - 2).to_string();
    ready(&store, &day);
    let s = NoMinutes(Fake { assets: vec![json!({"symbol": "SPY", "exchange": "ARCA", "status": "active", "name": "SPDR"})], ..Default::default() });
    let failed = nightly::update(&s, &store, 1).unwrap();
    assert_eq!(failed, ["minute bars: down"]);
    let state: Value = serde_json::from_str(&store.text("bars/1Min/market/nightly.json").unwrap().unwrap()).unwrap();
    assert!(state["through"].as_str().unwrap().starts_with(&day));
    assert!(!state["daily_through"].as_str().unwrap().starts_with(&day));
}

#[test]
fn a_minute_corrected_after_the_last_run_is_replaced() {
    let f = Folder::new("corrected");
    let store = f.store();
    let through = Day(Utc::now().date().0 - 2);
    ready(&store, &through.to_string());
    let traded = Day(through.0 - 1).to_string();
    let mut s = Fake { assets: vec![json!({"symbol": "SPY", "exchange": "ARCA", "status": "active", "name": "SPDR"})], ..Default::default() };
    s.bars.insert("SPY".into(), vec![(format!("{traded}T15:00:00Z"), 1.0)]);
    let before = Window { from: at(&format!("{traded}T14:00:00Z")), to: at(&format!("{through}T01:00:00Z")) };
    assert_eq!(minutes(&s, &store, &list(&["SPY"]), before, 200, 1), (1, vec![]));
    s.bars.insert("SPY".into(), vec![(format!("{traded}T15:00:00Z"), 2.0)]);
    assert_eq!(nightly::update(&s, &store, 1).unwrap(), Vec::<String>::new());
    assert_eq!(closes(&store, &minute_path("SPY", &traded[..7])), [2.0]);
}

#[test]
fn a_first_download_is_enough_for_the_nightly_updates() {
    let f = Folder::new("start");
    let store = f.store();
    let listed = |s: &str| json!({"symbol": s, "exchange": "ARCA", "status": "active", "name": s});
    let mut s = Fake { assets: vec![listed("SPY"), listed("QQQ"), listed("OTHER")], ..Default::default() };
    s.actions = vec![("cash_dividends", json!({"id": "a", "symbol": "SPY", "rate": 1, "process_date": "2016-03-18", "ex_date": "2016-03-18"}))];
    // taken over, and no longer in the asset list
    s.actions.push(("cash_mergers", json!({"id": "b", "acquiree_symbol": "GONE", "rate": 9, "process_date": "2017-03-20", "effective_date": "2017-03-20"})));
    s.bars.insert("GONE".into(), vec![("2016-01-05T05:00:00Z".into(), 8.0)]);
    let yesterday = Day(Utc::now().date().0 - 1).to_string();
    for t in ["SPY", "OTHER"] {
        s.bars.insert(t.into(), vec![("2016-01-04T15:00:00Z".into(), 1.0), ("2016-01-05T05:00:00Z".into(), 3.0), (format!("{yesterday}T15:00:00Z"), 2.0)]);
    }
    let mut want = nightly::Wanted { tickers: list(&["NOPE"]), first_year: 2016, daily: false };
    assert_eq!(nightly::start(&s, &store, &want, 2).unwrap_err(), "NOPE is not listed");
    want.tickers = list(&["SPY"]);
    assert_eq!(nightly::start(&s, &store, &want, 2).unwrap(), Vec::<String>::new());
    assert_eq!(store.text("reference/market_days.csv").unwrap().unwrap(), "date,open,close\n2016-01-04,570,960\n2016-11-25,570,780\n");
    assert_eq!(closes(&store, &minute_path("SPY", "2016-01")), [1.0]);
    assert!(store.find("corporate_actions/2016.parquet").is_some() && store.find("bars/1Day/raw").is_none());

    // only the tickers of the list get minute bars, also from the update
    assert_eq!(nightly::update(&s, &store, 1).unwrap(), Vec::<String>::new());
    assert_eq!(store.names("bars/1Min/raw").unwrap(), ["SPY"]);

    // asked for more later: what was there stays
    want = nightly::Wanted { tickers: list(&["QQQ"]), first_year: 2016, daily: true };
    assert_eq!(nightly::start(&s, &store, &want, 2).unwrap(), Vec::<String>::new());
    assert_eq!(store.text("bars/1Min/market/universe.txt").unwrap().unwrap(), "QQQ\nSPY\n");
    assert_eq!(closes(&store, "bars/1Day/raw/year=2016/part-0000.parquet"), [8.0, 3.0, 3.0]);
    assert_eq!(closes(&store, &minute_path("SPY", &yesterday[..7])), [2.0]);
    assert_eq!(nightly::update(&s, &store, 1).unwrap(), Vec::<String>::new());
    assert_eq!(store.names("bars/1Min/raw").unwrap(), ["SPY"]);
}

#[test]
fn made_up_prices_go_the_way_of_real_ones() {
    let f = Folder::new("demo");
    let store = f.store();
    let year = Utc::now().date().ymd().0 - 1;
    let want = nightly::Wanted { tickers: list(&["SPY", "QQQ"]), first_year: year, daily: true };
    assert_eq!(nightly::start(&tl_prices::demo::Demo, &store, &want, 2).unwrap(), Vec::<String>::new());
    let month = closes(&store, &minute_path("SPY", &format!("{year}-03")));
    assert_eq!(month.len() % 390, 0);
    assert!(month.len() >= 20 * 390 && month.iter().all(|p| *p > 1.0));
    // the last minute of a day is its close
    let daily = Table::read_all(&store.find(&format!("bars/1Day/raw/year={year}/part-0000.parquet")).unwrap()).unwrap();
    let (s, c) = (daily.text("symbol").unwrap(), daily.number("close").unwrap());
    let spy: Vec<f64> = (0..s.len()).filter(|i| s[*i].as_deref() == Some("SPY")).filter_map(|i| c[i]).collect();
    assert!(spy.contains(&month[389]) && spy.contains(&month[month.len() - 1]));
}
