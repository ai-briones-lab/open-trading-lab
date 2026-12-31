//! What is sent to Alpaca and how its answers are read. No connection: a list of answers. Their form is that of its documentation and of real answers.
use std::cell::RefCell;
use std::collections::VecDeque;
use std::time::Duration;
use tl_engine::calendar::{Day, Session};
use tl_engine::types::{Side, MINUTE};
use tl_engine::units::{Price, Shares};
use tl_trader::alpaca::{Alpaca, Host, Request, Web};
use tl_trader::bars::{Change, Market, Source};
use tl_trader::fact::{End, NewOrder};
use tl_trader::gateway::{Gateway, Looked, Sent};
use tl_trader::times::moment;

#[derive(Default)]
struct Script {
    answers: RefCell<VecDeque<Result<(u16, String), String>>>,
    asked: RefCell<Vec<(Host, Request)>>,
}

impl Web for &Script {
    fn once(&self, host: Host, r: &Request) -> Result<(u16, String), String> {
        self.asked.borrow_mut().push((host, r.clone()));
        self.answers.borrow_mut().pop_front().expect("asked more often than the test thinks")
    }
    fn pause(&self, _: Duration) {}
}

fn script(answers: &[(u16, &str)]) -> Script {
    let answers = answers.iter().map(|(s, t)| if *s == 0 { Err((*t).to_string()) } else { Ok((*s, (*t).to_string())) }).collect();
    Script { answers: RefCell::new(answers), asked: RefCell::default() }
}

fn order() -> NewOrder {
    let p = Price::new(100.0).unwrap();
    NewOrder { id: "aa-20261214-1".into(), book: "aa".into(), ticker: "SPY".into(), side: Side::Sell, shares: Shares::new(7), decided: p, bid: None, ask: None }
}

const NEW: &str = r#"{"id":"b1","client_order_id":"aa-20261214-1","status":"pending_new","filled_qty":"0","qty":"7"}"#;

#[test]
fn an_order_is_sent_once_to_the_account_of_the_setup() {
    for (real, host) in [(false, Host::Paper), (true, Host::Real)] {
        let s = script(&[(200, NEW)]);
        assert_eq!(Alpaca::new(&s, real).send(&order()), Sent::There("b1".into()));
        let asked = s.asked.borrow();
        let [(h, Request::Post { path, json })] = &asked[..] else { panic!("{asked:?}") };
        assert_eq!((*h, path.as_str()), (host, "/v2/orders"));
        let json: serde_json::Value = serde_json::from_str(json).unwrap();
        let expected = serde_json::json!({"symbol": "SPY", "qty": "7", "side": "sell", "type": "market", "time_in_force": "day", "client_order_id": "aa-20261214-1"});
        assert_eq!(json, expected);
    }
}

#[test]
fn a_refusal_is_certain_and_a_lost_answer_is_looked_for() {
    let sent = |answers: &[(u16, &str)]| {
        let s = script(answers);
        let r = Alpaca::new(&s, false).send(&order());
        assert!(s.answers.borrow().is_empty());
        assert_eq!(s.asked.borrow().iter().filter(|(_, r)| matches!(r, Request::Post { .. })).count(), 1, "never sent twice");
        r
    };
    assert!(matches!(sent(&[(403, "insufficient buying power")]), Sent::Refused(w) if w.contains("insufficient")));
    assert_eq!(sent(&[(0, "timeout"), (200, NEW)]), Sent::There("b1".into()));
    assert_eq!(sent(&[(200, "<html>"), (200, NEW)]), Sent::There("b1".into()));
    assert!(matches!(sent(&[(0, "timeout"), (404, "")]), Sent::Unknown(_)));
    assert!(matches!(sent(&[(500, ""), (500, ""), (0, "x"), (500, "")]), Sent::Unknown(_)));
    assert!(matches!(sent(&[(429, "too many"), (404, "")]), Sent::Unknown(_)));
}

