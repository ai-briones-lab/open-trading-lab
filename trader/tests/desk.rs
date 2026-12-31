//! Orders, fills and books, each test one situation at the broker.
mod world;
use std::collections::BTreeMap;
use tl_engine::types::{Ts, MINUTE, SEC};
use tl_engine::units::Usd;
use tl_trader::desk::Desk;
use tl_trader::fact::{End, Fact, Orders};
use tl_trader::names::{BookId, Held, Ticker};
use tl_trader::record::{read, Record};
use tl_trader::risk::Limits;
use world::{price, Broker, Folder, Mood};

struct Desked {
    _folder: Folder,
    rec: Record,
    desk: Desk,
    gw: Broker,
    now: Ts,
}

const SPY: &str = "SPY";

fn desk(name: &str, orders: Orders, books: &[&str]) -> Desked {
    let folder = Folder::new(name);
    let mut rec = Record::open(&folder.record()).unwrap();
    let now = tl_trader::times::moment("2026-12-08T15:00:00Z").unwrap();
    for b in books {
        rec.add(now, Fact::Opened { book: (*b).into(), money: Usd::new(10_000.0), orders }).unwrap();
    }
    let gw = Broker::new();
    gw.quote(SPY, 99.95, 100.05);
    Desked { _folder: folder, rec, desk: Desk::new(BTreeMap::new()), gw, now }
}

impl Desked {
    fn want(&mut self, book: &str, target: i64) {
        self.now += SEC;
        self.gw.now.set(self.now);
        self.desk.want(&mut self.rec, &self.gw, self.now, &book.into(), &SPY.into(), Held(target), price(100.0)).unwrap();
    }
    fn poll(&mut self) {
        self.now += 2 * SEC;
        self.gw.now.set(self.now);
        self.desk.poll(&mut self.rec, &self.gw, self.now, false).unwrap();
    }
    fn held(&self, book: &str) -> i64 {
        self.rec.state().books[&BookId::from(book)].held(&Ticker::from(SPY)).0
    }
    fn money(&self, book: &str) -> f64 {
        self.rec.state().books[&BookId::from(book)].money.dollars()
    }
    fn alerts(&self) -> String {
        self.rec.state().alerts.iter().map(|(_, _, x)| x.as_str()).collect::<Vec<_>>().join("\n")
    }
    fn ends(&self) -> Vec<Option<End>> {
        let mut all: Vec<_> = self.rec.state().orders.values().collect();
        all.sort_by_key(|o| o.made);
        all.iter().map(|o| o.end).collect()
    }
    fn sent(&self) -> Vec<i64> {
        self.gw.sent().iter().map(|x| x.1).collect()
    }
}

#[test]
fn a_shadow_book_is_filled_at_the_quote_and_sends_nothing() {
    let mut d = desk("shadow", Orders::Shadow, &["aa"]);
    d.want("aa", 50);
    assert_eq!((d.held("aa"), d.money("aa")), (50, 10_000.0 - 50.0 * 100.05));
    d.want("aa", -20);
    assert_eq!((d.held("aa"), d.sent().len()), (-20, 0));
    // an empty book of the exchange: the last trade
    d.gw.quote(SPY, 90.0, 110.0);
    d.want("aa", 0);
    assert_eq!(d.rec.state().books[&"aa".into()].trips.iter().map(|t| t.gain().unwrap().dollars()).collect::<Vec<_>>(), [-5.0, -1.0]);
}

#[test]
fn an_order_is_filled_in_parts_and_never_sent_twice() {
    let mut d = desk("parts", Orders::Broker, &["aa"]);
    d.gw.mood.set(Mood::Rests);
    d.want("aa", 50);
    d.want("aa", 50);
    d.poll();
    d.gw.fill(0, 20);
    d.poll();
    assert_eq!((d.held("aa"), d.sent()), (20, vec![50]));
    d.gw.fill(0, 30);
    d.poll();
    d.poll();
    assert_eq!((d.held("aa"), d.sent(), d.ends()), (50, vec![50], vec![Some(End::Filled)]));
}

#[test]
fn an_order_is_open_until_its_fills_are_booked() {
    let mut d = desk("late", Orders::Broker, &["aa"]);
    d.gw.fills_late.set(true);
    d.want("aa", 50);
    for _ in 0..40 {
        d.poll();
    }
    assert_eq!((d.held("aa"), d.sent(), d.ends()), (0, vec![50], vec![None]));
    assert!(d.alerts().contains("50 shares filled at the broker, 0 in the list"), "{}", d.alerts());
    d.gw.fills_late.set(false);
    d.poll();
    assert_eq!((d.held("aa"), d.ends()), (50, vec![Some(End::Filled)]));
}

