//! What a running trader (`tl-trader`) holds, has earned and was alerted about, from its record. Every answer reads the record anew; it is the trader's alone to write.
//! The one thing that goes the other way is a command, and only when the dashboard was started with `--commands on`.
use crate::http::{round, Answer, Fail};
use crate::server::Lab;
use crate::times::Unix;
use axum::extract::{Json, State};
use axum::http::{header, HeaderMap};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use tl_engine::calendar::NyClock;
use tl_engine::types::{Side, Ts, SEC};
use tl_engine::units::Usd;
use tl_trader::commands::{give, Command};
use tl_trader::fact::Orders;
use tl_trader::names::BookId;
use tl_trader::state;

/// The last round trips and alerts that are shown.
const LAST: usize = 50;

/// The folder of a trader, as `tl-trader run --folder` has it.
pub struct Trader {
    pub folder: PathBuf,
    /// Whether commands are passed on.
    pub commands: bool,
}

#[derive(Serialize)]
pub struct Live {
    /// The broker's account; `None` before the first start.
    account: Option<String>,
    /// What the broker says it is worth, and its cash.
    worth: Option<f64>,
    cash: Option<f64>,
    /// The last minute on which the books have acted.
    minute: Option<Unix>,
    commands: bool,
    books: Vec<Book>,
    trips: Vec<Trip>,
    alerts: Vec<Alert>,
}

#[derive(Serialize)]
struct Book {
    id: String,
    /// Its orders go nowhere.
    shadow: bool,
    paused: Option<String>,
    worth: f64,
    today: f64,
    all: f64,
    /// Round trips that are over.
    trips: usize,
    holds: Vec<Holding>,
    orders: Vec<Open>,
}

#[derive(Serialize)]
struct Holding {
    symbol: String,
    /// Below nothing: sold short.
    shares: i64,
    paid: Option<f64>,
    last: Option<f64>,
    gain: Option<f64>,
}

#[derive(Serialize)]
struct Open {
    symbol: String,
    buys: bool,
    shares: u64,
    filled: u64,
}

#[derive(Serialize)]
struct Trip {
    book: String,
    symbol: String,
    long: bool,
    shares: u64,
    t_in: Unix,
    t_out: Unix,
    usd: Option<f64>,
}

#[derive(Serialize)]
struct Alert {
    t: Unix,
    book: Option<String>,
    text: String,
}

fn cents(u: Usd) -> f64 {
    round(u.dollars(), 2).unwrap_or(0.0)
}
fn unix(t: Ts) -> Unix {
    Unix(t.div_euclid(SEC))
}

/// The books at a moment.
fn show(s: &state::State, now: Ts, commands: bool) -> Live {
    let today = NyClock::default().split(now).0;
    let book = |(id, b): (&BookId, &state::Book)| {
        let worth = b.worth(&s.prices);
        let holds = b.holds.iter().filter(|(_, p)| p.held.0 != 0).map(|(t, p)| {
            let last = s.prices.get(t);
            let gain = last.zip(p.price()).map(|(l, paid)| cents(p.held.worth(*l) - p.held.worth(paid)));
            Holding { symbol: t.0.clone(), shares: p.held.0, paid: p.price().and_then(|x| round(x.dollars(), 4)), last: last.and_then(|x| round(x.dollars(), 4)), gain }
        });
        let open = s.open_orders().filter(|o| o.new.book == *id);
        Book {
            id: id.0.clone(), shadow: b.orders == Orders::Shadow, paused: b.paused.clone(), worth: cents(worth), today: cents(worth - b.worth_before(today)), all: cents(worth - b.began_with),
            trips: b.trips.iter().filter(|t| t.ended.is_some()).count(), holds: holds.collect(),
            orders: open.map(|o| Open { symbol: o.new.ticker.0.clone(), buys: o.new.side == Side::Buy, shares: o.new.shares.count(), filled: o.filled.count() }).collect(),
        }
    };
    let mut trips: Vec<Trip> = s.books.iter().flat_map(|(id, b)| b.trips.iter().filter_map(|t| {
        let ended = t.ended?;
        Some(Trip { book: id.0.clone(), symbol: t.ticker.0.clone(), long: t.side == Side::Buy, shares: t.opened.0.count(), t_in: unix(t.began), t_out: unix(ended), usd: t.gain().map(cents) })
    })).collect();
    trips.sort_by_key(|t| std::cmp::Reverse(t.t_out));
    trips.truncate(LAST);
    let alerts = s.alerts.iter().rev().take(LAST).map(|(t, b, text)| Alert { t: unix(*t), book: b.as_ref().map(|b| b.0.clone()), text: text.clone() });
    let said = s.account.as_ref().map(|a| a.1);
    Live {
        account: s.on.clone(), worth: said.map(|a| cents(a.worth)), cash: said.map(|a| cents(a.cash)), minute: s.minute.map(unix), commands,
        books: s.books.iter().map(book).collect(), trips, alerts: alerts.collect(),
    }
}

