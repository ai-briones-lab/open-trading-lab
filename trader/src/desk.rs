//! Brings each book to what its strategy wants, and keeps the record in step with the broker.
//!
//! **Towards a target.** `Desk::want` remembers the target of a book in a stock and tries to reach it at once. What cannot be sent now waits and is tried
//! again by `Desk::poll`; a target is reached when what is held equals it and no order of the book in the stock is open. An order waits
//! - for the end of an open order of the same book on the other side, which is cancelled first;
//! - for an open order of another book on the other side: trading with oneself is forbidden, and the broker refuses it;
//! - from long to short or back, for the first of two orders, the one that ends at nothing held: brokers take no order through zero for the account.
//!
//! **What an order became** is asked by our own name for it. A fill is booked from the broker's list of fills, once each. An order that has ended counts as
//! open until all its fills are booked, so the same shares are never ordered twice. An order without an answer counts as open too, until the broker is found to
//! have it or, after two minutes, says that it does not.
//!
//! An `Err` from here means that the record cannot be written, and the program has to stop. Trouble with the broker is told once and tried again.
use crate::fact::{End, Fact, NewOrder, Orders};
use crate::gateway::{Execution, Gateway, Looked, Offer, Sent};
use crate::names::{plain, BookId, Held, OrderId, Ticker};
use crate::record::Record;
use crate::risk::{self, Limits, No, Now};
use crate::state::{Order, State};
use crate::Res;
use std::collections::{BTreeMap, BTreeSet};
use tl_engine::types::{Side, Ts, MINUTE, SEC};
use tl_engine::units::{Price, Usd};

/// An order that the broker does not know after this long never arrived.
const NOT_THERE: Ts = 120 * SEC;
/// So long the fills of an ended order may be missing before somebody is told.
const FILLS_LATE: Ts = 60 * SEC;
/// A quote wider than this part of the price fills no order of a shadow book: it is old, or from an exchange that has none.
const WIDEST: f64 = 0.005;
/// Fills are asked for from this long before the order: clocks differ.
const EARLIER: Ts = 5 * MINUTE;
/// So many comparisons in a row have to differ: a fill can be on its way between two questions.
const DIFFERS: u32 = 2;

struct Wish {
    target: Held,
    price: Price,
}

#[derive(Default)]
pub struct Desk {
    limits: BTreeMap<BookId, Limits>,
    wishes: BTreeMap<(BookId, Ticker), Wish>,
    /// What does not work at the moment and was told.
    trouble: BTreeSet<String>,
    /// Shares at the broker beyond ours, and how many times in a row.
    differs: BTreeMap<Ticker, (f64, u32)>,
}

impl Desk {
    pub fn new(limits: BTreeMap<BookId, Limits>) -> Desk {
        Desk { limits, ..Desk::default() }
    }

    /// What the book will hold in the stock when all is done.
    pub fn meant(&self, state: &State, book: &BookId, t: &Ticker) -> Held {
        match self.wishes.get(&(book.clone(), t.clone())) {
            Some(w) => w.target,
            None => held(state, book, t).plus(on_its_way(state, book, t)),
        }
    }

    /// Targets that are not reached yet are given up; open orders stay.
    pub fn forget(&mut self) {
        self.wishes.clear();
    }

    pub fn want(&mut self, rec: &mut Record, gw: &dyn Gateway, now: Ts, book: &BookId, t: &Ticker, target: Held, price: Price) -> Res<()> {
        self.wishes.insert((book.clone(), t.clone()), Wish { target, price });
        self.reach(rec, gw, now, book, t)
    }

    /// Tells about trouble when it begins and when it is over.
    pub fn told(&mut self, rec: &mut Record, now: Ts, what: &str, error: Option<String>) -> Res<()> {
        match error {
            Some(e) if self.trouble.insert(what.into()) => rec.alert(now, None, format!("{what}: {e}")),
            None if self.trouble.remove(what) => rec.alert(now, None, format!("{what}: works again")),
            Some(_) | None => Ok(()),
        }
    }