#[test]
fn the_fate_of_an_order_is_read_and_an_unknown_word_is_an_error() {
    let look = |status: &str, filled: &str| {
        let s = script(&[(200, &NEW.replace("pending_new", status).replace(r#""filled_qty":"0""#, &format!(r#""filled_qty":"{filled}""#)))]);
        Alpaca::new(&s, false).look(&order().id)
    };
    let looked = |filled, end| Ok(Some(Looked { broker: "b1".into(), filled: Shares::new(filled), end }));
    assert_eq!(look("partially_filled", "3"), looked(3, None));
    assert_eq!(look("filled", "7"), looked(7, Some(End::Filled)));
    assert_eq!(look("canceled", "2"), looked(2, Some(End::Cancelled)));
    assert!(look("eaten", "0").is_err() && look("filled", "1.5").is_err());
    assert_eq!(Alpaca::new(&script(&[(404, "")]), false).look(&order().id), Ok(None));
    assert!(Alpaca::new(&script(&[(500, ""), (500, ""), (500, "")]), false).look(&order().id).is_err());
}

#[test]
fn a_cancel_that_comes_too_late_is_no_error() {
    for (status, ok) in [(204, true), (404, true), (422, true), (403, false), (500, false)] {
        assert_eq!(Alpaca::new(&script(&[(status, "x")]), false).cancel("b1").is_ok(), ok, "{status}");
    }
}

#[test]
fn fills_come_in_pages() {
    let one = |i: usize| format!(r#"{{"id":"x{i}","order_id":"b1","qty":"1","price":"100.5","side":"sell_short","transaction_time":"2026-12-14T14:31:00.5Z"}}"#);
    let page = |r: std::ops::Range<usize>| format!("[{}]", r.map(one).collect::<Vec<_>>().join(","));
    let s = script(&[(200, &page(0..100)), (200, &page(100..103))]);
    let fills = Alpaca::new(&s, false).fills(moment("2026-12-14T14:30:00Z").unwrap()).unwrap();
    assert_eq!((fills.len(), fills[102].exec.as_str(), fills[0].traded), (103, "x102", moment("2026-12-14T14:31:00.5Z").unwrap()));
    let Request::Get { query, .. } = &s.asked.borrow()[1].1 else { panic!() };
    assert!(query.contains(&("page_token", "x99".into())) && query.contains(&("after", "2026-12-14T14:30:00Z".into())));
}

#[test]
fn account_positions_hours_and_quotes() {
    let account = r#"{"account_number":"PA9","status":"ACTIVE","equity":"100000.5","cash":"-5","trading_blocked":false}"#;
    let a = Alpaca::new(&script(&[(200, account)]), false).account().unwrap();
    assert_eq!((a.number.as_str(), a.said.worth.dollars(), a.said.cash.dollars(), a.may_trade), ("PA9", 100_000.5, -5.0, true));
    let blocked = account.replace("false", "true");
    assert!(!Alpaca::new(&script(&[(200, &blocked)]), false).account().unwrap().may_trade);
    let positions = r#"[{"symbol":"SPY","qty":"-44","side":"short"},{"symbol":"QQQ","qty":"1.5","side":"long"}]"#;
    let held = Alpaca::new(&script(&[(200, positions)]), false).positions().unwrap();
    assert_eq!((held[&"SPY".into()], held[&"QQQ".into()]), (-44.0, 1.5));
    let clock = r#"{"timestamp":"2026-12-14T09:31:00.1-05:00","is_open":true,"next_open":"2026-12-15T09:30:00-05:00","next_close":"2026-12-14T16:00:00-05:00"}"#;
    let h = Alpaca::new(&script(&[(200, clock)]), false).hours().unwrap();
    assert!(h.open && h.closes == Day::parse("2026-12-14").unwrap().at(960));
    let quote = r#"{"SPY":{"latestQuote":{"bp":0,"ap":100.1},"latestTrade":{"p":100.05}}}"#;
    let o = Alpaca::new(&script(&[(200, quote)]), false).offer(&"SPY".into()).unwrap();
    assert_eq!((o.bid, o.ask, o.last), (None, Price::new(100.1), Price::new(100.05)));
}

#[test]
fn prices_sessions_and_changes() {
    let day = Day::parse("2026-12-24").unwrap();
    let calendar = r#"[{"date":"2026-12-24","open":"09:30","close":"13:00"}]"#;
    assert_eq!(Alpaca::new(&script(&[(200, calendar)]), false).sessions(day, day), Ok(vec![Session { day, close: 780 }]));
    let bar = |t: &str| format!(r#"{{"t":"{t}","o":1,"h":3,"l":0.5,"c":2,"v":10,"n":1,"vw":1.5}}"#);
    let first = format!(r#"{{"bars":[{}],"next_page_token":"p2"}}"#, bar("2026-12-24T14:30:00Z"));
    let second = format!(r#"{{"bars":[{}],"next_page_token":null}}"#, bar("2026-12-24T14:31:00Z"));
    let s = script(&[(200, &first), (200, &second)]);
    let from = day.at(570);
    let m = Alpaca::new(&s, false).minutes("SPY", from, from + 2 * MINUTE, Source::Iex).unwrap();
    assert_eq!((m.len(), m[&from].high, m[&(from + MINUTE)].vwap), (2, 3.0, 1.5));
    let (host, Request::Get { query, .. }) = &s.asked.borrow()[1] else { panic!() };
    assert_eq!(*host, Host::Prices);
    // the minute that begins at the end is not asked for
    for q in [("feed", "iex"), ("start", "2026-12-24T14:30:00Z"), ("end", "2026-12-24T14:31:59Z"), ("page_token", "p2")] {
        assert!(query.contains(&(q.0, q.1.into())), "{q:?} in {query:?}");
    }
    let actions = r#"{"corporate_actions":{"cash_dividends":[{"ex_date":"2026-12-21","rate":1.9}],"reverse_splits":[{"ex_date":"2026-12-22","new_rate":1,"old_rate":10}]},"next_page_token":null}"#;
    let c = Alpaca::new(&script(&[(200, actions)]), false).changes("SPY", day, day).unwrap();
    assert_eq!(c, [(Day::parse("2026-12-21").unwrap(), Change::Dividend(1.9)), (Day::parse("2026-12-22").unwrap(), Change::Split(0.1))]);
}
