//! What the facts add up to: money, shares, orders and round trips of each book.
//!
//! - The money of a book is what it began with, plus its sales, less its purchases. Fees that the broker takes later are not in it.
//! - Shares are held at what they cost on average. A fill through zero closes one round trip and opens the next.
//! - A fill counts once, by the broker's name for it.
use crate::fact::{End, Entry, Fact, NewOrder, Orders, Said};
use crate::names::{BookId, Held, OrderId, Ticker};
use crate::Res;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use tl_engine::calendar::{Day, NyClock};
use tl_engine::types::{Side, Ts};
use tl_engine::units::{Price, Shares, Usd};

/// So many alerts are kept in memory; all are on file.
const ALERTS: usize = 100;

#[derive(Default)]
pub struct State {
    pub books: BTreeMap<BookId, Book>,
    pub orders: BTreeMap<OrderId, Order>,
    /// Last prices of the last minute.
    pub prices: BTreeMap<Ticker, Price>,
    /// All books have acted on the minutes up to this moment.
    pub minute: Option<Ts>,
    pub account: Option<(Ts, Said)>,
    pub alerts: VecDeque<(Ts, Option<BookId>, String)>,
    /// Files of commands that were dealt with.
    pub commands: BTreeSet<String>,
    /// The account of the broker, as it was called at the first start.
    pub on: Option<String>,
    fills: BTreeSet<String>,
    clock: NyClock,
}

pub struct Book {
    pub began_with: Usd,
    pub orders: Orders,
    pub money: Usd,
    pub paused: Option<String>,
    pub holds: BTreeMap<Ticker, Position>,
    pub trips: Vec<Trip>,
    /// Orders of the last day with one, refused ones not.
    sent: Option<(Day, u32)>,
    /// Worth at the last minute, and at the last minute of the days before that one.
    worth: Option<(Day, Usd)>,
    before: Usd,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Position {
    pub held: Held,
    /// Of the shares held, bought or sold short.
    pub cost: Usd,
}

/// From nothing held to nothing held.
#[derive(Clone, Debug, PartialEq)]
pub struct Trip {
    pub ticker: Ticker,
    /// Of the first fill.
    pub side: Side,
    pub began: Ts,
    pub ended: Option<Ts>,
    /// Shares and dollars in, shares and dollars out.
    pub opened: (Shares, Usd),
    pub closed: (Shares, Usd),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Order {
    pub new: NewOrder,
    pub made: Ts,
    /// The broker's name for it, once it has answered.
    pub broker: Option<String>,
    pub cancel_asked: bool,
    pub filled: Shares,
    pub paid: Usd,
    pub end: Option<End>,
}

impl Order {
    pub fn open(&self) -> bool {
        self.end.is_none()
    }
    /// What can still be filled, signed.
    pub fn rest(&self) -> Held {
        Held::of(self.new.side, self.new.shares.less(self.filled).unwrap_or(Shares::ZERO))
    }
}

impl Position {
    /// Average a share.
    pub fn price(&self) -> Option<Price> {
        (self.held != Held::NONE).then(|| Price::new(self.cost.dollars() / self.held.shares().count() as f64)).flatten()
    }
}

impl Trip {
    /// Before fees; `None` while something is held.
    pub fn gain(&self) -> Option<Usd> {
        self.ended?;
        Some(match self.side {
            Side::Buy => self.closed.1 - self.opened.1,
            Side::Sell => self.opened.1 - self.closed.1,
        })
    }
}

impl Book {
    pub fn held(&self, t: &Ticker) -> Held {
        self.holds.get(t).map_or(Held::NONE, |p| p.held)
    }

    /// Its money and shares, at the last prices known, or at cost.
    pub fn worth(&self, prices: &BTreeMap<Ticker, Price>) -> Usd {
        self.money + self.holds.iter().map(|(t, p)| prices.get(t).copied().or(p.price()).map_or(Usd::ZERO, |x| p.held.worth(x))).sum()
    }

    /// At the end of the last day before this one on which it was looked at.
    pub fn worth_before(&self, today: Day) -> Usd {
        match self.worth {
            Some((day, usd)) if day < today => usd,
            Some(_) | None => self.before,
        }
    }

    pub fn orders_on(&self, day: Day) -> u32 {
        self.sent.filter(|(d, _)| *d == day).map_or(0, |(_, n)| n)
    }

    fn fill(&mut self, o: &NewOrder, shares: Shares, price: Price, at: Ts) {
        let usd = shares.at(price);
        self.money += if o.side == Side::Buy { -usd } else { usd };
        let p = self.holds.entry(o.ticker.clone()).or_default();
        let (was, change) = (p.held, Held::of(o.side, shares));
        p.held = was.plus(change);
        let closes = if was.side() == -change.side() { shares.min(was.shares()) } else { Shares::ZERO };
        let opens = shares.less(closes).unwrap_or(Shares::ZERO);
        if closes > Shares::ZERO {
            // the last shares take all that is left of the cost
            p.cost = if p.held.side() == was.side() { p.cost - p.cost.part(closes.count() as f64 / was.shares().count() as f64) } else { Usd::ZERO };
            if let Some(t) = self.trips.iter_mut().rev().find(|t| t.ticker == o.ticker && t.ended.is_none()) {
                t.closed = (t.closed.0 + closes, t.closed.1 + closes.at(price));
                t.ended = (closes == was.shares()).then_some(at);
            }
        }
        if opens > Shares::ZERO {
            p.cost += opens.at(price);
            let more = |x: &mut (Shares, Usd)| *x = (x.0 + opens, x.1 + opens.at(price));
            match self.trips.iter_mut().rev().find(|t| t.ticker == o.ticker && t.ended.is_none()) {
                Some(t) => more(&mut t.opened),
                None => self.trips.push(Trip {
                    ticker: o.ticker.clone(), side: o.side, began: at, ended: None, opened: (opens, opens.at(price)), closed: (Shares::ZERO, Usd::ZERO),
                }),
            }
        }
        if p.held == Held::NONE {
            self.holds.remove(&o.ticker);
        }
    }
}

impl State {
    pub fn day(&mut self, at: Ts) -> Day {
        self.clock.split(at).0
    }