    fn reach(&mut self, rec: &mut Record, gw: &dyn Gateway, now: Ts, book: &BookId, t: &Ticker) -> Res<()> {
        let key = (book.clone(), t.clone());
        let Some(&Wish { target, price }) = self.wishes.get(&key) else { return Ok(()) };
        let (has, coming) = (held(rec.state(), book, t), on_its_way(rec.state(), book, t));
        let change = target.less(has).less(coming);
        let Some((side, _)) = change.order() else {
            if !rec.state().open_orders().any(|o| (&o.new.book, &o.new.ticker) == (book, t)) {
                self.wishes.remove(&key);
            }
            return Ok(());
        };
        let to_broker = rec.state().books.get(book).ok_or_else(|| format!("no book {book}"))?.orders == Orders::Broker;
        let (change, half_way) = if to_broker {
            match self.way(rec, gw, now, book, t, side, change)? {
                Some(x) => x,
                None => return Ok(()),
            }
        } else {
            (change, false)
        };
        let Some((side, shares)) = change.order() else { return Ok(()) };

        let offer = gw.offer(t);
        self.told(rec, now, "quotes", offer.as_ref().err().cloned())?;
        let offer = offer.unwrap_or_default();
        if let Err(no) = self.allowed(rec, now, book, t, has.plus(coming), change, price) {
            rec.add(now, Fact::Refused { book: book.clone(), ticker: t.clone(), wanted: target, why: no.to_string() })?;
            self.wishes.remove(&key);
            return if let No::DailyLoss(_) = no { self.stop(rec, gw, now, book, &no) } else { Ok(()) };
        }
        let day = tl_engine::calendar::NyClock::default().split(now).0;
        let id = rec.state().next_order(book, day);
        let new = NewOrder { id, book: book.clone(), ticker: t.clone(), side, shares, decided: price, bid: offer.bid, ask: offer.ask };
        rec.add(now, Fact::Order(new.clone()))?;
        if !to_broker {
            self.wishes.remove(&key);
            return shadow_fill(rec, now, &new, &offer);
        }
        let order = new.id.clone();
        match gw.send(&new) {
            Sent::There(broker) => rec.add(now, Fact::Arrived { order, broker }),
            Sent::Unknown(why) => {
                rec.add(now, Fact::Unanswered { order: order.clone(), why: why.clone() })?;
                rec.alert(now, Some(book), format!("order {order}: no answer ({why}); it counts as open until the broker says what became of it"))
            }
            Sent::Refused(why) => {
                rec.add(now, Fact::Ended { order: order.clone(), end: End::Rejected, why: Some(why.clone()) })?;
                self.wishes.remove(&key);
                let what = if half_way { ", the first of two," } else { "" };
                rec.alert(now, Some(book), format!("order {order}{what} was refused by the broker: {}", said(&new, &why)))
            }
        }
    }

    /// What can be sent now towards the target, and whether more follows; `None`: something has to end first.
    #[allow(clippy::too_many_arguments)]
    fn way(&mut self, rec: &mut Record, gw: &dyn Gateway, now: Ts, book: &BookId, t: &Ticker, side: Side, change: Held) -> Res<Option<(Held, bool)>> {
        let open: Vec<Order> = rec.state().open_orders().filter(|o| at_broker(rec.state(), o) && &o.new.ticker == t).cloned().collect();
        let against: Vec<&Order> = open.iter().filter(|o| o.new.side != side).collect();
        if !against.is_empty() {
            for o in against.iter().filter(|o| &o.new.book == book) {
                self.cancel(rec, gw, now, o)?;
            }
            return Ok(None);
        }
        // the broker looks at the account, not at the book
        let held = rec.state().at_broker().get(t).copied().unwrap_or_default();
        let after = open.iter().fold(held, |h, o| h.plus(o.rest()));
        if after.side() != 0 && after.plus(change).side() == -after.side() {
            return Ok(Some((Held::NONE.less(after), true)));
        }
        if after.side() == 0 && held.side() == -change.side() && held.side() != 0 {
            return Ok(None); // the order that ends at nothing is still open
        }
        Ok(Some((change, false)))
    }

    #[allow(clippy::too_many_arguments)]
    fn allowed(&self, rec: &Record, now: Ts, book: &BookId, t: &Ticker, held: Held, change: Held, price: Price) -> Result<(), No> {
        let (s, day) = (rec.state(), tl_engine::calendar::NyClock::default().split(now).0);
        let Some(b) = s.books.get(book) else { return Err(No::Paused("it does not exist".into())) };
        let others = |(x, p): (&Ticker, &crate::state::Position)| if x == t { Usd::ZERO } else { s.prices.get(x).map_or(p.cost, |&q| p.held.shares().at(q)) };
        let at = Now {
            paused: b.paused.clone(),
            differs: b.orders == Orders::Broker && self.differs.get(t).is_some_and(|(_, n)| *n >= DIFFERS),
            orders_today: b.orders_on(day),
            worth: b.worth(&s.prices),
            worth_before: b.worth_before(day),
            held,
            would_hold: held.plus(change).shares().at(price) + b.holds.iter().map(others).sum(),
        };
        risk::check(&self.limits.get(book).copied().unwrap_or_default(), &at, change)
    }

    fn cancel(&mut self, rec: &mut Record, gw: &dyn Gateway, now: Ts, o: &Order) -> Res<()> {
        // without the broker's name it is not known to be there yet
        let Some(broker) = o.broker.as_ref().filter(|_| !o.cancel_asked) else { return Ok(()) };
        let r = gw.cancel(broker);
        self.told(rec, now, "cancelling orders", r.as_ref().err().cloned())?;
        if r.is_ok() { rec.add(now, Fact::CancelAsked { order: o.new.id.clone() }) } else { Ok(()) }
    }

