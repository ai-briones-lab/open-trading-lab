//! One day through any number of lanes in one pass.
//!
//! A lane is a strategy with its own delays, fill rules, orders and positions; lanes never influence each other.
//!
//! **Time.** The market runs on event time `t`. A lane's strategy sees an event at `t + feed`; what it sends at its
//! time `s` reaches the market at `s + decide + order`; what happens to its order at market time `m` is known to it at
//! `m + report`. A lane handles everything in order of time, and at the same moment in this order:
//! 1. orders and cancels reaching the market, as sent; then orders whose time runs out
//! 2. fill and end reports to the strategy
//! 3. timers, as set
//! 4. events reaching the strategy
//! 5. events at the market
//!
//! So an order meets the last quote stamped strictly before its arrival. With no feed delay an event reaches the market
//! first and the strategy directly after it, before the next event of the same moment; an order sent with no delay at
//! all meets the quote that triggered it.
//!
//! **Quote in force.** The last quote event of the name. An invalid one leaves nothing in force.
//!
//! **Size taken.** What a lane takes from a quote is gone for that lane. A new quote at the same price offers what was
//! left, never more than it shows, plus the increase in shown size; a quote at another price offers all it shows.
//! Each side on its own. An invalid quote or a halt clears the memory: the next valid one offers all it shows.
//!
//! **Market order.** Buys at the ask, sells at the bid, up to the size on offer. The rest follows `MarketRule`.
//! During a halt nothing fills: `RestUnfilled` ends with `Halted`, `RestFollows` waits. Under `RestFollows` a stale or
//! missing quote is waited out too; the next valid quote event outside a halt fills, and orders waiting on the same
//! side are served in order of arrival. After a resume only a quote stamped later than the halt began counts:
//! a halt leaves nothing in force. Checks under `RestUnfilled` run in this order: halted, no quote (none yet, or none since a halt), invalid, stale.
//!
//! **Limit order.** On arrival, if the limit reaches the far side of a tradeable quote, it takes the size on offer there
//! at the quote's price. What is left rests and is filled at the limit price by regular prints that `LimitRule`
//! accepts, each print for at most its own size, first come first served among the lane's orders that accept it. Not by quotes:
//! a valid quote whose far side reaches a resting limit without a print is only counted (`quote_reached_limit`, once an order).
//! Only under `MiddleOrQuote` such a quote fills as well, at the limit price, up to the size on offer.
//! Prints at the market during a halt fill nothing.
//!
//! **Stop.** Waits until a regular print at the market, odd lots apart, reaches its price, then it is a market order of that moment. **Exits** of one order (`Ctx::exit`) share what
//! that order filled and nobody has closed; what one takes, the others lose at the same moment, as with a broker's bracket.
//!
//! **Floor.** Strategies with money. They share the delays, one market (what one took is gone for the others) and the order of what happens;
//! at the same moment they are called in the order of their seats. Every order passes its account (`house`, `account`), which can refuse it; orders without a limit
//! are taken only when the account says how much to set aside for them (`Limits::market_room`). Stocks are valued at the last valid bid or close of a bar seen. The books follow the reports, so
//! an account knows of a fill no sooner than the strategy.
//!
//! **Stops.** `Event::Stop` stops the purchases of one account or of all, or ends that; an account also stops itself, for a report that does not fit or the loss of a
//! day. What is open stays, sales go on. Each beginning and end is an alert of the result and comes to the strategies of that account (`on_stop`) before the event that brought it.
//!
//! **Days.** A run can go over many days. `Phase::Day` ends every quote in force; `Phase::Open` and `Close` bound regular trading, outside which
//! `Till` orders with `Hours::Regular` neither fill nor count. A split, a new ticker or the end of a stock ends its orders (`Removed`), changes or pays
//! what is held, and only then the strategies hear of it. **Bars** fill resting orders of a floor by `BarRule`, after the minute is over;
//! with `BarRule::market` they also fill market orders and `AtClose` (`run_bars`: strategies without money). Without it `AtClose` gets the last regular print, odd lots apart.
//! Where ticks and bars of the same minute both come, both would fill: a feed gives one or the other for a stock and day.
//!
//! **Logbook.** `run_logged` writes down every event before anybody acts on it and everything a floor does before it takes effect (`journal`), so a run
//! that was cut off goes on where it stopped, and one that does not do the past again stops at the first difference.
//!
//! **Not modelled:** the market's reaction to the order, and depth beyond the best price.
use crate::account::{Alert, At, Mismatch, Ask, Booked, Paid, Refusal, Stop, StrategyId};
use crate::broker::{Broker, Report};
use crate::feed::Feed;
use crate::house::{AccountId, House, Placed};
use crate::journal::{Broken, Did, Journal, Log, NoLog};
pub use crate::sim::OrderRecord;
use crate::sim::{SimBroker, ARRIVE};
use crate::strategy::{Action, Ctx, Purse, Strategy};
use std::cmp::Reverse;
use std::collections::{BinaryHeap, VecDeque};
use crate::types::*;
use crate::units::{Price, Scale, Shares, StockId, Usd};

