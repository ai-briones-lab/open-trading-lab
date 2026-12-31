//! A made-up broker and market for the tests: it does what it is told, wrongly too.
#![allow(dead_code)] // each test file uses its part
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::path::PathBuf;
use tl_engine::calendar::{Day, Session, CLOSE, OPEN};
use tl_engine::types::{Side, Ts, MINUTE};
use tl_engine::units::{Price, Shares, Usd};
use tl_trader::bars::{Change, Market, Minutes, Source, Traded};
use tl_trader::fact::{End, NewOrder, Said};
use tl_trader::gateway::{Account, Execution, Gateway, Looked, MarketHours, Offer, Sent};
use tl_trader::names::{Held, OrderId, Ticker};
use tl_trader::Res;

pub fn price(x: f64) -> Price {
    Price::new(x).unwrap()
}

/// A folder of its own, gone at the end.
pub struct Folder(pub PathBuf);
impl Folder {
    pub fn new(name: &str) -> Folder {
        let f = std::env::temp_dir().join(format!("tl-trader-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&f);
        std::fs::create_dir_all(&f).unwrap();
        Folder(f)
    }
    pub fn record(&self) -> PathBuf {
        self.0.join("record.jsonl")
    }
}
impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub struct There {
    pub new: NewOrder,
    pub filled: u64,
    pub end: Option<End>,
}

/// How the next orders are answered.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Mood {
    /// At once, whole.
    Fills,
    /// Taken; filled by `fill`.
    Rests,
    Refuses,
    /// Taken, but the answer is lost.
    Mute,
    /// Never arrives, and no answer.
    Loses,
}

pub struct Broker {
    pub now: Cell<Ts>,
    pub mood: Cell<Mood>,
    /// No question gets an answer.
    pub down: Cell<bool>,
    pub hours: Cell<MarketHours>,
    pub orders: RefCell<Vec<There>>,
    pub fills: RefCell<Vec<Execution>>,
    /// Fills are done but not in the list yet.
    pub fills_late: Cell<bool>,
    pub held: RefCell<BTreeMap<Ticker, f64>>,
    pub offers: RefCell<BTreeMap<Ticker, (f64, f64)>>,
    pub cancels: Cell<bool>,
}

impl Broker {
    pub fn new() -> Broker {
        let hours = MarketHours { open: true, opens: Ts::MAX, closes: Ts::MAX };
        Broker {
            now: Cell::new(0), mood: Cell::new(Mood::Fills), down: Cell::new(false), hours: Cell::new(hours), orders: RefCell::default(), fills: RefCell::default(),
            fills_late: Cell::new(false), held: RefCell::default(), offers: RefCell::default(), cancels: Cell::new(true),
        }
    }
    pub fn quote(&self, t: &str, bid: f64, ask: f64) {
        self.offers.borrow_mut().insert(t.into(), (bid, ask));
    }
    /// So many shares of the order sent as number `i`.
    pub fn fill(&self, i: usize, shares: u64) {
        let mut orders = self.orders.borrow_mut();
        let o = &mut orders[i];
        assert!(o.end.is_none() && o.filled + shares <= o.new.shares.count(), "the test fills what cannot be filled");
        o.filled += shares;
        let (bid, ask) = self.offers.borrow()[&o.new.ticker];
        let at = if o.new.side == Side::Buy { ask } else { bid };
        if o.filled == o.new.shares.count() {
            o.end = Some(End::Filled);
        }
        *self.held.borrow_mut().entry(o.new.ticker.clone()).or_default() += Held::of(o.new.side, Shares::new(shares)).0 as f64;
        let n = self.fills.borrow().len();
        let exec = Execution { exec: format!("x{n}"), order: format!("b{i}"), shares: Shares::new(shares), price: price(at), traded: self.now.get() };
        self.fills.borrow_mut().push(exec);
    }
    pub fn sent(&self) -> Vec<(String, i64)> {
        self.orders.borrow().iter().map(|o| (o.new.ticker.0.clone(), Held::of(o.new.side, o.new.shares).0)).collect()
    }
    fn up(&self) -> Res<()> {
        if self.down.get() { Err("no connection".into()) } else { Ok(()) }
    }
}

impl Gateway for Broker {
    fn hours(&self) -> Res<MarketHours> {
        self.up().map(|()| self.hours.get())
    }
    fn account(&self) -> Res<Account> {
        self.up()?;
        Ok(Account { number: "PA1".into(), said: Said { worth: Usd::new(1e5), cash: Usd::new(1e5) }, may_trade: true })
    }
    fn positions(&self) -> Res<BTreeMap<Ticker, f64>> {
        self.up()?;
        Ok(self.held.borrow().iter().filter(|(_, n)| **n != 0.0).map(|(t, n)| (t.clone(), *n)).collect())
    }
    fn send(&self, o: &NewOrder) -> Sent {
        if self.down.get() {
            return Sent::Unknown("no connection".into());
        }
        let mood = self.mood.get();
        if mood == Mood::Refuses {
            return Sent::Refused("403: no".into());
        }
        if mood == Mood::Loses {
            return Sent::Unknown("timeout".into());
        }
        let mut all = self.orders.borrow_mut();
        let i = all.len();
        assert!(all.iter().all(|x| x.new.id != o.id), "the same order id twice");
        let against = all.iter().any(|x| x.end.is_none() && x.new.ticker == o.ticker && x.new.side != o.side);
        if against {
            return Sent::Refused("403: potential wash trade".into());
        }
        let has = self.held.borrow().get(&o.ticker).copied().unwrap_or(0.0);
        let after = has + Held::of(o.side, o.shares).0 as f64;
        if has * after < 0.0 {
            return Sent::Refused("403: an order through zero".into());
        }
        all.push(There { new: o.clone(), filled: 0, end: None });
        drop(all);
        if mood != Mood::Rests {
            self.fill(i, o.shares.count());
        }
        if mood == Mood::Mute { Sent::Unknown("timeout".into()) } else { Sent::There(format!("b{i}")) }
    }
    fn look(&self, id: &OrderId) -> Res<Option<Looked>> {
        self.up()?;
        let all = self.orders.borrow();
        Ok(all.iter().position(|o| o.new.id == *id).map(|i| Looked { broker: format!("b{i}"), filled: Shares::new(all[i].filled), end: all[i].end }))
    }
    fn cancel(&self, broker: &str) -> Res<()> {
        self.up()?;
        let i: usize = broker[1..].parse().unwrap();
        let o = &mut self.orders.borrow_mut()[i];
        if o.end.is_none() && self.cancels.get() {
            o.end = Some(End::Cancelled);
        }
        Ok(())
    }
    fn fills(&self, since: Ts) -> Res<Vec<Execution>> {
        self.up()?;
        Ok(if self.fills_late.get() { Vec::new() } else { self.fills.borrow().iter().filter(|f| f.traded >= since).cloned().collect() })
    }
    fn offer(&self, t: &Ticker) -> Res<Offer> {
        self.up()?;
        let (bid, ask) = *self.offers.borrow().get(t).ok_or("no quote")?;
        Ok(Offer { bid: Price::new(bid), ask: Price::new(ask), last: Price::new((bid + ask) / 2.0) })
    }
}

/// Weekdays from 2026-11-02 on, prices from a function of the day and the minute after the opening.
pub struct Made<F> {
    pub price: F,
    pub down: Cell<bool>,
}

impl<F: Fn(Day, i64) -> f64> Market for Made<F> {
    fn sessions(&self, from: Day, to: Day) -> Res<Vec<Session>> {
        // 1970-01-01 was a Thursday
        Ok((from.0..=to.0).filter(|d| (d + 3).rem_euclid(7) < 5).map(|d| Session { day: Day(d), close: CLOSE }).collect())
    }
    fn minutes(&self, _: &str, from: Ts, to: Ts, _: Source) -> Res<Minutes> {
        if self.down.get() {
            return Err("no connection".into());
        }
        let mut out = Minutes::new();
        let mut clock = tl_engine::calendar::NyClock::default();
        for t in (from..to).step_by(MINUTE as usize) {
            let (day, minute) = clock.split(t);
            if (OPEN..CLOSE).contains(&minute) && (day.0 + 3).rem_euclid(7) < 5 {
                let p = (self.price)(day, minute - OPEN);
                out.insert(t, Traded { open: p, high: p, low: p, close: p, volume: 100.0, vwap: p });
            }
        }
        Ok(out)
    }
    fn changes(&self, _: &str, _: Day, _: Day) -> Res<Vec<(Day, Change)>> {
        Ok(Vec::new())
    }
}