/// `null` when no trader is shown.
pub async fn live(State(lab): State<Arc<Lab>>) -> Answer<Option<Live>> {
    let read = move || -> Result<Option<Live>, String> {
        let Some(t) = &lab.trader else { return Ok(None) };
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_err(|e| e.to_string())?.as_nanos() as Ts;
        Ok(Some(show(&tl_trader::record::read(&t.folder.join("record.jsonl"))?, now, t.commands)))
    };
    tokio::task::spawn_blocking(read).await.map_err(|e| Fail::Broken(e.to_string()))?.map_err(Fail::Broken).map(Json)
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum What {
    Pause,
    Resume,
    Sell,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Order {
    what: What,
    /// `None`: every book.
    book: Option<String>,
}

/// A page of another site can make a browser send a request here, but not with this header: that would need our leave, which nobody gets.
const OURS: &str = "x-trading-lab";

/// Asked for under a name of this computer. A site whose name was turned to point here comes with its own.
fn from_here(headers: &HeaderMap) -> bool {
    let host = headers.get(header::HOST).and_then(|h| h.to_str().ok()).unwrap_or("");
    let name = host.rsplit_once(':').map_or(host, |(name, _)| name);
    ["127.0.0.1", "localhost"].contains(&name)
}

fn pass_on(t: &Trader, headers: &HeaderMap, o: Order) -> Result<(), Fail> {
    if !t.commands {
        return Err(Fail::Asked("this dashboard takes no commands: start it with --commands on".into()));
    }
    if !headers.contains_key(OURS) || !from_here(headers) {
        return Err(Fail::Asked("a command is taken from the dashboard's own page only, opened as 127.0.0.1 or localhost".into()));
    }
    if let Some(b) = &o.book {
        let s = tl_trader::record::read(&t.folder.join("record.jsonl")).map_err(Fail::Broken)?;
        if !s.books.contains_key(&BookId(b.clone())) {
            return Err(Fail::Missing(format!("no book {b}")));
        }
    }
    let book = o.book.map(BookId);
    let c = match o.what {
        What::Pause => Command::Pause(book),
        What::Resume => Command::Resume(book),
        What::Sell => Command::Sell(book),
    };
    give(&t.folder.join("commands"), &c).map_err(Fail::Broken)
}

pub async fn command(State(lab): State<Arc<Lab>>, headers: HeaderMap, Json(o): Json<Order>) -> Answer<()> {
    let t = lab.trader.as_ref().ok_or_else(|| Fail::Missing("no trader is shown".into()))?;
    pass_on(t, &headers, o).map(Json)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use tl_engine::calendar::Day;
    use tl_engine::types::MINUTE;
    use tl_engine::units::{Price, Shares};
    use tl_trader::commands::waiting;
    use tl_trader::fact::{Fact, NewOrder};
    use tl_trader::record::Record;

    /// A folder of its own, gone at the end.
    struct Folder(PathBuf);
    impl Drop for Folder {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).unwrap();
        }
    }

    fn trader(name: &str, commands: bool) -> (Folder, Trader) {
        let folder = std::env::temp_dir().join(format!("tl-live-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        (Folder(folder.clone()), Trader { folder, commands })
    }

    const BOOK: &str = "spytrend";

    /// 14:40 of a Tuesday in New York.
    fn moment() -> Ts {
        Day::civil(2026, 12, 29).at(880)
    }

    /// Bought 10 at 100 and sold at 101, then sold 5 short at 102, now at 100.
    fn traded(t: &Trader) {
        let mut r = Record::open(&t.folder.join("record.jsonl")).unwrap();
        let (book, at) = (BookId(BOOK.into()), moment() - 60 * MINUTE);
        r.add(at, Fact::Started { program: "test".into(), account: "MADE-UP".into() }).unwrap();
        r.add(at, Fact::Opened { book: book.clone(), money: Usd::new(1000.0), orders: Orders::Shadow }).unwrap();
        for (i, (side, shares, price)) in [(Side::Buy, 10, 100.0), (Side::Sell, 10, 101.0), (Side::Sell, 5, 102.0)].into_iter().enumerate() {
            let (id, price, shares) = (tl_trader::names::OrderId(format!("{BOOK}-20261229-{}", i + 1)), Price::new(price).unwrap(), Shares::new(shares));
            let new = NewOrder { id: id.clone(), book: book.clone(), ticker: "SPY".into(), side, shares, decided: price, bid: None, ask: None };
            let t = at + i as i64 * MINUTE;
            r.add(t, Fact::Order(new)).unwrap();
            r.add(t, Fact::Fill { order: id.clone(), exec: format!("e{i}"), shares, price, traded: t }).unwrap();
            r.add(t, Fact::Ended { order: id, end: tl_trader::fact::End::Filled, why: None }).unwrap();
        }
        r.add(moment(), Fact::Minute { minute: moment(), worth: BTreeMap::from([(book.clone(), 1020.0)]), prices: BTreeMap::from([("SPY".into(), 100.0)]), account: None }).unwrap();
        r.alert(moment(), Some(&book), "a wide quote").unwrap();
    }

    #[test]
    fn the_books_are_shown_as_the_record_has_them() {
        let (_gone, t) = trader("shown", false);
        traded(&t);
        let s = tl_trader::record::read(&t.folder.join("record.jsonl")).unwrap();
        let v = serde_json::to_value(show(&s, moment(), false)).unwrap();
        let b = &v["books"][0];
        assert_eq!((b["id"].as_str(), b["shadow"].as_bool(), b["worth"].as_f64(), b["today"].as_f64(), b["all"].as_f64()), (Some(BOOK), Some(true), Some(1020.0), Some(20.0), Some(20.0)));
        assert_eq!(b["holds"], serde_json::json!([{"symbol": "SPY", "shares": -5, "paid": 102.0, "last": 100.0, "gain": 10.0}]));
        assert_eq!((v["trips"].as_array().unwrap().len(), v["trips"][0]["usd"].as_f64(), v["trips"][0]["long"].as_bool()), (1, Some(10.0), Some(true)));
        assert_eq!((v["alerts"][0]["text"].as_str(), v["account"].as_str()), (Some("a wide quote"), Some("MADE-UP")));
    }

    #[test]
    fn a_command_needs_leave_our_own_page_and_a_book_that_exists() {
        let from = |host: &str, ours: bool| {
            let mut h = HeaderMap::from_iter([(header::HOST, host.parse().unwrap())]);
            if ours {
                h.insert(OURS, "1".parse().unwrap());
            }
            h
        };
        let sell = |book: &str| Order { what: What::Sell, book: Some(book.into()) };
        let (_gone, mut t) = trader("command", false);
        traded(&t);
        let page = from("127.0.0.1:5188", true);
        assert!(matches!(pass_on(&t, &page, sell(BOOK)), Err(Fail::Asked(_))), "not without --commands on");
        t.commands = true;
        assert!(matches!(pass_on(&t, &from("127.0.0.1:5188", false), sell(BOOK)), Err(Fail::Asked(_))), "another site");
        assert!(matches!(pass_on(&t, &from("evil.example:5188", true), sell(BOOK)), Err(Fail::Asked(_))), "a name that points here");
        assert!(matches!(pass_on(&t, &page, sell("none")), Err(Fail::Missing(_))));
        assert!(waiting(&t.folder.join("commands")).unwrap().is_empty());
        pass_on(&t, &page, sell(BOOK)).unwrap();
        pass_on(&t, &from("localhost:5188", true), Order { what: What::Pause, book: None }).unwrap();
        let given: Vec<_> = waiting(&t.folder.join("commands")).unwrap().into_iter().map(|c| c.1.unwrap()).collect();
        assert_eq!(given, [Command::Sell(Some(BookId(BOOK.into()))), Command::Pause(None)]);
    }
}