    /// Asks what became of the open orders, books their fills, and goes on with what waited (not with `only_look`: outside of trading).
    pub fn poll(&mut self, rec: &mut Record, gw: &dyn Gateway, now: Ts, only_look: bool) -> Res<()> {
        let open: Vec<Order> = rec.state().open_orders().filter(|o| at_broker(rec.state(), o)).cloned().collect();
        let mut seen: Vec<(OrderId, Looked)> = Vec::new();
        let mut error = None;
        for o in &open {
            match gw.look(&o.new.id) {
                Err(e) => error = Some(e),
                Ok(Some(l)) => {
                    if o.broker.is_none() {
                        rec.add(now, Fact::Arrived { order: o.new.id.clone(), broker: l.broker.clone() })?;
                    }
                    seen.push((o.new.id.clone(), l));
                }
                Ok(None) if now - o.made > NOT_THERE => {
                    let why = Some("the broker does not know it".to_string());
                    rec.add(now, Fact::Ended { order: o.new.id.clone(), end: End::NeverArrived, why })?;
                    rec.alert(now, Some(&o.new.book), format!("order {} never arrived at the broker", o.new.id))?;
                }
                Ok(None) => {}
            }
        }
        if !open.is_empty() {
            self.told(rec, now, "asking for orders", error)?;
        }
        self.book_fills(rec, gw, now, &open, &seen)?;
        for (id, l) in &seen {
            let Some(end) = l.end else { continue };
            let o = &rec.state().orders[id];
            if o.filled >= l.filled {
                rec.add(now, Fact::Ended { order: id.clone(), end, why: None })?;
                let o = &rec.state().orders[id];
                // one that we did not end ourselves: nobody orders the rest again behind the back of who ended it
                if o.rest() != Held::NONE && !o.cancel_asked {
                    let (book, t) = (o.new.book.clone(), o.new.ticker.clone());
                    rec.alert(now, Some(&book), format!("order {id} ended without all its shares: {end:?}"))?;
                    self.wishes.remove(&(book, t));
                }
            } else if now - o.made > FILLS_LATE {
                let what = format!("order {id}: {} shares filled at the broker, {} in the list of its fills", l.filled.count(), o.filled.count());
                self.told(rec, now, &format!("fills of {id}"), Some(what))?;
            }
        }
        if !only_look {
            for (book, t) in self.wishes.keys().cloned().collect::<Vec<_>>() {
                self.reach(rec, gw, now, &book, &t)?;
            }
        }
        Ok(())
    }

    fn book_fills(&mut self, rec: &mut Record, gw: &dyn Gateway, now: Ts, open: &[Order], seen: &[(OrderId, Looked)]) -> Res<()> {
        let lacks = |o: &&Order| seen.iter().any(|(id, l)| *id == o.new.id && l.filled > o.filled);
        let Some(since) = open.iter().filter(lacks).map(|o| o.made).min() else { return Ok(()) };
        let fills = gw.fills(since - EARLIER);
        self.told(rec, now, "asking for fills", fills.as_ref().err().cloned())?;
        for Execution { exec, order, shares, price, traded } in fills.unwrap_or_default() {
            // what somebody traded by hand is found by `compare`
            let ours = rec.state().orders.values().find(|o| o.broker.as_deref() == Some(&order)).map(|o| o.new.id.clone());
            if let Some(order) = ours.filter(|_| !rec.state().booked(&exec)) {
                rec.add(now, Fact::Fill { order, exec, shares, price, traded })?;
            }
        }
        Ok(())
    }

    /// Everything the book holds or has ordered goes to nothing.
    pub fn sell_out(&mut self, rec: &mut Record, gw: &dyn Gateway, now: Ts, book: &BookId) -> Res<()> {
        let s = rec.state();
        let mut stocks: BTreeSet<Ticker> = s.open_orders().filter(|o| &o.new.book == book).map(|o| o.new.ticker.clone()).collect();
        stocks.extend(s.books.get(book).into_iter().flat_map(|b| b.holds.keys().cloned()));
        stocks.extend(self.wishes.keys().filter(|(b, _)| b == book).map(|(_, t)| t.clone()));
        for t in stocks {
            let s = rec.state();
            let cost = || s.books.get(book)?.holds.get(&t)?.price();
            let ordered = || s.open_orders().find(|o| o.new.ticker == t).map(|o| o.new.decided);
            match s.prices.get(&t).copied().or_else(cost).or_else(ordered) {
                Some(price) => self.want(rec, gw, now, book, &t, Held::NONE, price)?,
                None => {
                    self.wishes.remove(&(book.clone(), t)); // nothing held, nothing ordered
                }
            }
        }
        Ok(())
    }

