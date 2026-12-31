//! Whole sessions with the loop itself, at a made-up broker and on made-up prices.
mod world;
use std::cell::Cell;
use tl_engine::calendar::{Day, OPEN};
use tl_engine::types::{Ts, MINUTE, SEC};
use tl_trader::commands::{give, Command};
use tl_trader::fact::End;
use tl_trader::gateway::MarketHours;
use tl_trader::record::Record;
use tl_trader::setup::Setup;
use tl_trader::trader::Trader;
use world::{Broker, Folder, Made, Mood};

/// A Monday.
fn day() -> Day {
    Day::parse("2026-12-14").unwrap()
}

const VWAP: &str = r#"{"account":{"paper":{}},"prices":"paid","books":{"aa":{"strategy":{"vwap_trend":{}},"tickers":["SPY"],"dollars":10000,"orders":"broker"}}}"#;

/// Below the average until 100 minutes after the opening, then above it.
fn turns(_: Day, m: i64) -> f64 {
    if m < 100 { 100.0 - m as f64 * 0.001 } else { 100.5 }
}

struct Play<F> {
    folder: Folder,
    gw: Broker,
    market: Made<F>,
}

impl<F: Fn(Day, i64) -> f64> Play<F> {
    fn new(name: &str, price: F) -> Play<F> {
        let gw = Broker::new();
        gw.quote("SPY", 99.99, 100.01);
        gw.hours.set(MarketHours { open: true, opens: day().at(OPEN) + 1440 * MINUTE, closes: day().at(960) });
        Play { folder: Folder::new(name), gw, market: Made { price, down: Cell::new(false) } }
    }
    fn start(&self, setup: &str, now: Ts) -> Trader<'_> {
        let rec = Record::open(&self.folder.record()).unwrap();
        Trader::start(Setup::parse(setup).unwrap(), rec, &self.gw, &self.market, self.folder.0.join("commands"), now).unwrap()
    }
    /// Passes from a minute after the opening to another, three a minute.
    fn run(&self, t: &mut Trader, from: i64, to: i64) {
        for m in from..to {
            for s in [1, 5, 30] {
                let now = day().at(OPEN + m) + s * SEC;
                self.gw.now.set(now);
                t.pass(now).unwrap();
            }
        }
    }
    fn sent(&self) -> Vec<i64> {
        self.gw.sent().iter().map(|x| x.1).collect()
    }
}

#[test]
fn a_session_turns_once_and_ends_with_nothing() {
    let p = Play::new("session", turns);
    let mut t = p.start(VWAP, day().at(OPEN));
    p.run(&mut t, 0, 389);
    // short at 99.999..., bought back and long from the minute after the jump, sold two minutes before the close
    let sent = p.sent();
    assert_eq!(sent.len(), 4, "{sent:?}");
    assert_eq!((sent[0], sent[1], sent[2], sent[3]), (-100, 100, sent[2], -sent[2]));
    assert!(sent[2] > 0);
    let closing = t.record().state().orders.values().map(|o| o.made).max().unwrap();
    assert_eq!(closing, day().at(958) + SEC);
    assert!(t.record().state().at_broker().is_empty());
    assert!(t.record().state().alerts.is_empty(), "{:?}", t.record().state().alerts);
}

#[test]
fn a_program_killed_every_minute_does_the_same() {
    let whole = Play::new("whole", turns);
    let mut t = whole.start(VWAP, day().at(OPEN));
    whole.run(&mut t, 0, 389);
    let cut = Play::new("cut", turns);
    for m in 0..389 {
        let mut t = cut.start(VWAP, day().at(OPEN + m));
        cut.run(&mut t, m, m + 1);
    }
    assert_eq!(whole.gw.sent(), cut.gw.sent());
}

#[test]
fn after_a_break_the_book_goes_where_it_should_be() {
    let p = Play::new("break", turns);
    let mut t = p.start(VWAP, day().at(OPEN));
    p.run(&mut t, 0, 50);
    drop(t);
    let mut t = p.start(VWAP, day().at(OPEN + 200));
    p.run(&mut t, 200, 202);
    assert_eq!(p.sent().len(), 3, "{:?}", p.sent());
    assert!(t.record().state().books[&"aa".into()].held(&"SPY".into()).0 > 0);
}

