//! The recorder against made-up answers, in folders of its own.
use serde_json::{json, Value};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::sync::Mutex;
use tl_engine::calendar::{Day, Session};
use tl_engine::scan::{Before, Rule};
use tl_engine::units::Price;
use tl_prices::alpaca::{GetError, Host, Source};
use tl_prices::download::Utc;
use tl_prices::files::Store;
use tl_prices::record::bars::{stored, Fresh, Market, Minute};
use tl_prices::record::changes::Changes;
use tl_prices::record::day::{Outside, Recording};
use tl_prices::record::halts::{Halts, List};
use tl_prices::record::offers::{assets, loans, Asset, Loan};
use tl_prices::record::{ftp, news};

struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Folder {
        let p = std::env::temp_dir().join(format!("tl-record-{name}-{}", std::process::id()));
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

const DAY: &str = "2026-12-28";

fn rules() -> Vec<Rule> {
    Rule::list(r#"[{"name": "riser", "from": 1, "to": 100, "up": 0.2, "busy": 2, "shares": 1000, "until": 60}]"#).unwrap()
}

fn day() -> Day {
    Day::parse(DAY).unwrap()
}
/// A New York time of the day, in winter.
fn at(hhmm: &str) -> Utc {
    let (h, m) = hhmm.split_once(':').unwrap();
    Utc(day().at(h.parse::<i64>().unwrap() * 60 + m.parse::<i64>().unwrap()))
}

/// Minutes: stock, New York time, volume. Every answer is one page.
#[derive(Default)]
struct Fake {
    bars: Mutex<Vec<(&'static str, &'static str, f64)>>,
    broken: Mutex<bool>,
    news: Vec<Value>,
    no_halts: Mutex<bool>,
    /// Lists asked for, in order; Nasdaq refuses.
    asked: Mutex<Vec<&'static str>>,
}

impl Fake {
    fn add(&self, x: &[(&'static str, &'static str, f64)]) {
        let mut bars = self.bars.lock().unwrap();
        bars.retain(|b| !x.iter().any(|n| (n.0, n.1) == (b.0, b.1)));
        bars.extend(x);
    }
    fn is_broken(&self, x: bool) {
        *self.broken.lock().unwrap() = x;
    }
}

impl Source for Fake {
    fn get(&self, _: Host, path: &str, q: &[(&str, &str)]) -> Result<String, GetError> {
        if *self.broken.lock().unwrap() {
            return Err(GetError::Failed("broken".into()));
        }
        let of = |k: &str| q.iter().find(|x| x.0 == k).map_or("", |x| x.1);
        let within = |t: &str| t >= of("start") && t <= of("end");
        if path == "/v1beta1/news" {
            let from = of("page_token").parse().unwrap_or(0);
            let all: Vec<&Value> = self.news.iter().filter(|n| within(n["created_at"].as_str().unwrap())).collect();
            let next = (from + 1 < all.len()).then(|| (from + 1).to_string());
            return Ok(json!({"news": all.iter().skip(from).take(1).collect::<Vec<_>>(), "next_page_token": next}).to_string());
        }
        if path == "/v2/assets" {
            self.asked.lock().unwrap().push("assets");
            return Ok(json!([{"symbol": "A", "exchange": "NYSE", "tradable": true}, {"symbol": "B", "exchange": "OTC", "tradable": true}]).to_string());
        }
        let mut by: BTreeMap<&str, Vec<Value>> = BTreeMap::new();
        for (s, t, v) in self.bars.lock().unwrap().iter() {
            let t = at(t).text();
            if of("symbols").split(',').any(|x| x == *s) && within(&t) {
                by.entry(s).or_default().push(json!({"t": t, "o": 2.0, "h": 4.0, "l": 1.0, "c": 3.0, "v": v, "n": 3, "vw": 2.5}));
            }
        }
        Ok(json!({"bars": by, "next_page_token": null}).to_string())
    }
}

impl Outside for Fake {
    fn halts(&self, list: List) -> Result<String, String> {
        self.asked.lock().unwrap().push(list.name());
        match list {
            List::Nasdaq => Err("refused".into()),
            List::NewYork if *self.no_halts.lock().unwrap() => Err("no answer".into()),
            List::NewYork => Ok(NEW_YORK.into()),
        }
    }
    fn loans(&self) -> Result<String, String> {
        self.asked.lock().unwrap().push("loans");
        Ok(loan_file(6000, 6001))
    }
}

fn short(x: &[Minute]) -> Vec<(String, i64, f64)> {
    x.iter().map(|m| (m.ticker.to_string(), (m.bar.time.0 - day().at(0)) / 60_000_000_000, m.bar.volume)).collect()
}
fn row(t: &str, hhmm: &str, volume: f64) -> (String, i64, f64) {
    (t.into(), (at(hhmm).0 - day().at(0)) / 60_000_000_000, volume)
}

/// All steps up to a time.
fn all(m: &mut Market, f: &Fake, s: &Store, now: &str) -> Vec<Fresh> {
    std::iter::from_fn(|| m.step(f, s, at(now), at(now)).unwrap()).collect()
}

#[test]
fn each_minute_is_handed_on_once_late_and_corrected_ones_apart() {
    let (d, f) = (Folder::new("once"), Fake::default());
    let s = d.store();
    let mut m = Market::open(&s, day()).unwrap();
    m.watch(["A".into(), "B".into()]);
    f.add(&[("A", "4:00", 10.0), ("B", "4:01", 20.0), ("A", "4:02", 30.0)]);
    let x = all(&mut m, &f, &s, "4:02");
    assert_eq!(x.len(), 1);
    assert_eq!(short(&x[0].minutes), vec![row("A", "4:00", 10.0), row("B", "4:01", 20.0)], "the minute of 4:02 is not over");
    // B's minute of 4:00 comes late, A's is corrected
    f.add(&[("B", "4:00", 5.0), ("A", "4:00", 11.0)]);
    let x = all(&mut m, &f, &s, "4:03");
    assert_eq!((short(&x[0].minutes), short(&x[0].late), x[0].corrected), (vec![row("A", "4:02", 30.0)], vec![row("B", "4:00", 5.0)], 1));
    assert!(all(&mut m, &f, &s, "4:03").is_empty());
    assert_eq!(all(&mut m, &f, &s, "4:04"), vec![Fresh::default()], "a minute without trades");
    let kept = vec![row("A", "4:00", 10.0), row("B", "4:00", 5.0), row("B", "4:01", 20.0), row("A", "4:02", 30.0)];
    assert_eq!(short(&stored(&s, day()).unwrap()), kept, "as they first came");
}

#[test]
fn a_stock_that_joins_is_caught_up_with() {
    let (d, f) = (Folder::new("joins"), Fake::default());
    let s = d.store();
    let mut m = Market::open(&s, day()).unwrap();
    f.add(&[("A", "4:00", 1.0), ("B", "4:00", 2.0), ("C", "4:03", 3.0), ("B", "4:10", 4.0)]);
    m.watch(["A".into()]);
    all(&mut m, &f, &s, "4:10");
    m.watch(["A".into(), "B".into()]);
    assert_eq!(short(&all(&mut m, &f, &s, "4:10")[0].late), vec![row("B", "4:00", 2.0)]);
    m.watch(["C".into()]);
    let x = all(&mut m, &f, &s, "4:11");
    assert_eq!((short(&x[0].late), short(&x[1].minutes)), (vec![row("C", "4:03", 3.0)], vec![row("B", "4:10", 4.0)]));
    assert_eq!(stored(&s, day()).unwrap().len(), 4, "two that joined in the same minute");
}

#[test]
fn nothing_is_lost_by_a_failure_a_restart_or_the_merging_of_an_hour() {
    let (d, f) = (Folder::new("lost"), Fake::default());
    let s = d.store();
    f.add(&[("A", "4:00", 1.0), ("A", "4:40", 2.0), ("A", "5:10", 3.0), ("A", "6:30", 4.0)]);
    let mut m = Market::open(&s, day()).unwrap();
    m.watch(["A".into()]);
    let first = m.step(&f, &s, at("5:20"), at("5:20")).unwrap().unwrap();
    assert_eq!(short(&first.minutes), vec![row("A", "4:00", 1.0)], "half an hour at a time");
    f.is_broken(true);
    assert!(m.step(&f, &s, at("5:20"), at("5:20")).is_err());
    assert_eq!(m.until(), at("4:30"));
    f.is_broken(false);
    let x: Vec<_> = all(&mut m, &f, &s, "5:20").iter().flat_map(|x| short(&x.minutes)).collect();
    assert_eq!(x, vec![row("A", "4:40", 2.0), row("A", "5:10", 3.0)]);
    assert!(s.names("2026-12-28/bars").unwrap().contains(&"h04.parquet".to_string()));

    let mut again = Market::open(&s, day()).unwrap();
    assert_eq!(again.until(), at("5:11"));
    again.watch(["A".into()]);
    let x = all(&mut again, &f, &s, "7:00");
    assert!(x.iter().all(|x| x.late.is_empty() && x.corrected == 0));
    assert_eq!(x.iter().flat_map(|x| short(&x.minutes)).collect::<Vec<_>>(), vec![row("A", "6:30", 4.0)]);
    assert_eq!(s.names("2026-12-28/bars").unwrap(), vec!["h04.parquet", "h05.parquet", "h06.parquet"]);
    assert_eq!(short(&stored(&s, day()).unwrap()), vec![row("A", "4:00", 1.0), row("A", "4:40", 2.0), row("A", "5:10", 3.0), row("A", "6:30", 4.0)]);
}

#[test]
fn the_day_ends_at_eight() {
    let (d, f) = (Folder::new("end"), Fake::default());
    let s = d.store();
    f.add(&[("A", "19:59", 1.0), ("A", "20:00", 2.0)]);
    let mut m = Market::open(&s, day()).unwrap();
    m.watch(["A".into()]);
    all(&mut m, &f, &s, "21:30");
    assert_eq!((m.until(), short(&stored(&s, day()).unwrap())), (at("20:00"), vec![row("A", "19:59", 1.0)]));
}

fn asset(symbol: &str, easy: bool) -> Asset {
    assets(&json!([{"symbol": symbol, "exchange": "NASDAQ", "tradable": true, "easy_to_borrow": easy}]).to_string()).unwrap().remove(0)
}

#[test]
fn a_list_is_kept_as_its_changes_and_known_again_for_every_moment() {
    let d = Folder::new("changes");
    let s = d.store();
    let answers = [
        ("9:00", vec![asset("A", true), asset("B", true)], 2),
        ("9:05", vec![asset("A", true), asset("B", true)], 0),
        ("9:10", vec![asset("A", false), asset("C", true)], 3),
        ("9:15", vec![asset("A", false), asset("B", true), asset("C", true)], 1),
    ];
    for (t, rows, changed) in &answers {
        // opened anew each time, as after a restart
        assert_eq!(Changes::open(&s, day()).unwrap().add(&s, at(t), rows.clone()), Ok(*changed), "{t}");
    }
    for (t, rows, _) in &answers {
        let c = Changes::<Asset>::at(&s, day(), at(t)).unwrap();
        assert_eq!((c.rows().cloned().collect::<Vec<_>>(), c.last()), (rows.clone(), Some(at(t))));
    }
    let mut c = Changes::<Asset>::open(&s, day()).unwrap();
    assert!(c.add(&s, at("9:15"), vec![asset("A", true)]).is_err(), "not after the last");
    assert!(c.add(&s, at("9:20"), vec![]).is_err(), "an empty answer is no list");
    assert!(c.add(&s, at("9:20"), vec![asset("A", true), asset("A", false)]).is_err());
    assert_eq!(c.rows().count(), 3);
}

fn loan_file(rows: usize, said: usize) -> String {
    let mut t = String::from("#BOF|2026.12.28|08:06:49\n#SYM|CUR|NAME|CON|ISIN|REBATERATE|FEERATE|AVAILABLE|FIGI|\n");
    (0..rows).for_each(|i| t += &format!("S{i}|USD|N|{i}|X|-1.5|5.25|>10000000|F|\n"));
    t + "CAD1|CAD|N|999999|X|1|1|100|F|\n" + &format!("#EOF|{said}\n")
}

#[test]
fn the_list_of_loans_is_read_whole_or_not_at_all() {
    let (time, x) = loans(&loan_file(6000, 6001)).unwrap();
    assert_eq!(time, Utc(at("8:06").0 + 49_000_000_000));
    assert_eq!((x.len(), &x[7]), (6000, &Loan { symbol: "S7".into(), con: 7, rebate: Some(-1.5), fee: Some(5.25), available: 10_000_000 }));
    assert!(loans(&loan_file(6000, 6002)).unwrap_err().contains("6001 rows"));
    assert!(loans(&loan_file(100, 101)).unwrap_err().contains("only 100"));
    let cut = loan_file(6000, 6001);
    assert!(loans(&cut[..cut.len() / 2]).unwrap_err().contains("cut off"));
    assert!(loans(&loan_file(6000, 6001).replace("|N|7|", "|N|x|")).is_err());
}

const NASDAQ: &str = r#"<?xml version="1.0"?><rss version="2.0" xmlns:ndaq="http://www.nasdaqtrader.com/"><channel><title>x</title>
<item><title>ABC</title><ndaq:HaltDate>12/28/2026</ndaq:HaltDate><ndaq:HaltTime>09:31:05.123</ndaq:HaltTime><ndaq:IssueSymbol>ABC</ndaq:IssueSymbol><ndaq:IssueName>A &amp; B Inc</ndaq:IssueName><ndaq:Market>NASDAQ</ndaq:Market><ndaq:ReasonCode>LUDP</ndaq:ReasonCode><ndaq:PauseThresholdPrice></ndaq:PauseThresholdPrice><ndaq:ResumptionDate></ndaq:ResumptionDate><ndaq:ResumptionQuoteTime></ndaq:ResumptionQuoteTime><ndaq:ResumptionTradeTime></ndaq:ResumptionTradeTime></item>
<item><title>ONE</title><ndaq:HaltDate>12/28/2026</ndaq:HaltDate><ndaq:HaltTime>10:00:00</ndaq:HaltTime><ndaq:IssueSymbol>ONE</ndaq:IssueSymbol><ndaq:IssueName>One</ndaq:IssueName><ndaq:Market>NASDAQ</ndaq:Market><ndaq:ReasonCode>M</ndaq:ReasonCode><ndaq:PauseThresholdPrice /><ndaq:ResumptionDate>12/28/2026</ndaq:ResumptionDate><ndaq:ResumptionQuoteTime>10:05:00</ndaq:ResumptionQuoteTime><ndaq:ResumptionTradeTime>10:10:00</ndaq:ResumptionTradeTime></item>
</channel></rss>
"#;
const NEW_YORK: &str = "Halt Date,Halt Time,Symbol,Name,Exchange,Reason,Resume Date,NYSE Resume Time\n\
    2026-12-28,09:31:05,ABC,\"A & B, Inc\",Nasdaq,LULD pause,2026-12-28,09:36:05\n2026-12-28,11:00:00,NYX,Other,NYSE,News pending,,\n";

#[test]
fn both_lists_of_halts_are_read_and_a_refusal_is_not_an_empty_list() {
    let n = List::Nasdaq.parse(NASDAQ).unwrap();
    assert_eq!((&*n[0].symbol, n[0].name.as_deref(), n[0].at, n[0].trades), ("ABC", Some("A & B Inc"), Utc(at("9:31").0 + 5_123_000_000), None));
    assert_eq!((n[1].reason.as_deref(), n[1].quotes, n[1].trades), (Some("M"), Some(at("10:05")), Some(at("10:10"))));
    let y = List::NewYork.parse(NEW_YORK).unwrap();
    assert_eq!((y[0].name.as_deref(), y[0].at, y[0].trades), (Some("A & B, Inc"), Utc(at("9:31").0 + 5_000_000_000), Some(Utc(at("9:36").0 + 5_000_000_000))));
    assert_eq!((y.len(), y[1].trades), (2, None));
    for l in List::ALL {
        assert!(l.parse("<html><body>Access denied</body></html>").is_err(), "{l:?}");
        assert!(l.parse("").is_err(), "{l:?}");
    }
    assert!(List::Nasdaq.parse(&NASDAQ[..NASDAQ.len() / 2]).is_err(), "cut off");
    assert_eq!(List::Nasdaq.parse("<rss><channel></channel></rss>"), Ok(vec![]), "a day without halts");
}

#[test]
fn a_halt_on_both_lists_is_one_and_what_one_list_alone_had_is_known() {
    let d = Folder::new("halts");
    let s = d.store();
    let mut h = Halts::open(&s, day()).unwrap();
    assert_eq!(h.add(&s, day(), List::NewYork, at("9:33"), List::NewYork.parse(NEW_YORK).unwrap()), Ok(2));
    assert_eq!(h.add(&s, day(), List::Nasdaq, at("9:34"), List::Nasdaq.parse(NASDAQ).unwrap()), Ok(2));
    let h = RefCell::new(Halts::open(&s, day()).unwrap());
    let ends = NASDAQ.replacen("<ndaq:ResumptionDate></ndaq:ResumptionDate>", "<ndaq:ResumptionDate>12/28/2026</ndaq:ResumptionDate>", 1);
    let ends = ends.replacen("<ndaq:ResumptionTradeTime></", "<ndaq:ResumptionTradeTime>09:36:06</", 1);
    let add = |t: &str, text: &str| h.borrow_mut().add(&s, day(), List::Nasdaq, at(t), List::Nasdaq.parse(text).unwrap());
    assert_eq!((add("9:35", NASDAQ), add("9:37", &ends), add("9:38", &ends)), (Ok(0), Ok(1), Ok(0)), "only what is new is stored");
    for h in [h.into_inner(), Halts::open(&s, day()).unwrap()] {
        let x = h.together();
        assert_eq!(x.iter().map(|x| &*x.halt.symbol).collect::<Vec<_>>(), ["ABC", "ONE", "NYX"]);
        assert_eq!((x[0].list, x[0].first_seen, x[0].halt.trades), (List::Nasdaq, at("9:33"), Some(Utc(at("9:36").0 + 6_000_000_000))));
        let alone = |l| h.only(l).iter().map(|x| x.halt.symbol.to_string()).collect::<Vec<_>>();
        assert_eq!((alone(List::Nasdaq), alone(List::NewYork)), (vec!["ONE".to_string()], vec!["NYX".to_string()]));
    }
}

#[test]
fn news_are_kept_by_day_without_pictures() {
    let first = news::FIRST;
    let (d, next) = (Folder::new("news"), Day(first.0 + 1));
    let article = |id: i32, t: String| json!({"id": id, "created_at": t, "images": [1, 2], "symbols": ["A"]});
    let f = Fake { news: vec![article(1, format!("{first}T10:00:00Z")), article(2, format!("{first}T11:00:00Z")), article(3, format!("{next}T00:00:00Z"))], ..Fake::default() };
    let s = d.store();
    let lines = |x: Day| {
        let mut t = String::new();
        flate2::read::GzDecoder::new(std::fs::File::open(d.0.join(format!("news/alpaca/{x}.jsonl.gz"))).unwrap()).read_to_string(&mut t).unwrap();
        t.lines().map(|l| serde_json::from_str::<Value>(l).unwrap()).collect::<Vec<_>>()
    };
    assert!(news::update(&f, &s, next).is_empty());
    assert_eq!((lines(first).iter().map(|a| a["id"].as_i64().unwrap()).collect::<Vec<_>>(), lines(next).len()), (vec![1, 2], 1), "midnight belongs to the next day");
    assert!(lines(first)[0].get("images").is_none());
    f.is_broken(true);
    let failed = news::update(&f, &s, Day(first.0 + 5));
    assert_eq!(failed.len(), 4, "the days missing; the first two are there and old");
    assert_eq!(lines(first).len(), 2, "a failure leaves what was there");
}

/// A server that knows one file; `last` is its word after it.
fn server(last: &'static str) -> u16 {
    let control = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = control.local_addr().unwrap().port();
    std::thread::spawn(move || {
        let (mut c, _) = control.accept().unwrap();
        let data = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        c.write_all(b"220-Welcome\r\n220 ready\r\n").unwrap();
        for line in BufReader::new(c.try_clone().unwrap()).lines().map_while(Result::ok) {
            let say = match line.split(' ').next().unwrap() {
                "USER" => "331 password\r\n".to_string(),
                "PASS" => "230 in\r\n".into(),
                "TYPE" => "200 ok\r\n".into(),
                "EPSV" => format!("229 Entering Extended Passive Mode (|||{}|)\r\n", data.local_addr().unwrap().port()),
                "RETR" if line == "RETR usa.txt" => {
                    c.write_all(b"150 here it comes\r\n").unwrap();
                    data.accept().unwrap().0.write_all(b"some rows").unwrap();
                    last.into()
                }
                _ => "550 no such file\r\n".into(),
            };
            if c.write_all(say.as_bytes()).is_err() {
                break;
            }
        }
    });
    port
}

#[test]
fn a_file_is_fetched_whole_or_not_at_all() {
    assert_eq!(ftp::fetch("127.0.0.1", server("226 done\r\n"), "x", "usa.txt"), Ok(b"some rows".to_vec()));
    assert!(ftp::fetch("127.0.0.1", server("426 broken off\r\n"), "x", "usa.txt").unwrap_err().contains("426"));
    assert!(ftp::fetch("127.0.0.1", server("226 done\r\n"), "x", "other.txt").unwrap_err().contains("550"));
}

#[test]
fn a_day_asks_for_what_is_due_and_scans_what_comes() {
    let (d, f) = (Folder::new("day"), Fake::default());
    let s = d.store();
    let session = Session { day: day(), close: 960 };
    let stock = Before { close: Price::new(2.0).unwrap(), usual: 100.0, unfit: None };
    let stocks = BTreeMap::from([("A".into(), stock)]);
    // closes at 3, half above yesterday
    f.add(&[("A", "8:00", 1e6), ("B", "8:00", 1e6), ("A", "8:20", 1e6)]);
    let mut r = Recording::open(&s, session, &rules(), &stocks, 16, &List::ALL).unwrap();
    let t = r.turn(&f, &s, at("8:17"));
    assert_eq!(t.failed, ["nasdaq: refused"], "and all the others were asked");
    assert_eq!(t.fresh.iter().flat_map(|x| short(&x.minutes)).collect::<Vec<_>>(), vec![row("A", "8:00", 1e6)], "sixteen minutes back, without what is not on an exchange");
    assert!(t.finds.iter().any(|x| x.starts_with("2026-12-28,A,riser,480,3")), "{:?}", t.finds);
    r.turn(&f, &s, at("8:18"));
    assert_eq!(*f.asked.lock().unwrap(), ["nasdaq", "nyse", "assets", "loans", "nyse"], "a long list every 15 minutes, a list that failed not the next minute");
    drop(r);
    let written = s.text("2026-12-28/finds.csv").unwrap();
    let mut r = Recording::open(&s, session, &rules(), &stocks, 16, &List::ALL).unwrap();
    assert!(r.turn(&f, &s, at("8:19")).finds.is_empty(), "after a restart nothing is found twice");
    assert_eq!(s.text("2026-12-28/finds.csv").unwrap(), written);
    assert_eq!(f.asked.lock().unwrap()[5..], ["nasdaq", "nyse"], "nor a long list asked again");
    assert!(!r.over());
    r.turn(&f, &s, at("20:16"));
    assert!(r.over());
}

/// Refuses every list outside Alpaca, and counts how often it is asked.
#[derive(Default)]
struct Shut(Mutex<BTreeMap<&'static str, Vec<i64>>>, Mutex<i64>);

impl Shut {
    fn refuse(&self, what: &'static str) -> Result<String, String> {
        self.0.lock().unwrap().entry(what).or_default().push(*self.1.lock().unwrap());
        Err("403".into())
    }
}

impl Source for Shut {
    fn get(&self, _: Host, _: &str, _: &[(&str, &str)]) -> Result<String, GetError> {
        self.refuse("alpaca").map_err(GetError::Failed)
    }
}

impl Outside for Shut {
    fn halts(&self, list: List) -> Result<String, String> {
        self.refuse(list.name())
    }
    fn loans(&self) -> Result<String, String> {
        self.refuse("loans")
    }
}

#[test]
fn a_site_that_refuses_is_asked_more_and_more_rarely() {
    let d = Folder::new("refused");
    let (s, shut) = (d.store(), Shut::default());
    let session = Session { day: day(), close: 960 };
    let mut r = Recording::open(&s, session, &rules(), &BTreeMap::new(), 16, &List::ALL).unwrap();
    for m in 240..1216 {
        *shut.1.lock().unwrap() = m;
        r.turn(&shut, &s, Utc(day().at(m)));
    }
    let asked = shut.0.lock().unwrap();
    assert_eq!(asked["nyse"][..6], [240, 242, 246, 254, 264, 274], "the only source of halts at least every ten minutes");
    assert!(asked["nyse"].len() < 101);
    for what in ["nasdaq", "loans", "alpaca"] {
        assert_eq!(asked[what][..8], [240, 242, 246, 254, 270, 302, 362, 422], "{what}");
        assert!(asked[what].len() <= 22, "{what}: {} times in a day", asked[what].len());
    }
}

#[test]
fn after_an_answer_a_list_is_asked_as_usual_again_and_one_left_out_never() {
    let (d, f) = (Folder::new("usual"), Fake::default());
    let s = d.store();
    let session = Session { day: day(), close: 960 };
    let mut r = Recording::open(&s, session, &rules(), &BTreeMap::new(), 16, &[List::NewYork]).unwrap();
    let asked = |f: &Fake| std::mem::take(&mut *f.asked.lock().unwrap());
    r.turn(&f, &s, at("8:00"));
    assert_eq!(asked(&f), ["nyse", "assets", "loans"], "Nasdaq is left out");
    f.is_broken(true);
    r.turn(&f, &s, at("8:15"));
    r.turn(&f, &s, at("8:16"));
    f.is_broken(false);
    asked(&f);
    r.turn(&f, &s, at("8:17"));
    assert_eq!(asked(&f), ["nyse", "assets"], "two minutes after the failure");
    r.turn(&f, &s, at("8:18"));
    assert_eq!(asked(&f), ["nyse"]);
}

#[test]
fn a_source_that_falls_silent_is_told_once_and_when_it_answers_again() {
    let (d, f) = (Folder::new("silent"), Fake::default());
    let s = d.store();
    let session = Session { day: day(), close: 960 };
    let mut r = Recording::open(&s, session, &rules(), &BTreeMap::new(), 16, &[List::NewYork]).unwrap();
    let mut told: Vec<(i64, bool, String)> = Vec::new();
    for m in 480..560 {
        *f.no_halts.lock().unwrap() = (500..530).contains(&m);
        told.extend(r.turn(&f, &s, Utc(day().at(m))).alerts.into_iter().map(|a| (m, a.silent, a.text)));
    }
    let text = |x: &str| format!("Recorder: nyse {x} minutes");
    assert_eq!(told, [(510, true, text("has not answered for 11")), (534, false, text("answers again after 35"))]);
}
