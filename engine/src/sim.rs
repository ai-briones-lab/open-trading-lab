//! The simulated market: takes orders after their delay and fills them by the rules in the module text of `engine`.
use crate::account::Refusal;
use crate::broker::{Broker, Report};
use crate::fees::Role;
use crate::types::*;
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, VecDeque};

/// Ranks at the same moment: orders and cancels arrive, then times run out.
pub const ARRIVE: u8 = 0;
const EXPIRE: u8 = 1;
/// An order that arrives this soon after a minute began still gets its opening price: a bar does not show what came a moment later.
const AT_ONCE: Ts = SEC;
/// So long after the close an order waits for the closing auction, then it gets the last price of regular trading.
const AUCTION: Ts = 10 * MINUTE;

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

/// What the orders meet at the market for one name.
#[derive(Default)]
struct SymState {
    halted: bool,
    in_force: InForce,
    /// For the quote attached to fills of resting orders; kept through invalid quotes and halts.
    last_valid: Option<Quote>,
    /// Size the orders may still take at the quote in force: (bid side, ask side). `None` after an invalid quote or a halt.
    offer: Option<(Offer, Offer)>,
    /// Resting limit orders and stops, in order of arrival.
    resting: Vec<OrderId>,
    /// Market orders under `RestFollows` waiting for size, in order of arrival.
    waiting: Vec<OrderId>,
    /// Orders for the close.
    at_close: Vec<OrderId>,
    /// Of the day's regular trading so far: the closing price of the last bar where bars fill market orders, else the last regular print, odd lots apart.
    last_price: Option<f64>,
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

enum Arrival {
    Order(OrderId),
    Cancel(OrderId),
}

/// One market for all orders of a run: what one order took is gone for the others, whichever account sent it. Runs never meet.
pub struct SimBroker {
    delays: Delays,
    rules: FillRules,
    /// By name: the first moment an order is accepted (`Name::t_active`).
    active: Vec<Ts>,
    bars: Option<BarRule>,
    /// Outside regular trading. A feed without phases is always inside.
    closed_hours: bool,
    /// From the close to the next day: too late for its closing price.
    over: bool,
    /// Start of the last regular trading.
    opened: Ts,
    /// By id - 1.
    orders: Vec<OrderRecord>,
    /// Quantity not yet filled, by id - 1.
    left: Vec<u32>,
    /// Ended (the record's `done` is final), by id - 1.
    closed: Vec<bool>,
    /// A quote reached the limit of this resting order (counted once), by id - 1.
    reached: Vec<bool>,
    /// The order whose fills it closes (`Ctx::exit`), by id - 1.
    closes: Vec<Option<OrderId>>,
    /// Filled and not yet closed by an exit, by id - 1.
    open: Vec<u32>,
    /// By order: the exits sent for it.
    exits: HashMap<OrderId, Vec<OrderId>>,
    /// Orders of which something ended or was closed: their exits are looked at once the event is dealt with.
    touched: Vec<OrderId>,
    /// Dollars of bars that did not make a whole share yet, by id - 1.
    for_part: Vec<f64>,
    fills: Vec<Fill>,
    quote_reached_limit: u64,
    syms: Vec<SymState>,
    /// Sent in order of the strategy's clock with one constant delay, so they arrive in the order sent.
    arrivals: VecDeque<(Ts, Arrival)>,
    /// (time, order id); an order that ended before its time is skipped when it comes up.
    expiries: BinaryHeap<Reverse<(Ts, OrderId)>>,
    /// Market times come in order and the report delay is constant, so reports are due in the order made.
    reports: VecDeque<(Ts, Report)>,
}

/// What a market leaves at the end of a run.
pub struct Record {
    /// By id. An order that had not reached the market is `EndOfRun` with `arrived` in the future.
    pub orders: Vec<OrderRecord>,
    /// In the order they happened.
    pub fills: Vec<Fill>,
    pub quote_reached_limit: u64,
}

impl SimBroker {
    /// `bars`: `None` where only ticks may fill.
    pub fn new(names: &[Name], delays: Delays, rules: FillRules, bars: Option<BarRule>) -> SimBroker {
        SimBroker {
            delays,
            rules,
            active: names.iter().map(|n| n.t_active).collect(),
            bars,
            closed_hours: false,
            over: false,
            opened: Ts::MIN,
            closes: Vec::new(),
            open: Vec::new(),
            exits: HashMap::new(),
            touched: Vec::new(),
            for_part: Vec::new(),
            orders: Vec::new(),
            left: Vec::new(),
            closed: Vec::new(),
            reached: Vec::new(),
            fills: Vec::new(),
            quote_reached_limit: 0,
            syms: names.iter().map(|_| SymState::default()).collect(),
            arrivals: VecDeque::new(),
            expiries: BinaryHeap::new(),
            reports: VecDeque::new(),
        }
    }