pub struct Lane {
    pub name: String,
    pub delays: Delays,
    pub rules: FillRules,
    pub strategy: Box<dyn Strategy>,
}

/// Many strategies with money: they share one market, and those of one account its cash. See *Floor* in the module text.
pub struct Floor {
    pub name: String,
    pub delays: Delays,
    pub rules: FillRules,
    /// How minute bars fill. `None`: only ticks do.
    pub bars: Option<BarRule>,
    pub house: House,
    /// The company behind each name of the run, in the order of the names.
    pub stocks: Vec<StockId>,
    pub seats: Vec<Seat>,
}

pub struct Seat {
    pub account: AccountId,
    pub id: StrategyId,
    pub strategy: Box<dyn Strategy>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Entry {
    Trade(Booked),
    Paid(Paid),
}

/// A report of the broker about this order that does not fit the account.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fault {
    pub account: AccountId,
    pub order: OrderId,
    pub why: Mismatch,
}

pub struct FloorResult {
    pub lane: LaneResult,
    /// What changed the accounts, with the time it was known, in order.
    pub booked: Vec<(Ts, AccountId, Entry)>,
    /// Reports that did not fit an account: each has stopped its purchases. None in a sound run.
    pub misfits: Vec<(Ts, Fault)>,
    /// When which account stopped its purchases, and when a reason was over.
    pub alerts: Vec<(Ts, AccountId, Alert)>,
    pub house: House,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct LaneResult {
    pub name: String,
    /// By id. An order that had not reached the market by the end of the run is `EndOfRun` with `arrived` in the future.
    pub orders: Vec<OrderRecord>,
    /// In the order they happened.
    pub fills: Vec<Fill>,
    pub quote_reached_limit: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub quotes: u64,
    pub invalid_quotes: u64,
    pub trades: u64,
    pub late_trades: u64,
    pub special_trades: u64,
    pub bars: u64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct DayResult {
    pub counts: Counts,
    /// In the order of the lanes given.
    pub lanes: Vec<LaneResult>,
}

/// Runs from `start` (strategies' `on_start`) to `end`. Events before `start` are not expected. Everything due strictly
/// before `end` happens, also after the feed has run dry; nothing at `end` or later does, and orders still open then
/// end with `EndOfRun` at `end`.
pub fn run_day(feed: &mut dyn Feed, names: &[Name], lanes: Vec<Lane>, start: Ts, end: Ts) -> DayResult {
    let mut runs: Vec<LaneRun> = lanes.into_iter().map(|l| LaneRun::new(l, names, None)).collect();
    let Ok(counts) = drive(feed, names, &mut runs, start, end, &mut NoLog);
    DayResult { counts, lanes: runs.into_iter().map(|r| r.finish(end).0).collect() }
}

/// The same on minute bars, each lane with its own way to fill on them.
pub fn run_bars(feed: &mut dyn Feed, names: &[Name], lanes: Vec<(Lane, BarRule)>, start: Ts, end: Ts) -> DayResult {
    let mut runs: Vec<LaneRun> = lanes.into_iter().map(|(l, bars)| LaneRun::new(l, names, Some(bars))).collect();
    let Ok(counts) = drive(feed, names, &mut runs, start, end, &mut NoLog);
    DayResult { counts, lanes: runs.into_iter().map(|r| r.finish(end).0).collect() }
}

/// The same for strategies with accounts. Floors never influence each other.
pub fn run_floors(feed: &mut dyn Feed, names: &[Name], floors: Vec<Floor>, start: Ts, end: Ts) -> (Counts, Vec<FloorResult>) {
    let mut runs: Vec<LaneRun> = floors.into_iter().map(|f| LaneRun::with_money(f, names)).collect();
    let Ok(counts) = drive(feed, names, &mut runs, start, end, &mut NoLog);
    (counts, runs.into_iter().map(|r| r.floor(end)).collect())
}

/// One floor with a logbook (`journal`): does again what is on file, then goes on. `feed` gives all events from `start`; one that cannot is behind `journal::Resume`.
pub fn run_logged(feed: &mut dyn Feed, names: &[Name], floor: Floor, start: Ts, end: Ts, log: &mut Journal) -> Result<(Counts, FloorResult), Broken> {
    let mut run = LaneRun::with_money(floor, names);
    let counts = drive(feed, names, std::slice::from_mut(&mut run), start, end, log)?;
    log.finish()?;
    Ok((counts, run.floor(end)))
}

fn drive<L: Log>(feed: &mut dyn Feed, names: &[Name], runs: &mut [LaneRun], start: Ts, end: Ts, log: &mut L) -> Result<Counts, L::Stop> {
    let mut counts = Counts::default();
    for r in runs.iter_mut() {
        r.start(start, names, log)?;
    }
    let mut buf = Buffer { events: VecDeque::new(), base: 0 };
    let mut next = feed.next();
    let mut last_key = (Ts::MIN, 0, 0);
    // Each round: every lane does what is due before the first unread moment, then that moment is read whole.
    while let Some(t_next) = next.map(|e| e.ts()).filter(|&t| t < end) {
        for r in runs.iter_mut() {
            // Unread events reach the market at `t_next` or later and the strategy at `t_next + feed` or later.
            let bound = if r.delays.feed == 0 { (t_next, VIEW) } else { (t_next, MARKET) };
            r.advance(&buf, names, bound, log)?;
        }
        let oldest = runs.iter().map(|r| r.view).min().unwrap_or(buf.base + buf.events.len());
        buf.drop_before(oldest);
        while let Some(e) = next.filter(|e| e.ts() == t_next) {
            assert!(e.key() >= last_key, "feed out of order: {e:?} after key {last_key:?}");
            last_key = e.key();
            counts.add(&e);
            log.event(&e, names)?;
            buf.events.push_back(e);
            next = feed.next();
        }
        log.received()?;
    }
    for r in runs.iter_mut() {
        r.advance(&buf, names, (end, ARRIVE), log)?;
    }
    Ok(counts)
}

impl Counts {
    fn add(&mut self, e: &Event) {
        match e {
            Event::Quote(q) => {
                self.quotes += 1;
                self.invalid_quotes += !q.valid() as u64;
            }
            Event::Trade(t) => {
                self.trades += 1;
                self.late_trades += (t.class == TradeClass::Late) as u64;
                self.special_trades += (t.class == TradeClass::Special) as u64;
            }
            Event::Bar(_) => self.bars += 1,
            Event::Phase { .. } | Event::Split { .. } | Event::Dividend { .. } | Event::Gone { .. } | Event::Halt { .. } | Event::Resume { .. }
            | Event::Stop { .. } => {}
        }
    }
}

/// Events read from the feed and not yet seen by every lane. `base` is the stream index of the first one held.
struct Buffer {
    events: VecDeque<Event>,
    base: usize,
}

impl Buffer {
    fn get(&self, i: usize) -> Option<&Event> {
        self.events.get(i - self.base)
    }
    fn drop_before(&mut self, i: usize) {
        while self.base < i {
            self.events.pop_front();
            self.base += 1;
        }
    }
}

// Ranks of what is due at the same moment (module text, items 2 to 5; item 1 is in `sim`).
const REPORT: u8 = 2;
const TIMER: u8 = 3;
const VIEW: u8 = 4;
const MARKET: u8 = 5;

#[derive(Clone, Copy)]
enum Source {
    Nothing,
    Broker,
    Report,
    Timer,
    View,
    Market,
}

/// The accounts of a floor and which order belongs to whom.
struct Money {
    house: House,
    stocks: Vec<StockId>,
    /// By seat.
    who: Vec<(AccountId, StrategyId)>,
    /// By order id - 1; `None`: refused.
    placed: Vec<Option<Placed>>,
    booked: Vec<(Ts, AccountId, Entry)>,
    misfits: Vec<(Ts, Fault)>,
    alerts: Vec<(Ts, AccountId, Alert)>,
    /// How many of `booked` and `misfits` the logbook has.
    told: (usize, usize),
}

struct LaneRun {
    name: String,
    delays: Delays,
    /// One without money, any number with.
    strategies: Vec<Box<dyn Strategy>>,
    /// The seat that sent each order, by id - 1.
    sender: Vec<usize>,
    money: Option<Money>,
    next_order: OrderId,
    actions: Vec<Action>,
    broker: SimBroker,
    /// (due, sequence, time asked, tag, seat).
    timers: BinaryHeap<Reverse<(Ts, u64, Ts, u64, usize)>>,
    timer_seq: u64,
    /// Stream index of the next event to reach the strategy, and of the next to reach the market.
    view: usize,
    market: usize,
}

impl LaneRun {
    fn new(l: Lane, names: &[Name], bars: Option<BarRule>) -> LaneRun {
        LaneRun {
            name: l.name,
            delays: l.delays,
            strategies: vec![l.strategy],
            sender: Vec::new(),
            money: None,
            next_order: 1,
            actions: Vec::new(),
            broker: SimBroker::new(names, l.delays, l.rules, bars),
            timers: BinaryHeap::new(),
            timer_seq: 0,
            view: 0,
            market: 0,
        }
    }

    fn with_money(f: Floor, names: &[Name]) -> LaneRun {
        assert_eq!(f.stocks.len(), names.len(), "a stock for every name");
        let who = f.seats.iter().map(|s| (s.account, s.id)).collect();
        let money = Money { house: f.house, stocks: f.stocks, who, placed: Vec::new(), booked: Vec::new(), misfits: Vec::new(), alerts: Vec::new(), told: (0, 0) };
        LaneRun {
            name: f.name,
            delays: f.delays,
            strategies: f.seats.into_iter().map(|s| s.strategy).collect(),
            sender: Vec::new(),
            money: Some(money),
            next_order: 1,
            actions: Vec::new(),
            broker: SimBroker::new(names, f.delays, f.rules, f.bars),
            timers: BinaryHeap::new(),
            timer_seq: 0,
            view: 0,
            market: 0,
        }
    }

    fn start<L: Log>(&mut self, now: Ts, names: &[Name], log: &mut L) -> Result<(), L::Stop> {
        for seat in 0..self.strategies.len() {
            self.call(seat, now, names, log, |s, ctx| s.on_start(ctx))?;
        }
        Ok(())
    }

    /// One callback of one strategy, then what it asked for.
    fn call<L: Log>(&mut self, seat: usize, now: Ts, names: &[Name], log: &mut L, f: impl FnOnce(&mut dyn Strategy, &mut Ctx)) -> Result<(), L::Stop> {
        let purse = self.money.as_ref().map(|m| {
            let (account, strategy) = m.who[seat];
            Purse { house: &m.house, account, strategy, stocks: &m.stocks }
        });
        let mut ctx = Ctx::new(now, names, &mut self.next_order, &mut self.actions, purse);
        f(self.strategies[seat].as_mut(), &mut ctx);
        if self.actions.is_empty() {
            return Ok(());
        }
        self.apply(seat, now, names, log)
    }

    /// Handles everything due before `bound` (time, rank), earliest first.
    fn advance<L: Log>(&mut self, buf: &Buffer, names: &[Name], bound: (Ts, u8), log: &mut L) -> Result<(), L::Stop> {
        loop {
            let mut due = ((Ts::MAX, u8::MAX), Source::Nothing);
            let mut consider = |key: (Ts, u8), src: Source| {
                if key < due.0 {
                    due = (key, src);
                }
            };
            if let Some(key) = self.broker.next_step() {
                consider(key, Source::Broker);
            }
            if let Some(t) = self.broker.next_report() {
                consider((t, REPORT), Source::Report);
            }
            if let Some(Reverse((t, ..))) = self.timers.peek() {
                consider((*t, TIMER), Source::Timer);
            }
            // An event reaches the market no later than the strategy: with no feed delay the market takes it first,
            // in the strategy's place.
            if self.view < self.market {
                if let Some(e) = buf.get(self.view) {
                    consider((e.ts() + self.delays.feed, VIEW), Source::View);
                }
            }
            if let Some(e) = buf.get(self.market) {
                consider((e.ts(), if self.view == self.market { VIEW } else { MARKET }), Source::Market);
            }
            let ((now, _), src) = due;
            if due.0 >= bound {
                return Ok(());
            }
            match src {
                Source::Broker => self.broker.step(),
                Source::Report => {
                    let rep = self.broker.take_report().expect("a report was due");
                    log.did(now, &Did::Heard(rep), names)?;
                    if let Some(m) = &mut self.money {
                        m.book(&rep, now);
                        m.tell(names, log)?;
                    }
                    self.alert(now, names, log)?;
                    let (Report::Fill(Fill { order, .. }) | Report::Done { order, .. }) = rep;
                    self.call(self.sender[order as usize - 1], now, names, log, |s, ctx| match rep {
                        Report::Fill(f) => s.on_fill(&f, ctx),
                        Report::Done { order, filled, why } => s.on_done(order, filled, why, ctx),
                    })?;
                }
                Source::Timer => {
                    let Reverse((_, _, at, tag, seat)) = self.timers.pop().expect("a timer was due");
                    self.call(seat, now, names, log, |s, ctx| s.on_timer(at, tag, ctx))?;
                }
                Source::View => {
                    let e = buf.get(self.view).expect("an event was due");
                    self.view += 1;
                    self.see(e, now, names, log)?;
                }
                Source::Market => {
                    let e = buf.get(self.market).expect("an event was due");
                    self.market += 1;
                    self.broker.on_market(e);
                }
                Source::Nothing => unreachable!("bound is below (Ts::MAX, u8::MAX)"),
            }
        }
    }

    /// The accounts and then the strategies see an event.
    fn see<L: Log>(&mut self, e: &Event, now: Ts, names: &[Name], log: &mut L) -> Result<(), L::Stop> {
        if let Some(m) = &mut self.money {
            m.see(e, now);
            m.tell(names, log)?;
        }
        self.alert(now, names, log)?;
        let alone = self.money.is_none();
        for seat in 0..self.strategies.len() {
            self.call(seat, now, names, log, |s, ctx| match e {
                Event::Bar(b) => s.on_bar(b, ctx),
                Event::Phase { phase, .. } => s.on_phase(*phase, ctx),
                Event::Split { sym, ratio, .. } => s.on_split(*sym, *ratio, ctx),
                Event::Dividend { sym, a_share, .. } => s.on_dividend(*sym, *a_share, ctx),
                Event::Gone { sym, a_share, .. } => s.on_gone(*sym, *a_share, ctx),
                Event::Halt { sym, .. } => s.on_halt(*sym, true, ctx),
                Event::Resume { sym, .. } => s.on_halt(*sym, false, ctx),
                Event::Stop { who: None, why, on, .. } if alone => s.on_stop(*why, *on, ctx),
                Event::Stop { .. } => {} // its account has told it
                Event::Quote(q) if q.valid() => s.on_quote(q, ctx),
                Event::Quote(q) => s.on_bad_quote(q.sym, ctx),
                Event::Trade(t) if t.class.at_market() => s.on_trade(t, ctx),
                Event::Trade(_) => {}
            })?;
        }
        Ok(())
    }

    /// Stops that began or ended: an alert, and the strategies of the account hear it.
    fn alert<L: Log>(&mut self, now: Ts, names: &[Name], log: &mut L) -> Result<(), L::Stop> {
        let Some(m) = &mut self.money else { return Ok(()) };
        let first = m.alerts.len();
        m.alerts.extend(m.house.alerts().map(|(account, a)| (now, account, a)));
        for i in first..m.alerts.len() {
            let Some(&(_, account, a)) = self.money.as_ref().and_then(|m| m.alerts.get(i)) else { break };
            log.did(now, &Did::Alert(account, a), names)?;
            for seat in 0..self.strategies.len() {
                if self.money.as_ref().is_some_and(|m| m.who[seat].0 == account) {
                    self.call(seat, now, names, log, |s, ctx| s.on_stop(a.why, a.on, ctx))?;
                }
            }
        }
        Ok(())
    }

    /// Carries out what a strategy asked for in its last callback, at its clock `now`.
    fn apply<L: Log>(&mut self, seat: usize, now: Ts, names: &[Name], log: &mut L) -> Result<(), L::Stop> {
        let mut actions = std::mem::take(&mut self.actions);
        for a in actions.drain(..) {
            match a {
                Action::Order(id, order) => {
                    self.sender.push(seat);
                    match self.money.as_mut().map_or(Ok(()), |m| m.ask(seat, &order, None, now)) {
                        Ok(()) => {
                            log.did(now, &Did::Order(id, order), names)?;
                            self.broker.send(id, order, now);
                        }
                        Err(why) => {
                            log.did(now, &Did::Refused(id, order, why), names)?;
                            self.broker.refuse(id, order, why, now);
                        }
                    }
                }
                Action::Exit(id, parent, order) => {
                    self.sender.push(seat);
                    // only of its own orders, and only one that its account knows
                    let own = |m: &Money| m.placed.get((parent as usize).checked_sub(1)?).copied().flatten().filter(|_| self.sender[parent as usize - 1] == seat);
                    let asked = match &mut self.money {
                        None => Ok(()),
                        Some(m) => {
                            let closes = own(m);
                            m.ask(seat, &order, Some(closes), now)
                        }
                    };
                    match asked {
                        Ok(()) => {
                            log.did(now, &Did::Exit(id, parent, order), names)?;
                            self.broker.send_exit(id, parent, order, now);
                        }
                        Err(why) => {
                            log.did(now, &Did::Refused(id, order, why), names)?;
                            self.broker.refuse(id, order, why, now);
                        }
                    }
                }
                // an order of another strategy is none of its business
                Action::Cancel(id) => {
                    if (id as usize).checked_sub(1).and_then(|i| self.sender.get(i)).is_none_or(|&s| s == seat) {
                        log.did(now, &Did::Cancel(id), names)?;
                        self.broker.cancel(id, now);
                    }
                }
                Action::Timer { at, tag } => {
                    self.timers.push(Reverse((at.max(now), self.timer_seq, at, tag, seat)));
                    self.timer_seq += 1;
                }
            }
        }
        self.actions = actions;
        Ok(())
    }

    /// The result of a run made with money.
    fn floor(self, end: Ts) -> FloorResult {
        match self.finish(end) {
            (lane, Some(m)) => FloorResult { lane, booked: m.booked, misfits: m.misfits, alerts: m.alerts, house: m.house },
            (_, None) => unreachable!("made with money"),
        }
    }

    fn finish(self, end: Ts) -> (LaneResult, Option<Money>) {
        let r = self.broker.finish(end);
        (LaneResult { name: self.name, orders: r.orders, fills: r.fills, quote_reached_limit: r.quote_reached_limit }, self.money)
    }
}

impl Money {
    /// Writes down what has changed the accounts since the last time.
    fn tell<L: Log>(&mut self, names: &[Name], log: &mut L) -> Result<(), L::Stop> {
        let sym = |stock: StockId| self.stocks.iter().position(|&s| s == stock).expect("only stocks of the run are held") as SymId;
        for &(now, account, entry) in &self.booked[self.told.0..] {
            let did = match entry {
                Entry::Trade(b) => Did::Booked(account, sym(b.stock), b),
                Entry::Paid(p) => Did::Paid(account, sym(p.stock), p),
            };
            log.did(now, &did, names)?;
        }
        for (now, fault) in &self.misfits[self.told.1..] {
            log.did(*now, &Did::Misfit(*fault), names)?;
        }
        self.told = (self.booked.len(), self.misfits.len());
        Ok(())
    }

    fn see(&mut self, e: &Event, now: Ts) {
        let stock = self.stocks[e.sym() as usize];
        let seen = match e {
            Event::Quote(q) if q.valid() => Price::new(q.bid).zip(Price::new(q.ask)),
            Event::Bar(b) => Price::new(b.close).map(|p| (p, p)),
            Event::Quote(_) | Event::Trade(_) | Event::Halt { .. } | Event::Resume { .. } => None,
            Event::Stop { who, why, on, .. } => {
                if *on {
                    self.house.stop(*who, *why);
                } else {
                    self.house.resume(*who, *why);
                }
                None
            }
            Event::Phase { phase: Phase::Day, .. } => {
                let paid = self.house.new_day();
                self.paid(paid, now);
                None
            }
            Event::Phase { phase: Phase::Open | Phase::Close, .. } => None,
            Event::Split { ratio, .. } => {
                let after = Scale::new(*ratio).expect("a split has a ratio above nothing");
                let paid = self.house.split(stock, Scale::ONE, after);
                self.paid(paid, now);
                None
            }
            Event::Dividend { a_share, .. } => {
                let paid = self.house.dividend(stock, Usd::new(*a_share));
                self.paid(paid, now);
                None
            }
            Event::Gone { a_share, .. } => {
                let paid = self.house.ended(stock, Usd::new(*a_share));
                self.paid(paid, now);
                None
            }
        };
        if let Some((bid, ask)) = seen {
            self.house.see_quote(stock, bid, ask);
        }
    }

    fn paid(&mut self, paid: Vec<(AccountId, Paid)>, now: Ts) {
        self.booked.extend(paid.into_iter().map(|(a, p)| (now, a, Entry::Paid(p))));
    }

    /// Puts the order to its account. The answer is kept for the reports to come. `closes`: of an exit, the order it closes, `None` in it when the account has none such.
    fn ask(&mut self, seat: usize, o: &NewOrder, closes: Option<Option<Placed>>, now: Ts) -> Result<(), Refusal> {
        let r = self.try_ask(seat, o, closes, now);
        self.placed.push(r.ok());
        r.map(|_| ())
    }

    fn try_ask(&mut self, seat: usize, o: &NewOrder, closes: Option<Option<Placed>>, now: Ts) -> Result<Placed, Refusal> {
        const DAY: Ts = 86_400 * SEC;
        let priced = |p: f64| Price::new(p).ok_or(Refusal::BadLimit);
        let (at, ttl) = match o.kind {
            OrderKind::Market | OrderKind::AtClose => (At::Market, 0),
            OrderKind::Stop { price, until, .. } => (At::Stop(priced(price)?), until - now),
            OrderKind::Limit { price, ttl } => (At::Limit(priced(price)?), ttl),
            OrderKind::Till { price, until, .. } => (At::Limit(priced(price)?), until - now),
        };
        let closes = closes.map(|c| c.map(|p| p.ticket).ok_or(Refusal::NoExits)).transpose()?;
        let stock = *self.stocks.get(o.sym as usize).ok_or(Refusal::NoPrice)?;
        let (account, strategy) = self.who[seat];
        let days = 1 + u32::try_from(ttl.max(0) / DAY).unwrap_or(u32::MAX - 1);
        let ask = Ask { strategy, stock, side: o.side, shares: Shares::new(o.qty.into()), at, days, closes };
        self.house.ask(account, ask, now)
    }

    /// The books change when we learn of a fill, not when it happens.
    fn book(&mut self, r: &Report, now: Ts) {
        let (Report::Fill(Fill { order, .. }) | Report::Done { order, .. }) = r;
        let Some(placed) = self.placed[*order as usize - 1] else { return };
        // The house has stopped the account of a report that does not fit
        let fits = match r {
            Report::Fill(f) => match Price::new(f.price) {
                Some(p) => self.house.fill(placed, Shares::new(f.qty.into()), p, f.role).map(|b| self.booked.push((now, placed.account, Entry::Trade(b)))),
                None => {
                    self.house.stop(Some(placed.account), Stop::BrokerDiffers);
                    Err(Mismatch::NoPrice(placed.ticket))
                }
            },
            Report::Done { why, .. } => match why {
                Done::Filled => Ok(()), // its last fill has ended it
                Done::Removed => {
                    self.house.removed(placed);
                    Ok(())
                }
                Done::SizeExhausted | Done::NoQuote | Done::InvalidQuote | Done::StaleQuote | Done::Halted | Done::Expired | Done::Cancelled
                | Done::NothingLeft | Done::Rejected | Done::Refused(_) | Done::EndOfRun => self.house.end(placed).map(|_| ()),
            },
        };
        if let Err(why) = fits {
            self.misfits.push((now, Fault { account: placed.account, order: *order, why }));
        }
    }
}