#[test]
fn a_missed_quick_move_is_left_alone_but_a_missed_exit_is_not() {
    const RSI: &str = r#"{"account":{"paper":{}},"prices":"paid","books":{"aa":{"strategy":{"rsi_scalp":{"minutes":5}},"tickers":["SPY"],"dollars":10000,"orders":"broker"}}}"#;
    // a fall for an hour from minute 60 on, then a rise
    let price = |_: Day, m: i64| 100.0 + if m < 60 { (m % 2) as f64 * 0.01 } else if m < 120 { -(m - 60) as f64 * 0.05 } else { -3.0 + (m - 120) as f64 * 0.05 };
    let p = Play::new("rsi", price);
    let mut t = p.start(RSI, day().at(OPEN));
    p.run(&mut t, 0, 59);
    let before = p.sent().len();
    drop(t);
    let mut t = p.start(RSI, day().at(OPEN + 112));
    p.run(&mut t, 112, 113);
    assert_eq!(p.sent().len(), before, "bought at 65 minutes in the backtest, 47 minutes ago");
    drop(t);
    let q = Play::new("rsi-exit", price);
    let mut t = q.start(RSI, day().at(OPEN));
    q.run(&mut t, 0, 100);
    assert!(q.sent().last().unwrap() > &0, "{:?}", q.sent());
    let n = q.sent().len();
    drop(t);
    let mut t = q.start(RSI, day().at(OPEN + 183));
    q.run(&mut t, 183, 184);
    assert_eq!(q.sent().len(), n + 1);
    assert!(t.record().state().at_broker().is_empty());
}

#[test]
fn commands_pause_resume_and_sell() {
    let p = Play::new("commands", turns);
    let folder = p.folder.0.join("commands");
    let mut t = p.start(VWAP, day().at(OPEN));
    give(&folder, &Command::Pause(None)).unwrap();
    p.run(&mut t, 0, 20);
    assert_eq!(p.sent().len(), 0);
    give(&folder, &Command::Resume(Some("aa".into()))).unwrap();
    p.run(&mut t, 20, 25);
    assert_eq!(p.sent().len(), 1);
    give(&folder, &Command::Sell(Some("aa".into()))).unwrap();
    p.run(&mut t, 25, 40);
    assert_eq!(p.sent(), [-100, 100]);
    give(&folder, &Command::Pause(Some("zz".into()))).unwrap();
    std::fs::write(folder.join("9.json"), "nonsense").unwrap();
    p.run(&mut t, 40, 41);
    assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 0);
    assert_eq!(t.record().state().commands.len(), 5);
}

#[test]
fn without_prices_the_book_stays_and_catches_up() {
    let p = Play::new("noprices", turns);
    let mut t = p.start(VWAP, day().at(OPEN));
    p.run(&mut t, 0, 90);
    p.market.down.set(true);
    p.run(&mut t, 90, 110);
    assert_eq!(p.sent().len(), 1);
    p.market.down.set(false);
    p.run(&mut t, 110, 111);
    assert_eq!(p.sent().len(), 3);
    let told: Vec<_> = t.record().state().alerts.iter().map(|a| a.2.clone()).collect();
    assert_eq!(told, ["prices of SPY: no connection", "prices of SPY: works again"]);
}

#[test]
fn a_sale_before_the_close_that_is_refused_is_tried_every_minute_and_told() {
    let p = Play::new("refused", turns);
    let mut t = p.start(VWAP, day().at(OPEN));
    p.run(&mut t, 0, 388);
    p.gw.mood.set(Mood::Refuses);
    p.run(&mut t, 388, 390);
    let refused = t.record().state().orders.values().filter(|o| o.end == Some(End::Rejected)).count();
    assert_eq!(refused, 2);
    let after = day().at(961);
    p.gw.hours.set(MarketHours { open: false, opens: day().at(OPEN) + 1440 * MINUTE, closes: day().at(960) + 1440 * MINUTE });
    t.pass(after).unwrap();
    assert!(t.record().state().alerts.back().unwrap().2.contains("held after the close"));
}

#[test]
fn the_wrong_account_and_a_changed_book_are_refused() {
    let p = Play::new("account", turns);
    let open = |setup: &str| {
        let rec = Record::open(&p.folder.record()).unwrap();
        Trader::start(Setup::parse(setup).unwrap(), rec, &p.gw, &p.market, p.folder.0.join("commands"), day().at(OPEN)).err()
    };
    assert!(open(&VWAP.replace(r#"{"paper":{}}"#, r#"{"real":{"number":"77"}}"#)).unwrap().contains("account 77"));
    assert_eq!(open(VWAP), None);
    assert!(open(&VWAP.replace("broker", "shadow")).unwrap().contains("needs a new book"));
    assert!(open(&VWAP.replace(r#"{"paper":{}}"#, r#"{"real":{"number":"PA1"}}"#)).unwrap().contains("belongs to account paper PA1"));
}

#[test]
fn a_setup_with_a_wrong_word_does_not_start() {
    assert!(Setup::parse(VWAP).is_ok());
    for (from, to) in [("vwap_trend", "wvap"), ("10000", "0"), ("\"aa\"", "\"a-a\""), ("SPY", "spy"), ("\"orders\"", "\"order\""), ("[\"SPY\"]", "[]")] {
        assert!(Setup::parse(&VWAP.replace(from, to)).is_err(), "{to}");
    }
}