    /// Orders still open end with `EndOfRun` at `end`.
    pub fn finish(mut self, end: Ts) -> Record {
        for (o, _) in self.orders.iter_mut().zip(&self.closed).filter(|(_, closed)| !**closed) {
            o.done = Done::EndOfRun;
            o.ended = end;
        }
        Record { orders: self.orders, fills: self.fills, quote_reached_limit: self.quote_reached_limit }
    }

    fn record(&mut self, id: OrderId, order: NewOrder, now: Ts, arrived: Ts) {
        assert_eq!(id as usize, self.orders.len() + 1, "order ids count up from 1");
        self.orders.push(OrderRecord { id, order, decided: now, arrived, filled: 0, done: Done::EndOfRun, ended: 0 });
        self.left.push(order.qty);
        self.closed.push(false);
        self.reached.push(false);
        self.for_part.push(0.0);
        self.closes.push(None);
        self.open.push(0);
    }

    /// What the order can still fill.
    fn can(&self, id: OrderId) -> u32 {
        let left = self.left[Self::idx(id)];
        self.closes[Self::idx(id)].map_or(left, |p| left.min(self.open[Self::idx(p)]))
    }

    /// Ends the exits that have nothing left to close.
    fn settle(&mut self, now: Ts) {
        while let Some(p) = self.touched.pop() {
            if self.open[Self::idx(p)] == 0 && self.closed[Self::idx(p)] {
                for id in self.exits.remove(&p).unwrap_or_default() {
                    if !self.closed[Self::idx(id)] {
                        self.close(id, Done::NothingLeft, now);
                    }
                }
            }
        }
    }

    fn travel(&self) -> Ts {
        self.delays.decide + self.delays.order
    }

    fn arrived(&self) -> Option<(Ts, u8)> {
        self.arrivals.front().map(|a| (a.0, ARRIVE))
    }

    fn run_out(&self) -> Option<(Ts, u8)> {
        self.expiries.peek().map(|Reverse((t, _))| (*t, EXPIRE))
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
            OrderKind::AtClose if !self.over => self.syms[o.sym as usize].at_close.push(id),
            OrderKind::AtClose => self.close(id, Done::NoQuote, now),
            OrderKind::Market if self.half_spread().is_some() => self.syms[o.sym as usize].waiting.push(id),
            OrderKind::Stop { until, .. } => {
                self.syms[o.sym as usize].resting.push(id);
                self.expiries.push(Reverse((until.max(now), id)));
            }
            OrderKind::Market => self.at_market(id, o, tradeable, now),
            OrderKind::Limit { price, ttl } => self.rest(id, o, price, now + ttl, tradeable.ok(), now),
            OrderKind::Till { price, until, .. } => self.rest(id, o, price, until, tradeable.ok().filter(|_| self.works(&o)), now),
        }
    }

