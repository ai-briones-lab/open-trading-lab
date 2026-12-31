//! The loop: a session from its opening to its close, minute by minute.
//!
//! - Some seconds after each full minute: the prices, then every book that is not paused asks its strategy. A book acts when the side it should be on is not the
//!   side it is on or on its way to; it never changes the size of what it holds. A stock whose prices did not come is left as it is, and its strategy sees
//!   the missed minutes at the next one.
//! - After that the minute is written down with what every book is worth, losses are checked, and the books are compared with the broker.
//! - Every two seconds: commands, and what became of the orders.
//! - Two minutes before the close everything is sold, and again each minute as long as something is left.
use crate::bars::{Market, Prices};
use crate::calls::call;
use crate::commands::{self, Command};
use crate::desk::Desk;
use crate::fact::{Fact, Orders};
use crate::gateway::{Gateway, MarketHours};
use crate::names::{BookId, Held, Ticker};
use crate::record::Record;
use crate::setup::{BookSetup, Setup, Which};
use crate::Res;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;
use tl_engine::calendar::{Session, OPEN};
use tl_engine::types::{Ts, MINUTE, SEC};
use tl_engine::units::Price;

/// The bars of a minute are there so long after it.
const BARS_READY: Ts = 4 * SEC;
const SELL_BEFORE: Ts = 2 * MINUTE;
const PASS: Duration = Duration::from_secs(2);
const ASLEEP: Duration = Duration::from_secs(10);
/// The hours of the market are asked for again after this long.
const HOURS_OLD: Ts = 15 * MINUTE;
/// A stock without a trade for so long has no price to act on.
const PRICE_OLD: Ts = 15 * MINUTE;

pub struct Trader<'a> {
    setup: Setup,
    rec: Record,
    desk: Desk,
    prices: Prices,
    gw: &'a dyn Gateway,
    market: &'a dyn Market,
    commands: PathBuf,
    /// And when it was asked for.
    hours: Option<(MarketHours, Ts)>,
    /// The last full minute that was dealt with, and up to where each book has seen each stock.
    minute: Ts,
    seen: BTreeMap<(BookId, Ticker), Ts>,
    /// The minute of the last sale before the close.
    sold: Ts,
    looked_after_close: bool,
}

