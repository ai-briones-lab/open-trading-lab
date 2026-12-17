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
//! **Not modelled:** the market's reaction to the order, and depth beyond the best price.
use crate::feed::Feed;
use crate::strategy::{Action, Ctx, Strategy};
use std::cmp::Reverse;
use std::collections::{BinaryHeap, VecDeque};
use crate::types::*;

pub struct Lane {
    pub name: String,
    pub delays: Delays,
    pub rules: FillRules,
    pub strategy: Box<dyn Strategy>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct OrderRecord {
    pub id: OrderId,
    pub order: NewOrder,
    /// Strategy's clock when it decided.
    pub decided: Ts,
    /// Time it reached the market; for a rejected order the time it was decided.
    pub arrived: Ts,
    pub filled: u32,
    pub done: Done,
    /// Market time of the end.
    pub ended: Ts,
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
    let mut counts = Counts::default();
    let mut runs: Vec<LaneRun> = lanes.into_iter().map(|l| LaneRun::new(l, names.len())).collect();
    for r in &mut runs {
        r.start(start, names);
    }
    let mut buf = Buffer { events: VecDeque::new(), base: 0 };
    let mut next = feed.next();
    let mut last_key = (Ts::MIN, 0, 0);
    // Each round: every lane does what is due before the first unread moment, then that moment is read whole.
    while let Some(t_next) = next.map(|e| e.ts()).filter(|&t| t < end) {
        for r in &mut runs {
            // Unread events reach the market at `t_next` or later and the strategy at `t_next + feed` or later.
            let bound = if r.delays.feed == 0 { (t_next, VIEW) } else { (t_next, MARKET) };
            r.advance(&buf, names, bound);
        }
        let oldest = runs.iter().map(|r| r.view).min().unwrap_or(buf.base + buf.events.len());
        buf.drop_before(oldest);
        while let Some(e) = next.filter(|e| e.ts() == t_next) {
            assert!(e.key() >= last_key, "feed out of order: {e:?} after key {last_key:?}");
            last_key = e.key();
            counts.add(&e);
            buf.events.push_back(e);
            next = feed.next();
        }
    }
    for r in &mut runs {
        r.advance(&buf, names, (end, ARRIVE));
    }
    DayResult { counts, lanes: runs.into_iter().map(|r| r.finish(end)).collect() }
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
            Event::Halt { .. } | Event::Resume { .. } => {}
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

// Ranks of what is due at the same moment (module text, items 1 to 5).
const ARRIVE: u8 = 0;
const EXPIRE: u8 = 1;
const REPORT: u8 = 2;
const TIMER: u8 = 3;
const VIEW: u8 = 4;
const MARKET: u8 = 5;

enum Report {
    Fill(Fill),
    Done { order: OrderId, filled: u32, why: Done },
}

/// What a lane's orders meet at the market for one name.
#[derive(Default)]
struct SymState {
    halted: bool,
    in_force: InForce,
    /// For the quote attached to fills of resting orders; kept through invalid quotes and halts.
    last_valid: Option<Quote>,
    /// Size this lane may still take at the quote in force: (bid side, ask side). `None` after an invalid quote or a halt.
    offer: Option<(Offer, Offer)>,
    /// Resting limit orders, in order of arrival.
    resting: Vec<OrderId>,
    /// Market orders under `RestFollows` waiting for size, in order of arrival.
    waiting: Vec<OrderId>,
}

#[derive(Default, Clone, Copy)]
enum InForce {
    /// No quote yet, or none since a halt began.
    #[default]
    Nothing,
    Invalid,
    Valid(Quote),
}

#[derive(Clone, Copy)]
struct Offer {
    price: f64,
    shown: u32,
    left: u32,
}

impl Offer {
    /// The offer after a new quote shows `size` at `price` on this side.
    fn next(old: Option<Offer>, price: f64, size: u32) -> Offer {
        let left = match old {
            Some(o) if (o.price - price).abs() < EPS => o.left.min(size) + size.saturating_sub(o.shown),
            _ => size,
        };
        Offer { price, shown: size, left }
    }
}

#[derive(Clone, Copy)]
enum Source {
    Nothing,
    Arrival,
    Expiry,
    Report,
    Timer,
    View,
    Market,
}

enum Arrival {
    Order(OrderId),
    Cancel(OrderId),
}

struct LaneRun {
    name: String,
    delays: Delays,
    rules: FillRules,
    strategy: Box<dyn Strategy>,
    next_order: OrderId,
    actions: Vec<Action>,
    /// By id - 1.
    orders: Vec<OrderRecord>,
    /// Quantity not yet filled, by id - 1.
    left: Vec<u32>,
    /// Ended (the record's `done` is final), by id - 1.
    closed: Vec<bool>,
    /// A quote reached the limit of this resting order (counted once), by id - 1.
    reached: Vec<bool>,
    fills: Vec<Fill>,
    quote_reached_limit: u64,
    syms: Vec<SymState>,
    /// Sent in order of the strategy's clock with one constant delay, so they arrive in the order sent.
    arrivals: VecDeque<(Ts, Arrival)>,
    /// (time, order id); an order that ended before its time is skipped when it comes up.
    expiries: BinaryHeap<Reverse<(Ts, OrderId)>>,
    /// Market times come in order and the report delay is constant, so reports are due in the order made.
    reports: VecDeque<(Ts, Report)>,
    /// (due, sequence, time asked, tag).
    timers: BinaryHeap<Reverse<(Ts, u64, Ts, u64)>>,
    timer_seq: u64,
    /// Stream index of the next event to reach the strategy, and of the next to reach the market.
    view: usize,
    market: usize,
}

impl LaneRun {
    fn new(l: Lane, n_syms: usize) -> LaneRun {
        LaneRun {
            name: l.name,
            delays: l.delays,
            rules: l.rules,
            strategy: l.strategy,
            next_order: 1,
            actions: Vec::new(),
            orders: Vec::new(),
            left: Vec::new(),
            closed: Vec::new(),
            reached: Vec::new(),
            fills: Vec::new(),
            quote_reached_limit: 0,
            syms: (0..n_syms).map(|_| SymState::default()).collect(),
            arrivals: VecDeque::new(),
            expiries: BinaryHeap::new(),
            reports: VecDeque::new(),
            timers: BinaryHeap::new(),
            timer_seq: 0,
            view: 0,
            market: 0,
        }
    }

    fn start(&mut self, now: Ts, names: &[Name]) {
        let mut ctx = Ctx::new(now, names, &mut self.next_order, &mut self.actions);
        self.strategy.on_start(&mut ctx);
        self.apply(now, names);
    }

    /// Handles everything due before `bound` (time, rank), earliest first.
    fn advance(&mut self, buf: &Buffer, names: &[Name], bound: (Ts, u8)) {
        loop {
            let mut due = ((Ts::MAX, u8::MAX), Source::Nothing);
            let mut consider = |key: (Ts, u8), src: Source| {
                if key < due.0 {
                    due = (key, src);
                }
            };
            if let Some((t, _)) = self.arrivals.front() {
                consider((*t, ARRIVE), Source::Arrival);
            }
            if let Some(Reverse((t, _))) = self.expiries.peek() {
                consider((*t, EXPIRE), Source::Expiry);
            }
            if let Some((t, _)) = self.reports.front() {
                consider((*t, REPORT), Source::Report);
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
                return;
            }
            match src {
                Source::Arrival => match self.arrivals.pop_front().unwrap().1 {
                    Arrival::Order(id) => self.arrive(id, now),
                    Arrival::Cancel(id) => {
                        if self.is_open(id) {
                            self.close(id, Done::Cancelled, now);
                        }
                    }
                },
                Source::Expiry => {
                    let Reverse((_, id)) = self.expiries.pop().unwrap();
                    if self.is_open(id) {
                        self.close(id, Done::Expired, now);
                    }
                }
                Source::Report => {
                    let (_, rep) = self.reports.pop_front().unwrap();
                    let mut ctx = Ctx::new(now, names, &mut self.next_order, &mut self.actions);
                    match rep {
                        Report::Fill(f) => self.strategy.on_fill(&f, &mut ctx),
                        Report::Done { order, filled, why } => self.strategy.on_done(order, filled, why, &mut ctx),
                    }
                    self.apply(now, names);
                }
                Source::Timer => {
                    let Reverse((_, _, at, tag)) = self.timers.pop().unwrap();
                    let mut ctx = Ctx::new(now, names, &mut self.next_order, &mut self.actions);
                    self.strategy.on_timer(at, tag, &mut ctx);
                    self.apply(now, names);
                }
                Source::View => {
                    let e = *buf.get(self.view).unwrap();
                    self.view += 1;
                    self.see(&e, now, names);
                }
                Source::Market => {
                    let e = *buf.get(self.market).unwrap();
                    self.market += 1;
                    self.at_market(&e);
                }
                Source::Nothing => unreachable!("bound is below (Ts::MAX, u8::MAX)"),
            }
        }
    }

    /// The strategy sees an event.
    fn see(&mut self, e: &Event, now: Ts, names: &[Name]) {
        let mut ctx = Ctx::new(now, names, &mut self.next_order, &mut self.actions);
        match e {
            Event::Halt { sym, .. } => self.strategy.on_halt(*sym, true, &mut ctx),
            Event::Resume { sym, .. } => self.strategy.on_halt(*sym, false, &mut ctx),
            Event::Quote(q) if q.valid() => self.strategy.on_quote(q, &mut ctx),
            Event::Quote(q) => self.strategy.on_bad_quote(q.sym, &mut ctx),
            Event::Trade(t) if t.class == TradeClass::Regular => self.strategy.on_trade(t, &mut ctx),
            Event::Trade(_) => return,
        }
        self.apply(now, names);
    }

    /// Carries out what the strategy asked for in its last callback, at its clock `now`.
    fn apply(&mut self, now: Ts, names: &[Name]) {
        let mut actions = std::mem::take(&mut self.actions);
        let travel = self.delays.decide + self.delays.order;
        for a in actions.drain(..) {
            match a {
                Action::Order(id, order) => {
                    assert_eq!(id as usize, self.orders.len() + 1, "order ids count up from 1");
                    let ok = order.qty > 0 && names.get(order.sym as usize).is_some_and(|n| now >= n.t_active);
                    let arrived = if ok { now + travel } else { now };
                    self.orders.push(OrderRecord { id, order, decided: now, arrived, filled: 0, done: Done::EndOfRun, ended: 0 });
                    self.left.push(order.qty);
                    self.closed.push(false);
                    self.reached.push(false);
                    if ok {
                        self.arrivals.push_back((arrived, Arrival::Order(id)));
                    } else {
                        self.close(id, Done::Rejected, now);
                    }
                }
                Action::Cancel(id) => self.arrivals.push_back((now + travel, Arrival::Cancel(id))),
                Action::Timer { at, tag } => {
                    self.timers.push(Reverse((at.max(now), self.timer_seq, at, tag)));
                    self.timer_seq += 1;
                }
            }
        }
        self.actions = actions;
    }

    fn idx(id: OrderId) -> usize {
        id as usize - 1
    }

    /// Reached the market and not ended.
    fn is_open(&self, id: OrderId) -> bool {
        id >= 1 && (id as usize) <= self.orders.len() && !self.closed[Self::idx(id)]
    }

    /// An order reaches the market at `now`.
    fn arrive(&mut self, id: OrderId, now: Ts) {
        let o = self.orders[Self::idx(id)].order;
        let tradeable = self.tradeable(o.sym, now);
        match o.kind {
            OrderKind::Market => {
                if let Ok(q) = tradeable {
                    self.take(id, &q, now);
                }
                let filled_all = self.left[Self::idx(id)] == 0;
                match (self.rules.market, tradeable) {
                    _ if filled_all => self.close(id, Done::Filled, now),
                    (MarketRule::RestUnfilled, Ok(_)) => self.close(id, Done::SizeExhausted, now),
                    (MarketRule::RestUnfilled, Err(why)) => self.close(id, why, now),
                    (MarketRule::RestFollows { limit }, _) => {
                        self.syms[o.sym as usize].waiting.push(id);
                        self.expiries.push(Reverse((now + limit, id)));
                    }
                }
            }
            OrderKind::Limit { price, ttl } => {
                if let Ok(q) = tradeable {
                    let reaches = match o.side {
                        Side::Buy => q.ask <= price + EPS,
                        Side::Sell => q.bid >= price - EPS,
                    };
                    if reaches {
                        self.take(id, &q, now);
                    }
                }
                if self.left[Self::idx(id)] == 0 {
                    self.close(id, Done::Filled, now);
                } else {
                    self.syms[o.sym as usize].resting.push(id);
                    self.expiries.push(Reverse((now + ttl, id)));
                }
            }
        }
    }

    /// The quote an order arriving at `now` can trade on, or why there is none. Checks in the order of the module text.
    fn tradeable(&self, sym: SymId, now: Ts) -> Result<Quote, Done> {
        let s = &self.syms[sym as usize];
        if s.halted {
            return Err(Done::Halted);
        }
        match s.in_force {
            InForce::Nothing => Err(Done::NoQuote),
            InForce::Invalid => Err(Done::InvalidQuote),
            InForce::Valid(q) if self.rules.stale_after.is_some_and(|x| now - q.ts > x) => Err(Done::StaleQuote),
            InForce::Valid(q) => Ok(q),
        }
    }

    /// Takes what this lane may still take from the far side of `q`, at the quote's price.
    fn take(&mut self, id: OrderId, q: &Quote, now: Ts) {
        let i = Self::idx(id);
        let o = self.orders[i].order;
        let (bid, ask) = self.syms[o.sym as usize].offer.as_mut().expect("a valid quote in force has an offer");
        let (offer, price) = match o.side {
            Side::Buy => (ask, q.ask),
            Side::Sell => (bid, q.bid),
        };
        let n = self.left[i].min(offer.left);
        if n > 0 {
            offer.left -= n;
            self.fill(id, n, price, now, Some(*q));
        }
    }

    fn fill(&mut self, id: OrderId, qty: u32, price: f64, now: Ts, quote: Option<Quote>) {
        let i = Self::idx(id);
        let o = &mut self.orders[i];
        self.left[i] -= qty;
        o.filled += qty;
        let f = Fill { order: id, sym: o.order.sym, side: o.order.side, qty, price, ts: now, quote };
        self.fills.push(f);
        self.reports.push_back((now + self.delays.report, Report::Fill(f)));
    }

    fn close(&mut self, id: OrderId, why: Done, now: Ts) {
        let i = Self::idx(id);
        self.closed[i] = true;
        let o = &mut self.orders[i];
        o.done = why;
        o.ended = now;
        let (sym, filled) = (o.order.sym as usize, o.filled);
        if let Some(s) = self.syms.get_mut(sym) {
            s.resting.retain(|&x| x != id);
            s.waiting.retain(|&x| x != id);
        }
        self.reports.push_back((now + self.delays.report, Report::Done { order: id, filled, why }));
    }

    /// An event at the market, at its own time.
    fn at_market(&mut self, e: &Event) {
        match *e {
            Event::Halt { sym, .. } => {
                let s = &mut self.syms[sym as usize];
                s.halted = true;
                s.in_force = InForce::Nothing;
                s.offer = None;
            }
            Event::Resume { sym, .. } => self.syms[sym as usize].halted = false,
            Event::Quote(q) => {
                let s = &mut self.syms[q.sym as usize];
                if !q.valid() {
                    s.in_force = InForce::Invalid;
                    s.offer = None;
                    return;
                }
                let old = s.offer;
                s.offer = Some((
                    Offer::next(old.map(|o| o.0), q.bid, q.bid_size),
                    Offer::next(old.map(|o| o.1), q.ask, q.ask_size),
                ));
                s.in_force = InForce::Valid(q);
                s.last_valid = Some(q);
                if s.halted {
                    return;
                }
                let mut waiting = std::mem::take(&mut s.waiting);
                for &id in &waiting {
                    self.take(id, &q, q.ts);
                    if self.left[Self::idx(id)] == 0 {
                        self.close(id, Done::Filled, q.ts);
                    }
                }
                waiting.retain(|&id| !self.closed[Self::idx(id)]);
                self.syms[q.sym as usize].waiting = waiting;
                for k in 0..self.syms[q.sym as usize].resting.len() {
                    let id = self.syms[q.sym as usize].resting[k];
                    let i = Self::idx(id);
                    let o = self.orders[i].order;
                    let OrderKind::Limit { price, .. } = o.kind else { unreachable!() };
                    let reaches = match o.side {
                        Side::Buy => q.ask <= price + EPS,
                        Side::Sell => q.bid >= price - EPS,
                    };
                    if reaches && !self.reached[i] {
                        self.reached[i] = true;
                        self.quote_reached_limit += 1;
                    }
                    if reaches && self.rules.limit == LimitRule::MiddleOrQuote {
                        let (bid, ask) = self.syms[q.sym as usize].offer.as_mut().expect("a valid quote in force has an offer");
                        let offer = if o.side == Side::Buy { ask } else { bid };
                        let n = self.left[i].min(offer.left);
                        if n > 0 {
                            offer.left -= n;
                            self.fill(id, n, price, q.ts, Some(q));
                        }
                    }
                }
                let done: Vec<OrderId> =
                    self.syms[q.sym as usize].resting.iter().copied().filter(|&id| self.left[Self::idx(id)] == 0).collect();
                for id in done {
                    self.close(id, Done::Filled, q.ts);
                }
            }
            Event::Trade(t) => {
                let s = &self.syms[t.sym as usize];
                if t.class != TradeClass::Regular || s.halted || s.resting.is_empty() {
                    return;
                }
                let quote = s.last_valid;
                let mut print_left = t.size;
                let mut resting = std::mem::take(&mut self.syms[t.sym as usize].resting);
                for &id in &resting {
                    if print_left == 0 {
                        break;
                    }
                    let i = Self::idx(id);
                    let o = self.orders[i].order;
                    let OrderKind::Limit { price, .. } = o.kind else { unreachable!() };
                    if !accepts(self.rules.limit, o.side, price, &t) {
                        continue;
                    }
                    let n = print_left.min(self.left[i]);
                    print_left -= n;
                    self.fill(id, n, price, t.ts, quote);
                    if self.left[i] == 0 {
                        self.close(id, Done::Filled, t.ts);
                    }
                }
                resting.retain(|&id| !self.closed[Self::idx(id)]);
                self.syms[t.sym as usize].resting = resting;
            }
        }
    }

    fn finish(mut self, end: Ts) -> LaneResult {
        for (i, o) in self.orders.iter_mut().enumerate() {
            if !self.closed[i] {
                o.done = Done::EndOfRun;
                o.ended = end;
            }
        }
        LaneResult { name: self.name, orders: self.orders, fills: self.fills, quote_reached_limit: self.quote_reached_limit }
    }
}

/// Does a regular print fill a resting limit order under `rule`?
fn accepts(rule: LimitRule, side: Side, limit: f64, t: &Trade) -> bool {
    let through = match side {
        Side::Buy => t.price < limit - EPS,
        Side::Sell => t.price > limit + EPS,
    };
    let at_or_through = match side {
        Side::Buy => t.price <= limit + EPS,
        Side::Sell => t.price >= limit - EPS,
    };
    match rule {
        LimitRule::Strict => !t.off_exchange && t.size >= 100 && through,
        LimitRule::Middle | LimitRule::MiddleOrQuote => !t.off_exchange && through,
        LimitRule::Generous => at_or_through,
    }
}