    /// A market order meets the quote in force.
    fn at_market(&mut self, id: OrderId, o: NewOrder, tradeable: Result<Quote, Done>, now: Ts) {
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

    /// Takes what is on offer within the limit and leaves the rest waiting.
    fn rest(&mut self, id: OrderId, o: NewOrder, price: f64, until: Ts, quote: Option<Quote>, now: Ts) {
        if let Some(q) = quote.filter(|q| reaches(o.side, price, q)) {
            self.take(id, &q, now);
        }
        if self.left[Self::idx(id)] == 0 {
            self.close(id, Done::Filled, now);
        } else {
            self.syms[o.sym as usize].resting.push(id);
            self.expiries.push(Reverse((until.max(now), id)));
        }
    }

    /// Whether the order is in its hours.
    fn works(&self, o: &NewOrder) -> bool {
        match o.kind {
            OrderKind::Till { hours: Hours::Regular, .. } | OrderKind::Stop { hours: Hours::Regular, .. } => !self.closed_hours,
            OrderKind::Till { hours: Hours::All, .. } | OrderKind::Stop { hours: Hours::All, .. } | OrderKind::Limit { .. } | OrderKind::Market | OrderKind::AtClose => true,
        }
    }

    /// A split, a new ticker or the end of a stock: its orders are gone, its last quote is no price any more.
    fn remove(&mut self, sym: SymId, now: Ts) {
        let s = &mut self.syms[sym as usize];
        s.in_force = InForce::Nothing;
        s.offer = None;
        s.last_valid = None;
        let ids: Vec<OrderId> = s.resting.iter().chain(&s.waiting).chain(&s.at_close).copied().collect();
        for id in ids {
            self.close(id, Done::Removed, now);
        }
    }

    fn half_spread(&self) -> Option<f64> {
        self.bars.and_then(|b| b.market)
    }

    /// Market orders that were there when the minute began get its opening price.
    fn at_next_minute(&mut self, b: &Bar, rule: BarRule, half: f64) {
        if self.closed_hours {
            return;
        }
        self.syms[b.sym as usize].last_price = Some(b.close);
        let mut taken = [0; 2]; // of the shares for buyers and for sellers
        for id in self.syms[b.sym as usize].waiting.clone() {
            let o = &self.orders[Self::idx(id)];
            if o.arrived > b.began() + AT_ONCE {
                continue;
            }
            let (side, k) = (o.order.side, (o.order.side == Side::Sell) as usize);
            let share = if side == Side::Buy { rule.buy.share } else { rule.sell.share };
            let n = self.can(id).min((share * b.volume) as u32 - taken[k]);
            if n > 0 {
                taken[k] += n;
                self.fill(id, n, worse(side, b.open, half), b.ts, None, Role::Took);
                if self.left[Self::idx(id)] == 0 {
                    self.close(id, Done::Filled, b.ts);
                }
            }
        }
        for id in self.syms[b.sym as usize].resting.clone() {
            self.stop_in_minute(id, b, rule, half, &mut taken);
        }
    }

    /// A stop meets a minute (`BarRule`). What the minute has no shares for goes on as a market order.
    fn stop_in_minute(&mut self, id: OrderId, b: &Bar, rule: BarRule, half: f64, taken: &mut [u32; 2]) {
        let i = Self::idx(id);
        let (o, arrived) = (self.orders[i].order, self.orders[i].arrived);
        let OrderKind::Stop { price, .. } = o.kind else { return };
        if arrived > b.began() + AT_ONCE || self.can(id) == 0 || !(through(o.side, b.low, price) || through(o.side, b.high, price)) {
            return;
        }
        let gap = through(o.side, b.open, price);
        if !gap && self.opens_beyond_limit(id, b) {
            return;
        }
        let k = (o.side == Side::Sell) as usize;
        let share = if o.side == Side::Buy { rule.buy.share } else { rule.sell.share };
        let n = self.can(id).min(((share * b.volume) as u32).saturating_sub(taken[k]));
        if n > 0 {
            taken[k] += n;
            self.fill(id, n, worse(o.side, if gap { b.open } else { price }, half), b.ts, None, Role::Took);
        }
        if self.left[i] == 0 {
            self.close(id, Done::Filled, b.ts);
        } else {
            let s = &mut self.syms[b.sym as usize];
            s.resting.retain(|&x| x != id);
            s.waiting.push(id);
        }
    }

    /// Whether another exit of the same order has a limit that the minute already opens beyond.
    fn opens_beyond_limit(&self, id: OrderId, b: &Bar) -> bool {
        let Some(others) = self.closes[Self::idx(id)].and_then(|p| self.exits.get(&p)) else { return false };
        others.iter().any(|&x| {
            let (r, i) = (&self.orders[Self::idx(x)], Self::idx(x));
            let beyond = |limit: f64| if r.order.side == Side::Buy { b.open < limit - EPS } else { b.open > limit + EPS };
            !self.closed[i] && r.arrived <= b.began() && r.order.kind.limit().is_some_and(beyond)
        })
    }

    /// The end of regular trading. On bars, orders for the close get the last price now, and market orders that found no minute end; on ticks the former wait for the auction.
    fn at_the_close(&mut self, now: Ts) {
        let bars = self.half_spread();
        for sym in 0..self.syms.len() {
            let price = self.syms[sym].last_price;
            for id in self.syms[sym].at_close.clone() {
                match (price, bars) {
                    (None, _) => self.close(id, Done::NoQuote, now),
                    // a closing price has no spread; the run says what it costs
                    (Some(p), Some(half)) => self.fill_at_close(id, worse(self.orders[Self::idx(id)].order.side, p, half), now),
                    (Some(_), None) => self.expiries.push(Reverse((now + AUCTION, id))),
                }
            }
            if bars.is_some() {
                for id in std::mem::take(&mut self.syms[sym].waiting) {
                    self.close(id, Done::Expired, now);
                }
            }
        }
    }

    /// One closing auction, one price: for every order it had the shares for. A smaller one is another exchange's.
    fn at_the_auction(&mut self, t: &Trade) {
        for id in self.syms[t.sym as usize].at_close.clone() {
            if self.can(id) <= t.size {
                self.fill_at_close(id, t.price, t.ts);
            }
        }
    }

    fn fill_at_close(&mut self, id: OrderId, price: f64, now: Ts) {
        let n = self.can(id);
        if n > 0 {
            self.fill(id, n, price, now, None, Role::Took);
        }
        self.close(id, if self.left[Self::idx(id)] == 0 { Done::Filled } else { Done::NothingLeft }, now);
    }

    fn on_bar(&mut self, b: &Bar, rule: BarRule) {
        if let Some(half) = rule.market {
            self.at_next_minute(b, rule, half);
        }
        let began = b.began();
        let dollars = b.vwap * b.volume;
        let mut taken = [0.0; 2]; // of the buyers' and of the sellers' dollars, by the orders before
        let resting = self.syms[b.sym as usize].resting.clone();
        for id in resting {
            let i = Self::idx(id);
            let (o, arrived) = (self.orders[i].order, self.orders[i].arrived);
            let Some(limit) = o.kind.limit() else { continue };
            if arrived > began || !self.works(&o) {
                continue;
            }
            // what lies beyond the limit, and the bar's end that is nearest to it
            let (beyond, near) = match o.side {
                Side::Buy => (limit - b.low, b.high),
                Side::Sell => (b.high - limit, b.low),
            };
            if beyond <= EPS {
                continue;
            }
            let wide = b.high - b.low;
            let part = if wide > EPS { (beyond / wide).min(1.0) } else { 1.0 };
            let rule = if o.side == Side::Buy { rule.buy } else { rule.sell };
            if rule.whole && part < 1.0 {
                continue;
            }
            let gap = match o.side {
                Side::Buy => near < limit - EPS,
                Side::Sell => near > limit + EPS,
            };
            let at_open = gap && began == self.opened && arrived < self.opened;
            let (price, role) = match at_open {
                true => (if rule.limit_only { limit } else { near }, self.at_opening()),
                false => (limit, Role::Waited),
            };
            let used = &mut taken[(o.side == Side::Sell) as usize];
            let ours = (rule.share * dollars * part - *used).clamp(0.0, self.can(id) as f64 * price);
            *used += ours;
            let money = self.for_part[i] + ours;
            let n = self.can(id).min((money / price + 1e-9) as u32);
            self.for_part[i] = (money - n as f64 * price).max(0.0);
            if n > 0 {
                let quote = self.syms[b.sym as usize].last_valid;
                self.fill(id, n, price, b.ts, quote, role);
                if self.left[i] == 0 {
                    self.close(id, Done::Filled, b.ts);
                }
            }
        }
    }

    /// Whether the order waited for the open and meets the market now, in the opening minute: a quote beyond its limit is an opening beyond it.
    fn meets_opening(&self, i: usize, now: Ts) -> bool {
        self.bars.is_some() && self.orders[i].arrived < self.opened && now < self.opened + MINUTE
    }

    fn at_opening(&self) -> Role {
        if self.bars.is_some_and(|b| b.opening_waits) { Role::Waited } else { Role::Took }
    }

    /// `BarShare::limit_only` of this side.
    fn pays_limit_only(&self, side: Side) -> bool {
        self.bars.is_some_and(|b| if side == Side::Buy { b.buy.limit_only } else { b.sell.limit_only })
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
        let can = self.can(id);
        let (bid, ask) = self.syms[o.sym as usize].offer.as_mut().expect("a valid quote in force has an offer");
        let (offer, price) = match o.side {
            Side::Buy => (ask, q.ask),
            Side::Sell => (bid, q.bid),
        };
        let n = can.min(offer.left);
        if n > 0 {
            offer.left -= n;
            self.fill(id, n, price, now, Some(*q), Role::Took);
        }
    }

    /// Stops that a print reaches become market orders.
    fn stops_at(&mut self, t: &Trade) {
        let met = |&id: &OrderId| {
            let o = self.orders[Self::idx(id)].order;
            matches!(o.kind, OrderKind::Stop { price, .. } if through(o.side, t.price, price)) && self.works(&o) && self.can(id) > 0
        };
        let met: Vec<OrderId> = self.syms[t.sym as usize].resting.iter().copied().filter(met).collect();
        for id in met {
            self.syms[t.sym as usize].resting.retain(|&x| x != id);
            self.at_market(id, self.orders[Self::idx(id)].order, self.tradeable(t.sym, t.ts), t.ts);
        }
    }

    fn fill(&mut self, id: OrderId, qty: u32, price: f64, now: Ts, quote: Option<Quote>, role: Role) {
        let i = Self::idx(id);
        let o = &mut self.orders[i];
        self.left[i] -= qty;
        o.filled += qty;
        match self.closes[i] {
            Some(p) => {
                self.open[Self::idx(p)] -= qty;
                self.touched.push(p);
            }
            None => self.open[i] += qty,
        }
        let f = Fill { order: id, sym: o.order.sym, side: o.order.side, qty, price, ts: now, quote, role };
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
            s.at_close.retain(|&x| x != id);
        }
        if self.closes[i].is_none() && self.exits.contains_key(&id) {
            self.touched.push(id);
        }
        self.reports.push_back((now + self.delays.report, Report::Done { order: id, filled, why }));
    }
}