impl<'a> Trader<'a> {
    /// Refuses an account that is not the one of the setup, and a record that does not fit it.
    pub fn start(setup: Setup, mut rec: Record, gw: &'a dyn Gateway, market: &'a dyn Market, commands: PathBuf, now: Ts) -> Res<Trader<'a>> {
        let account = gw.account()?;
        let kind = match &setup.account {
            Which::Paper {} => "paper",
            Which::Real { number } if *number == account.number => "real",
            Which::Real { number } => return Err(format!("the setup is for account {number}, the keys open another one")),
        };
        if setup.to_broker() && !account.may_trade {
            return Err("the broker takes no orders from this account now".into());
        }
        rec.add(now, Fact::Started { program: env!("CARGO_PKG_VERSION").into(), account: format!("{kind} {}", account.number) })?;
        for (id, b) in &setup.books {
            match rec.state().books.get(id).map(|x| x.orders) {
                None => rec.add(now, Fact::Opened { book: id.clone(), money: b.dollars, orders: b.orders })?,
                Some(o) if o != b.orders => return Err(format!("book {id} began as {o:?}: another way for its orders needs a new book")),
                Some(_) => {}
            }
        }
        if let Some((id, _)) = rec.state().books.iter().find(|(id, b)| !b.holds.is_empty() && !setup.books.contains_key(id)) {
            return Err(format!("book {id} holds something and is not in the setup any more"));
        }
        let desk = Desk::new(setup.books.iter().map(|(id, b)| (id.clone(), b.limits)).collect());
        let prices = Prices::new(setup.prices, setup.tickers());
        let minute = rec.state().minute.unwrap_or(Ts::MIN);
        Ok(Trader { setup, rec, desk, prices, gw, market, commands, hours: None, minute, seen: BTreeMap::new(), sold: Ts::MIN, looked_after_close: true })
    }

    pub fn record(&self) -> &Record {
        &self.rec
    }

    /// One pass; says how long to wait before the next one. An error ends the program: the record could not be written.
    pub fn pass(&mut self, now: Ts) -> Res<Duration> {
        let hours = self.hours_at(now)?;
        let open = hours.filter(|h| h.open && now < h.closes);
        self.obey(now, open.is_some())?;
        let Some(h) = open else {
            self.after_close(now)?;
            return Ok(ASLEEP);
        };
        self.looked_after_close = false;
        let minute = now - now.rem_euclid(MINUTE);
        let new = minute > self.minute && now - minute >= BARS_READY;
        let selling = now >= h.closes - SELL_BEFORE;
        if new {
            self.minute = minute;
            for (ticker, e) in self.prices.update(self.market, minute) {
                self.desk.told(&mut self.rec, now, &format!("prices of {ticker}"), Some(e))?;
            }
            if !selling {
                self.ask_strategies(now, minute)?;
            }
            self.end_of_minute(now, minute)?;
        }
        self.desk.poll(&mut self.rec, self.gw, now, false)?;
        if selling && self.sold != minute {
            self.sold = minute; // once a minute: a sale that is refused is not sent every two seconds
            self.sell_everything(now)?;
        }
        Ok(PASS)
    }

    fn hours_at(&mut self, now: Ts) -> Res<Option<MarketHours>> {
        let known = self.hours.filter(|(h, asked)| if h.open { now < h.closes } else { now < h.opens && now - asked < HOURS_OLD });
        if known.is_none() {
            let hours = self.gw.hours();
            self.desk.told(&mut self.rec, now, "asking for the hours of the market", hours.as_ref().err().cloned())?;
            self.hours = hours.ok().map(|h| (h, now));
        }
        Ok(self.hours.map(|(h, _)| h))
    }

    fn ask_strategies(&mut self, now: Ts, minute: Ts) -> Res<()> {
        let Some(&today) = self.prices.sessions().last() else { return Ok(()) };
        let mut latest = self.rec.state().prices.clone();
        latest.extend(self.setup.tickers().iter().filter_map(|t| Some((Ticker(t.clone()), self.prices.last(t)?))));
        let all: Vec<(BookId, BookSetup)> = self.setup.books.iter().map(|(id, b)| (id.clone(), b.clone())).collect();
        for (book, b) in all {
            for t in &b.tickers {
                self.ask(now, minute, today, &book, &b, t, &latest)?;
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn ask(&mut self, now: Ts, minute: Ts, today: Session, book: &BookId, b: &BookSetup, t: &Ticker, latest: &BTreeMap<Ticker, Price>) -> Res<()> {
        let key = (book.clone(), t.clone());
        let events = self.prices.events(&t.0);
        let last_bar = events.iter().rev().find(|e| matches!(e, tl_engine::types::Event::Bar(_))).map(|e| e.ts());
        let opened = today.day.at(OPEN);
        if last_bar.is_none_or(|ts| ts < opened.max(minute - PRICE_OLD)) || self.prices.asked(&t.0) != Some(minute) {
            let quiet = minute - opened > PRICE_OLD;
            return self.desk.told(&mut self.rec, now, &format!("prices of {t}"), quiet.then(|| "none in the last minutes; its books stay as they are".into()));
        }
        self.desk.told(&mut self.rec, now, &format!("prices of {t}"), None)?;
        let seen = self.seen.get(&key).copied().or(self.rec.state().minute).unwrap_or(opened).max(opened);
        let paused = self.rec.state().books[book].paused.is_some();
        let meant = self.desk.meant(self.rec.state(), book, t);
        let wants = if paused || seen >= minute { None } else { call(&b.strategy, self.prices.sessions(), events, seen, minute, meant)? };
        self.seen.insert(key, minute);
        let Some(c) = wants else { return Ok(()) };
        let worth = self.rec.state().books[book].worth(latest).part(1.0 / b.tickers.len() as f64);
        let target = Held(c.side * worth.buys(c.price).count() as i64);
        if target.side() == meant.side() {
            return Ok(()); // not even one share
        }
        self.rec.add(now, Fact::Decided { book: book.clone(), ticker: t.clone(), seen: minute, price: c.price, target })?;
        self.desk.want(&mut self.rec, self.gw, now, book, t, target, c.price)
    }

    fn end_of_minute(&mut self, now: Ts, minute: Ts) -> Res<()> {
        let prices: BTreeMap<Ticker, Price> = self.setup.tickers().iter().filter_map(|t| Some((Ticker(t.clone()), self.prices.last(t)?))).collect();
        let account = self.gw.account();
        self.desk.told(&mut self.rec, now, "asking for the account", account.as_ref().err().cloned())?;
        let mut known = self.rec.state().prices.clone();
        known.extend(prices.clone());
        let worth = self.rec.state().books.iter().map(|(id, b)| (id.clone(), b.worth(&known).dollars())).collect();
        let prices = prices.into_iter().map(|(t, p)| (t, p.dollars())).collect();
        self.rec.add(now, Fact::Minute { minute, worth, prices, account: account.ok().map(|a| a.said) })?;
        self.desk.check_losses(&mut self.rec, self.gw, now)?;
        if self.setup.to_broker() {
            let said = self.gw.positions();
            self.desk.told(&mut self.rec, now, "asking for what is held", said.as_ref().err().cloned())?;
            if let Ok(said) = said {
                self.desk.compare(&mut self.rec, now, &said)?;
            }
        }
        Ok(())
    }

    fn sell_everything(&mut self, now: Ts) -> Res<()> {
        for book in self.setup.books.keys().cloned().collect::<Vec<_>>() {
            self.desk.sell_out(&mut self.rec, self.gw, now, &book)?;
        }
        Ok(())
    }

    fn after_close(&mut self, now: Ts) -> Res<()> {
        self.desk.forget();
        self.desk.poll(&mut self.rec, self.gw, now, true)?;
        let open = self.rec.state().open_orders().any(|o| self.rec.state().books[&o.new.book].orders == Orders::Broker);
        if self.looked_after_close || open {
            return Ok(());
        }
        self.looked_after_close = true;
        let left: Vec<(BookId, String)> =
            self.rec.state().books.iter().flat_map(|(id, b)| b.holds.iter().map(|(t, p)| (id.clone(), format!("{} {t} held after the close", p.held.0)))).collect();
        for (book, what) in left {
            self.rec.alert(now, Some(&book), what)?;
        }
        Ok(())
    }

    fn obey(&mut self, now: Ts, open: bool) -> Res<()> {
        for (file, c) in commands::waiting(&self.commands)? {
            if !self.rec.state().commands.contains(&file) {
                let what = c.as_ref().map_or_else(|_| "not readable".into(), |c| format!("{c:?}"));
                let r = match c {
                    Ok(c) => self.carry_out(now, open, &c)?,
                    Err(e) => Err(e),
                };
                self.rec.add(now, Fact::Command { file: file.clone(), what, error: r.err() })?;
            }
            commands::done(&self.commands, &file)?;
        }
        Ok(())
    }

    /// The inner error: it cannot be done.
    fn carry_out(&mut self, now: Ts, open: bool, c: &Command) -> Res<Res<()>> {
        let (Command::Pause(which) | Command::Resume(which) | Command::Sell(which)) = c;
        let books: Vec<BookId> = match which {
            Some(b) if self.setup.books.contains_key(b) => vec![b.clone()],
            Some(b) => return Ok(Err(format!("no book {b}"))),
            None => self.setup.books.keys().cloned().collect(),
        };
        for book in books {
            match c {
                Command::Resume(_) => self.rec.add(now, Fact::Resumed { book })?,
                Command::Pause(_) => self.rec.add(now, Fact::Paused { book, why: "by hand".into() })?,
                Command::Sell(_) => {
                    self.rec.add(now, Fact::Paused { book: book.clone(), why: "sold out by hand".into() })?;
                    if open {
                        self.desk.sell_out(&mut self.rec, self.gw, now, &book)?;
                    }
                }
            }
        }
        Ok(if open || !matches!(c, Command::Sell(_)) { Ok(()) } else { Err("paused; the market is closed, so nothing can be sold now".into()) })
    }
}