#[test]
fn from_long_to_short_goes_in_two_orders() {
    let mut d = desk("flip", Orders::Broker, &["aa"]);
    d.want("aa", 50);
    d.poll();
    d.gw.mood.set(Mood::Rests);
    d.want("aa", -50);
    d.poll();
    assert_eq!(d.sent(), [50, -50]);
    d.gw.fill(1, 50);
    d.poll();
    d.poll();
    assert_eq!(d.sent(), [50, -50, -50]);
    d.gw.fill(2, 50);
    d.poll();
    assert_eq!(d.held("aa"), -50);
}

#[test]
fn an_open_order_on_the_other_side_is_cancelled_first() {
    let mut d = desk("cancel", Orders::Broker, &["aa"]);
    d.gw.mood.set(Mood::Rests);
    d.want("aa", 50);
    d.gw.fill(0, 10);
    d.want("aa", 0);
    assert_eq!(d.sent(), [50]);
    d.poll();
    assert_eq!((d.held("aa"), d.sent(), d.ends()), (10, vec![50, -10], vec![Some(End::Cancelled), None]));
    d.gw.fill(1, 10);
    d.poll();
    assert_eq!(d.held("aa"), 0);
}

#[test]
fn two_books_never_trade_with_each_other() {
    let mut d = desk("wash", Orders::Broker, &["aa", "bb"]);
    d.gw.mood.set(Mood::Rests);
    d.want("aa", 50);
    d.want("bb", -30);
    assert_eq!(d.sent(), [50]);
    d.gw.fill(0, 50);
    d.poll();
    d.poll();
    assert_eq!(d.sent(), [50, -30]);
    d.gw.fill(1, 30);
    d.poll();
    assert_eq!((d.held("aa"), d.held("bb")), (50, -30));
}

#[test]
fn a_refused_order_is_told_and_not_repeated() {
    let mut d = desk("refused", Orders::Broker, &["aa"]);
    d.gw.mood.set(Mood::Refuses);
    d.want("aa", 50);
    d.gw.mood.set(Mood::Fills);
    d.poll();
    assert_eq!((d.held("aa"), d.sent().len(), d.ends()), (0, 0, vec![Some(End::Rejected)]));
    assert!(d.alerts().contains("refused by the broker: buy 50 SPY: 403: no"));
}

#[test]
fn an_order_whose_answer_was_lost_is_found_and_not_sent_again() {
    let mut d = desk("mute", Orders::Broker, &["aa"]);
    d.gw.mood.set(Mood::Mute);
    d.want("aa", 50);
    d.want("aa", 50);
    assert_eq!(d.held("aa"), 0);
    d.poll();
    assert_eq!((d.held("aa"), d.sent(), d.ends()), (50, vec![50], vec![Some(End::Filled)]));
}

#[test]
fn an_order_that_never_arrived_is_given_up_after_two_minutes_and_then_sent_anew() {
    let mut d = desk("lost", Orders::Broker, &["aa"]);
    d.gw.mood.set(Mood::Loses);
    d.want("aa", 50);
    d.gw.mood.set(Mood::Fills);
    d.poll();
    assert_eq!(d.sent().len(), 0, "it may still arrive");
    d.now += 3 * MINUTE;
    d.poll();
    d.poll();
    assert_eq!((d.held("aa"), d.sent(), d.ends()), (50, vec![50], vec![Some(End::NeverArrived), Some(End::Filled)]));
}

#[test]
fn an_order_ended_by_somebody_else_is_not_sent_again() {
    let mut d = desk("byhand", Orders::Broker, &["aa"]);
    d.gw.mood.set(Mood::Rests);
    d.want("aa", 50);
    d.gw.orders.borrow_mut()[0].end = Some(End::Cancelled);
    d.poll();
    d.poll();
    assert_eq!(d.sent(), [50]);
    assert!(d.alerts().contains("ended without all its shares"));
}

#[test]
fn trouble_is_told_once_and_when_it_is_over() {
    let mut d = desk("trouble", Orders::Broker, &["aa"]);
    d.gw.mood.set(Mood::Rests);
    d.want("aa", 50);
    d.gw.down.set(true);
    for _ in 0..5 {
        d.poll();
    }
    d.gw.down.set(false);
    d.poll();
    assert_eq!(d.alerts(), "asking for orders: no connection\nasking for orders: works again");
}

#[test]
fn a_restart_goes_on_with_what_is_on_file() {
    let folder = Folder::new("restart");
    let mut d = desk("restart-first", Orders::Broker, &["aa"]);
    d.gw.mood.set(Mood::Rests);
    d.want("aa", 50);
    d.gw.fill(0, 20);
    d.poll();
    d.gw.fill(0, 30);
    // the end of the program, in the middle of a line
    let mut text = std::fs::read(d._folder.record()).unwrap();
    text.extend_from_slice(b"{\"at\":\"2026-12-0");
    std::fs::write(folder.record(), text).unwrap();
    d.rec = Record::open(&folder.record()).unwrap();
    d.desk = Desk::default();
    d.poll();
    assert_eq!((d.held("aa"), d.sent(), d.ends()), (50, vec![50], vec![Some(End::Filled)]));
    d.want("aa", 0);
    assert!(d.rec.state().orders.keys().any(|id| id.0 == "aa-20261208-2"), "ids go on");
    assert_eq!(read(&folder.record()).unwrap().books[&"aa".into()].held(&SPY.into()), Held(50));
}