    fn stop(&mut self, rec: &mut Record, gw: &dyn Gateway, now: Ts, book: &BookId, why: &No) -> Res<()> {
        rec.add(now, Fact::Paused { book: book.clone(), why: why.to_string() })?;
        rec.alert(now, Some(book), format!("paused and sold out: {why}"))?;
        self.sell_out(rec, gw, now, book)
    }

    /// A book that has lost its most for a day is sold out and paused, whether it trades or not.
    pub fn check_losses(&mut self, rec: &mut Record, gw: &dyn Gateway, now: Ts) -> Res<()> {
        let day = tl_engine::calendar::NyClock::default().split(now).0;
        let s = rec.state();
        let loss = |b: &crate::state::Book| risk::lost(b.worth_before(day), b.worth(&s.prices));
        let most = |id: &BookId| self.limits.get(id).copied().unwrap_or_default().daily_loss_percent;
        let over: Vec<(BookId, f64, bool)> =
            s.books.iter().filter(|(id, b)| loss(b) >= most(id)).map(|(id, b)| (id.clone(), loss(b), b.paused.is_some())).collect();
        for (book, loss, paused) in over {
            if paused {
                self.sell_out(rec, gw, now, &book)?; // a sale that was refused is tried again
            } else {
                self.stop(rec, gw, now, &book, &No::DailyLoss(loss))?;
            }
        }
        Ok(())
    }

    /// The books against the broker. In a stock where they differ nothing is opened until they agree again.
    pub fn compare(&mut self, rec: &mut Record, now: Ts, said: &BTreeMap<Ticker, f64>) -> Res<()> {
        let ours = rec.state().at_broker();
        let moving: BTreeSet<Ticker> = rec.state().open_orders().filter(|o| at_broker(rec.state(), o)).map(|o| o.new.ticker.clone()).collect();
        for t in ours.keys().chain(said.keys()).cloned().collect::<BTreeSet<_>>() {
            let (a, b) = (ours.get(&t).map_or(0.0, |h| h.0 as f64), said.get(&t).copied().unwrap_or(0.0));
            if moving.contains(&t) {
                continue;
            }
            let before = self.differs.get(&t).copied();
            if (a - b).abs() < 1e-6 {
                if self.differs.remove(&t).is_some_and(|(_, n)| n >= DIFFERS) {
                    rec.alert(now, None, format!("{t}: the books and the broker agree again"))?;
                }
                continue;
            }
            let n = before.filter(|(d, _)| *d == b - a).map_or(1, |(_, n)| n + 1);
            self.differs.insert(t.clone(), (b - a, n));
            if n == DIFFERS {
                rec.alert(now, None, format!("{t}: the books hold {a}, the broker {b}; nothing is opened in it until they agree"))?;
            }
        }
        let gone: Vec<Ticker> = self.differs.keys().filter(|t| !ours.contains_key(t) && !said.contains_key(t)).cloned().collect();
        for t in gone {
            if self.differs.remove(&t).is_some_and(|(_, n)| n >= DIFFERS) {
                rec.alert(now, None, format!("{t}: the books and the broker agree again"))?;
            }
        }
        Ok(())
    }
}

fn held(s: &State, book: &BookId, t: &Ticker) -> Held {
    s.books.get(book).map_or(Held::NONE, |b| b.held(t))
}

fn on_its_way(s: &State, book: &BookId, t: &Ticker) -> Held {
    s.open_orders().filter(|o| (&o.new.book, &o.new.ticker) == (book, t)).fold(Held::NONE, |h, o| h.plus(o.rest()))
}

fn at_broker(s: &State, o: &Order) -> bool {
    s.books.get(&o.new.book).is_some_and(|b| b.orders == Orders::Broker)
}

fn said(o: &NewOrder, why: &str) -> String {
    format!("{} {} {}: {why}", plain::word(o.side), o.shares.count(), o.ticker)
}

/// At the ask or the bid of the moment; where the quote is no use, at the last trade, else at the price of the decision.
fn shadow_fill(rec: &mut Record, now: Ts, o: &NewOrder, offer: &Offer) -> Res<()> {
    let tight = match (offer.bid, offer.ask) {
        (Some(b), Some(a)) => a >= b && a.dollars() - b.dollars() <= WIDEST * b.middle(a).dollars(),
        _ => false, // half a quote is none
    };
    let quoted = if o.side == Side::Buy { offer.ask } else { offer.bid };
    let price = quoted.filter(|_| tight).or(offer.last).unwrap_or(o.decided);
    let exec = format!("shadow {}", o.id);
    rec.add(now, Fact::Fill { order: o.id.clone(), exec, shares: o.shares, price, traded: now })?;
    rec.add(now, Fact::Ended { order: o.id.clone(), end: End::Filled, why: None })
}