impl Broker for SimBroker {
    fn send(&mut self, id: OrderId, order: NewOrder, now: Ts) {
        let ok = order.qty > 0 && self.active.get(order.sym as usize).is_some_and(|&t| now >= t);
        let arrived = if ok { now + self.travel() } else { now };
        self.record(id, order, now, arrived);
        if ok {
            self.arrivals.push_back((arrived, Arrival::Order(id)));
        } else {
            self.close(id, Done::Rejected, now);
        }
    }

    fn send_exit(&mut self, id: OrderId, parent: OrderId, order: NewOrder, now: Ts) {
        let of = self.orders.get((parent as usize).wrapping_sub(1)).map(|p| p.order);
        let fits = of.is_some_and(|p| p.sym == order.sym && p.side != order.side) && self.closes[Self::idx(parent)].is_none();
        self.send(id, if fits { order } else { NewOrder { qty: 0, ..order } }, now);
        if fits && self.closed[Self::idx(id)] {
            return;
        }
        if fits {
            self.closes[Self::idx(id)] = Some(parent);
            self.exits.entry(parent).or_default().push(id);
        }
    }

    fn refuse(&mut self, id: OrderId, order: NewOrder, why: Refusal, now: Ts) {
        self.record(id, order, now, now);
        self.close(id, Done::Refused(why), now);
    }