    /// Orders that are not over, the oldest first.
    pub fn open_orders(&self) -> impl Iterator<Item = &Order> {
        let mut open: Vec<&Order> = self.orders.values().filter(|o| o.open()).collect();
        open.sort_by_key(|o| o.made);
        open.into_iter()
    }

    /// Whether a fill of this name was booked.
    pub fn booked(&self, exec: &str) -> bool {
        self.fills.contains(exec)
    }

    /// The next free name for an order of a book.
    pub fn next_order(&self, book: &BookId, day: Day) -> OrderId {
        let (y, m, d) = day.ymd();
        let first = format!("{book}-{y:04}{m:02}{d:02}-");
        let last = self.orders.keys().filter_map(|id| id.0.strip_prefix(&first)?.parse::<u32>().ok()).max();
        OrderId(format!("{first}{}", last.unwrap_or(0) + 1))
    }

    /// Shares of all books whose orders go to the broker.
    pub fn at_broker(&self) -> BTreeMap<Ticker, Held> {
        let mut out: BTreeMap<Ticker, Held> = BTreeMap::new();
        for b in self.books.values().filter(|b| b.orders == Orders::Broker) {
            for (t, p) in &b.holds {
                let sum = out.entry(t.clone()).or_default();
                *sum = sum.plus(p.held);
            }
        }
        out
    }

    fn book(&mut self, id: &BookId) -> Res<&mut Book> {
        self.books.get_mut(id).ok_or_else(|| format!("no book {id}"))
    }
    fn order(&mut self, id: &OrderId) -> Res<&mut Order> {
        self.orders.get_mut(id).ok_or_else(|| format!("no order {id}"))
    }

    /// The only way in which the state changes. Refuses what cannot be, and then has changed nothing.
    pub fn apply(&mut self, e: &Entry) -> Res<()> {
        match &e.fact {
            Fact::Started { account, .. } => match &self.on {
                Some(on) if on != account => return Err(format!("this record belongs to account {on}, not to {account}")),
                Some(_) => {}
                None => self.on = Some(account.clone()),
            },
            Fact::Opened { book, money, orders } => {
                if self.books.contains_key(book) {
                    return Err(format!("book {book} is there already"));
                }
                let new = Book {
                    began_with: *money, orders: *orders, money: *money, paused: None, holds: BTreeMap::new(), trips: Vec::new(), sent: None, worth: None, before: *money,
                };
                self.books.insert(book.clone(), new);
            }
            Fact::Decided { book, .. } | Fact::Refused { book, .. } => {
                self.book(book)?;
            }
            Fact::Order(new) => {
                if self.orders.contains_key(&new.id) {
                    return Err(format!("order {} is there already", new.id));
                }
                let day = self.day(e.at);
                let b = self.book(&new.book)?;
                b.sent = Some((day, b.orders_on(day) + 1));
                let order = Order { new: new.clone(), made: e.at, broker: None, cancel_asked: false, filled: Shares::ZERO, paid: Usd::ZERO, end: None };
                self.orders.insert(new.id.clone(), order);
            }
            Fact::Arrived { order, broker } => self.order(order)?.broker = Some(broker.clone()),
            Fact::Unanswered { order, .. } => {
                self.order(order)?;
            }
            Fact::CancelAsked { order } => self.order(order)?.cancel_asked = true,
            Fact::Fill { order, exec, shares, price, traded } => {
                if self.fills.contains(exec) {
                    return Err(format!("fill {exec} is booked already"));
                }
                let o = self.order(order)?;
                (o.filled, o.paid) = (o.filled + *shares, o.paid + shares.at(*price));
                let new = o.new.clone();
                self.book(&new.book)?.fill(&new, *shares, *price, *traded);
                self.fills.insert(exec.clone());
            }
            Fact::Ended { order, end, .. } => self.order(order)?.end = Some(*end),
            Fact::Paused { book, why } => self.book(book)?.paused = Some(why.clone()),
            Fact::Resumed { book } => self.book(book)?.paused = None,
            Fact::Command { file, .. } => {
                self.commands.insert(file.clone());
            }
            Fact::Minute { minute, worth, prices, account } => {
                let day = self.day(*minute);
                for (id, usd) in worth {
                    let b = self.book(id)?;
                    b.before = b.worth_before(day);
                    b.worth = Some((day, Usd::new(*usd)));
                }
                self.minute = Some(*minute);
                self.prices.extend(prices.iter().filter_map(|(t, p)| Some((t.clone(), Price::new(*p)?))));
                self.account = account.map(|a| (*minute, a)).or(self.account);
            }
            Fact::Alert { book, text } => {
                self.alerts.push_back((e.at, book.clone(), text.clone()));
                if self.alerts.len() > ALERTS {
                    self.alerts.pop_front();
                }
            }
        }
        Ok(())
    }
}