#[test]
fn a_damaged_record_and_a_second_trader_are_refused() {
    let d = desk("damaged", Orders::Broker, &["aa"]);
    let path = d._folder.record();
    assert!(Record::open(&path).err().unwrap().contains("another trader"));
    drop(d.rec);
    let text = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, format!("nonsense\n{text}")).unwrap();
    assert!(Record::open(&path).err().unwrap().contains("line 1"));
}

#[test]
fn the_limits_refuse_what_opens_and_let_pass_what_closes() {
    let mut d = desk("limits", Orders::Broker, &["aa"]);
    d.desk = Desk::new([("aa".into(), Limits { orders_a_day: 2, ..Limits::default() })].into());
    d.want("aa", 150);
    assert_eq!(d.sent().len(), 0, "$15,000 with $10,000");
    d.want("aa", 100);
    d.poll();
    let now = d.now;
    d.rec.add(now, Fact::Paused { book: "aa".into(), why: "by hand".into() }).unwrap();
    d.want("aa", 0);
    d.poll();
    assert_eq!((d.held("aa"), d.sent()), (0, vec![100, -100]));
    d.want("aa", 10);
    d.rec.add(now, Fact::Resumed { book: "aa".into() }).unwrap();
    d.want("aa", 10);
    assert_eq!(d.sent(), [100, -100], "paused, then too many orders");
}

fn minute(d: &mut Desked, at: Ts, p: f64) {
    d.gw.now.set(at);
    let t: Ticker = SPY.into();
    let worth = d.rec.state().books.iter().map(|(id, b)| (id.clone(), b.worth(&[(t.clone(), price(p))].into()).dollars())).collect();
    d.rec.add(at, Fact::Minute { minute: at, worth, prices: [(t, p)].into(), account: None }).unwrap();
    d.desk.check_losses(&mut d.rec, &d.gw, at).unwrap();
}

#[test]
fn a_loss_of_the_day_sells_out_and_pauses_and_a_loss_of_yesterday_does_not() {
    let mut d = desk("loss", Orders::Broker, &["aa"]);
    d.want("aa", 99);
    d.poll();
    d.now += MINUTE;
    let now = d.now;
    minute(&mut d, now, 97.5);
    assert_eq!(d.held("aa"), 99, "2.5%");
    let day = 1440 * MINUTE;
    minute(&mut d, now + day, 95.5);
    assert_eq!(d.sent(), [99], "2.1% since the day before");
    d.gw.mood.set(Mood::Refuses);
    minute(&mut d, now + day + MINUTE, 94.0);
    assert!(d.rec.state().books[&"aa".into()].paused.is_some());
    d.gw.mood.set(Mood::Fills);
    d.now = now + day + 2 * MINUTE;
    let at = d.now;
    minute(&mut d, at, 94.0);
    d.poll();
    assert_eq!((d.held("aa"), d.sent()), (0, vec![99, -99]), "the refused sale was tried again");
}

#[test]
fn where_the_broker_holds_something_else_nothing_is_opened() {
    let mut d = desk("differs", Orders::Broker, &["aa"]);
    d.want("aa", 10);
    d.poll();
    let compare = |d: &mut Desked, held: f64| {
        let now = d.now;
        d.desk.compare(&mut d.rec, now, &[(SPY.into(), held)].into()).unwrap();
    };
    compare(&mut d, 3.0);
    assert_eq!(d.alerts(), "", "once can be a fill on its way");
    compare(&mut d, 3.0);
    compare(&mut d, 3.0);
    assert_eq!(d.alerts().lines().count(), 1);
    d.want("aa", 20);
    assert_eq!(d.sent(), [10]);
    compare(&mut d, 10.0);
    d.want("aa", 20);
    assert_eq!(d.sent(), [10, 10]);
}

/// Books whose sums were checked by hand.
#[test]
fn round_trips_and_money_add_up_through_zero() {
    let mut d = desk("sums", Orders::Shadow, &["aa"]);
    for (target, bid, ask) in [(10, 99.9, 100.0), (20, 101.9, 102.0), (-15, 104.0, 104.1), (0, 102.9, 103.0)] {
        d.gw.quote(SPY, bid, ask);
        d.want("aa", target);
    }
    let b = &d.rec.state().books[&"aa".into()];
    assert_eq!(b.trips.iter().map(|t| t.gain().unwrap().dollars()).collect::<Vec<_>>(), [20.0 * 3.0, 15.0]);
    assert_eq!((b.money.dollars(), b.holds.len()), (10_075.0, 0));
}