    fn cancel(&mut self, id: OrderId, now: Ts) {
        self.arrivals.push_back((now + self.travel(), Arrival::Cancel(id)));
    }

    fn next_report(&self) -> Option<Ts> {
        self.reports.front().map(|r| r.0)
    }

    fn take_report(&mut self) -> Option<Report> {
        self.reports.pop_front().map(|r| r.1)
    }

    fn next_step(&self) -> Option<(Ts, u8)> {
        match (self.arrived(), self.run_out()) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    fn step(&mut self) {
        let Some(due) = self.next_step() else { return };
        if self.arrived() == Some(due) {
            match self.arrivals.pop_front() {
                // an exit can end on its way
                Some((now, Arrival::Order(id))) if self.is_open(id) => {
                    self.arrive(id, now);
                    // its order may have ended before it came
                    self.touched.extend(self.closes[Self::idx(id)]);
                    self.settle(now);
                }
                Some((now, Arrival::Cancel(id))) if self.is_open(id) => {
                    self.close(id, Done::Cancelled, now);
                    self.settle(now);
                }
                Some(_) | None => {}
            }
        } else if let Some(Reverse((now, id))) = self.expiries.pop() {
            if self.is_open(id) {
                let o = self.orders[Self::idx(id)].order;
                match self.syms[o.sym as usize].last_price {
                    Some(price) if o.kind == OrderKind::AtClose => self.fill_at_close(id, price, now),
                    Some(_) | None => self.close(id, Done::Expired, now),
                }
                self.settle(now);
            }
        }
    }

    fn on_market(&mut self, e: &Event) {
        self.meet(e);
        if !self.touched.is_empty() {
            self.settle(e.ts());
        }
    }
}

impl SimBroker {
    fn meet(&mut self, e: &Event) {
        match *e {
            Event::Bar(b) => {
                if let Some(rule) = self.bars {
                    self.on_bar(&b, rule);
                }
            }
            Event::Phase { ts, phase } => match phase {
                Phase::Day => {
                    (self.closed_hours, self.over) = (true, false);
                    for s in &mut self.syms {
                        s.last_price = None;
                        s.in_force = InForce::Nothing;
                        s.offer = None;
                    }
                }
                Phase::Open => {
                    (self.closed_hours, self.over) = (false, false);
                    self.opened = ts;
                }
                Phase::Close => {
                    (self.closed_hours, self.over) = (true, true);
                    self.at_the_close(ts);
                }
            },
            Event::Split { ts, sym, .. } | Event::Gone { ts, sym, .. } => self.remove(sym, ts),
            Event::Dividend { .. } => {}
            Event::Halt { sym, .. } => {
                let s = &mut self.syms[sym as usize];
                s.halted = true;
                s.in_force = InForce::Nothing;
                s.offer = None;
            }
            Event::Resume { sym, .. } => self.syms[sym as usize].halted = false,
            Event::Stop { .. } => {}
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
                    let Some(price) = o.kind.limit().filter(|_| self.works(&o)) else { continue };
                    let reaches = reaches(o.side, price, &q);
                    if reaches && !self.reached[i] {
                        self.reached[i] = true;
                        self.quote_reached_limit += 1;
                    }
                    if reaches && self.rules.limit == LimitRule::MiddleOrQuote {
                        let can = self.can(id);
                        let (bid, ask) = self.syms[q.sym as usize].offer.as_mut().expect("a valid quote in force has an offer");
                        let (offer, far) = if o.side == Side::Buy { (ask, q.ask) } else { (bid, q.bid) };
                        let n = can.min(offer.left);
                        if n > 0 {
                            offer.left -= n;
                            let (price, role) = match self.meets_opening(i, q.ts) {
                                true => (if self.pays_limit_only(o.side) { price } else { far }, self.at_opening()),
                                false => (price, Role::Waited),
                            };
                            self.fill(id, n, price, q.ts, Some(q), role);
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
                if t.class == TradeClass::Closing && self.over {
                    self.at_the_auction(&t);
                }
                if t.class.sets_last() && !self.closed_hours && self.half_spread().is_none() {
                    self.syms[t.sym as usize].last_price = Some(t.price);
                }
                let s = &self.syms[t.sym as usize];
                if !t.class.at_market() || s.halted || s.resting.is_empty() {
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
                    let Some(price) = o.kind.limit().filter(|_| self.works(&o)) else { continue };
                    if !accepts(self.rules.limit, o.side, price, &t) {
                        continue;
                    }
                    let n = print_left.min(self.can(id));
                    if n == 0 {
                        continue;
                    }
                    print_left -= n;
                    self.fill(id, n, price, t.ts, quote, Role::Waited);
                    if self.left[i] == 0 {
                        self.close(id, Done::Filled, t.ts);
                    }
                }
                resting.retain(|&id| !self.closed[Self::idx(id)]);
                self.syms[t.sym as usize].resting = resting;
                if t.class.sets_last() {
                    self.stops_at(&t);
                }
            }
        }
    }
}

/// Whether a trade at `at` sets off a stop at `price`.
fn through(side: Side, at: f64, price: f64) -> bool {
    match side {
        Side::Buy => at >= price - EPS,
        Side::Sell => at <= price + EPS,
    }
}

fn worse(side: Side, price: f64, half: f64) -> f64 {
    match side {
        Side::Buy => price * (1.0 + half),
        Side::Sell => price * (1.0 - half),
    }
}

/// Does the far side of a quote reach the limit?
fn reaches(side: Side, limit: f64, q: &Quote) -> bool {
    match side {
        Side::Buy => q.ask <= limit + EPS,
        Side::Sell => q.bid >= limit - EPS,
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
