//! One account for one or more strategies: cash, positions, open orders, and the limits every order must pass.
//! Accounts know nothing of each other; what holds over several of them is in `house`.
//!
//! **Money.** Cash is never below nothing: a purchase sets aside its shares at its limit and the most its fees can be,
//! until it is filled or ended. The money of a sale can be used at once (a margin account that borrows nothing).
//! **Strategies.** A position belongs to one strategy. Each strategy may use up to its share of the account; the shares may add up to
//! more than all of it, so that one uses what another leaves free. Two strategies may hold the same stock, in the same direction only: at
//! the broker opposite positions would cancel. A strategy is long only unless [`Account::with_shorts`] says otherwise.
//! **Shorts.** What a short sale brings stays as a pledge, and own money beside it ([`Shorts`]), both by the last ask; so free money shrinks while the price rises.
//! Below nothing the account opens nothing more (`Stop::NoMargin`, over by itself). A broker would buy back then; that is not modelled.
//! **Opening and closing.** An order opens or adds to a position, or closes one; never both. Limits, stops and money are for the first kind; the second needs only
//! the shares, and they are promised to one order alone. Exits of the same order (`Ask::closes`) share what that order has filled.
//! **Market orders** and triggered stops have no worst price: money is set aside for `Limits::market_room` beyond the last one. What they cost beyond that is still booked.
//! **Limits** hold in backtests as in use, and a refusal has a reason that is an answer to the strategy, not an error.
//! **Stops** refuse what opens a position, a purchase or a short sale, and leave everything else as it is: what is open stays, positions can still be closed. Every reason that begins or ends is told once
//! ([`Account::alerts`]). One that began ends only by [`Account::resume`], also the loss of a day.
//! An order counts until the broker says that it has ended, also while its fate is unknown.
//!
//! No clock and no files in here: time comes in with the call, what was booked goes out as [`Booked`].
use crate::fees::{at_most, Bill, Role, Schedule, Trade};
use crate::types::{Side, Ts, SEC};
use crate::units::{Price, Scale, Shares, StockId, Usd};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct StrategyId(pub u16);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Ticket(pub u64);

/// What a strategy wants.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ask {
    pub strategy: StrategyId,
    pub stock: StockId,
    pub side: Side,
    pub shares: Shares,
    pub at: At,
    /// Trading days on which it can be filled: the least fee is due on each.
    pub days: u32,
    /// The order whose fills it closes, beside other exits of the same.
    pub closes: Option<Ticket>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum At {
    /// The worst price accepted.
    Limit(Price),
    /// Now or at the close.
    Market,
    /// At the market once this price has traded.
    Stop(Price),
}

/// What a strategy may do, as its author states it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Long,
    Short,
    Both,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Way {
    Long,
    Short,
}

impl Way {
    pub fn opens(self) -> Side {
        match self {
            Way::Long => Side::Buy,
            Way::Short => Side::Sell,
        }
    }
    pub fn closes(self) -> Side {
        match self {
            Way::Long => Side::Sell,
            Way::Short => Side::Buy,
        }
    }
    fn opened_by(side: Side) -> Way {
        match side {
            Side::Buy => Way::Long,
            Side::Sell => Way::Short,
        }
    }
}

/// What a short position costs and ties up. The broker's own numbers, with their source beside the config that gives them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shorts {
    /// Own money beside what the sale brought: this part of the value.
    pub own: f64,
    /// But all of the value of a share that is worth less than this, and at least this much for a dearer one.
    pub own_all_to: Usd,
    /// And at least so much a share.
    pub own_a_share: Usd,
    /// Borrowing, for each trading day on which it is still held at the beginning, as a part of the value.
    pub night: f64,
    /// Borrowing for the day of the sale, as a part of what was sold; it is in the fee of the sale. Nothing at a broker that charges settled positions only.
    pub first_day: f64,
}

impl Shorts {
    fn ties(&self, shares: Shares, value: Usd) -> Usd {
        let n = shares.count() as f64;
        value.part(self.own).max(value.min(self.own_all_to.part(n))).max(self.own_a_share.part(n))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Refusal {
    NoShares,
    UnknownStrategy,
    /// No price of this stock has been seen, so nothing can be checked.
    NoPrice,
    /// The limit of a purchase is too far above the last price, or that of a sale too far below it.
    FarFromPrice,
    TooManyOrders,
    OrderTooLarge,
    StockFull,
    StrategyFull,
    NoCash,
    /// More than the strategy holds, less what its open closing orders will take.
    NotHeld,
    Stopped(Stop),
    /// It could trade with an open order of our own, in this account or another.
    MeetsOwnOrder,
    /// Over all accounts, more than the share allowed of what the stock usually trades.
    AllAccountsFull,
    UnknownAccount,
    /// A strategy of the account holds or orders the stock in the other direction.
    OtherDirection,
    /// A market order or a stop, and `Limits::market_room` does not say what to set aside.
    NeedsLimit,
    /// The order that it should close is none of this strategy's on the other side, or nothing of it is left.
    NoExits,
    /// The limit is not a price.
    BadLimit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Stop {
    ByHand,
    /// Prices are missing or late.
    NoPrices,
    /// The broker's orders or positions are not ours.
    BrokerDiffers,
    LossLimit,
    /// The free money is below nothing, because shorts went up.
    NoMargin,
}

/// A stop began, or ended (`on` false).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Alert {
    pub why: Stop,
    pub on: bool,
}

/// What the broker says that an account has.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Statement {
    /// Orders that can still fill, with the shares left.
    pub open: BTreeMap<Ticket, Shares>,
    /// Shares held; below nothing: sold short.
    pub held: BTreeMap<StockId, i64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Difference {
    /// Open at the broker, not with us.
    UnknownOrder(Ticket),
    /// We know of fills that the broker does not.
    LessFilled { ticket: Ticket, broker: Shares, ours: Shares },
    /// The broker has shares, or lacks them, that no order explains: it should have from `least` to `most`.
    Held { stock: StockId, broker: i64, least: i64, most: i64 },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Limits {
    /// Largest purchase, as a share of the account.
    pub order: f64,
    /// Most in one stock over all strategies, open purchases included.
    pub stock: f64,
    /// Farthest a limit may be on the wrong side of the last price, as a share of it.
    pub from_price: f64,
    pub orders_a_minute: usize,
    /// How much beyond the last price a market order may be filled, as a share of it: for that much money is set aside. `None`: only limits are taken.
    pub market_room: Option<f64>,
    /// Purchases stop when the account is worth less than this share of what it was at the start of the day.
    pub day_loss: Option<f64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Position {
    pub way: Way,
    pub shares: Shares,
    /// What was paid for the shares still held, or got for those sold short, fees not included.
    pub cost: Usd,
}

/// One change of cash or shares, for the journal and the results.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Booked {
    pub ticket: Ticket,
    pub strategy: StrategyId,
    pub stock: StockId,
    pub side: Side,
    pub shares: Shares,
    pub price: Price,
    pub fee: Usd,
}

/// Money that came without a trade, or went (below nothing).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Paid {
    pub strategy: StrategyId,
    pub stock: StockId,
    /// Shares that this pays for; a fraction of one after a reverse split.
    pub shares: f64,
    pub usd: Usd,
    pub why: PaidFor,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaidFor {
    Fraction,
    Dividend,
    Ended,
    /// Borrowed shares, a night.
    Borrow,
}

/// A report that does not fit the books. Nothing is changed; the caller stops purchases and asks the broker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mismatch {
    UnknownTicket(Ticket),
    MoreThanOrdered(Ticket),
    /// A closing order took more than there is.
    MoreThanHeld(Ticket),
    WorseThanLimit(Ticket),
    /// A fill whose price is none.
    NoPrice(Ticket),
}

struct Open {
    ask: Ask,
    way: Way,
    opens: bool,
    left: Shares,
    /// What a share is counted at until it is filled.
    price: Price,
    /// Money kept for what is left of an opening order, fees included.
    aside: Usd,
    /// The part of `aside` that is for fees.
    for_fees: Usd,
    today: Bill,
}

#[derive(Clone, Copy)]
struct Seen {
    bid: Price,
    ask: Price,
}

struct Lot {
    of: (StockId, StrategyId),
    left: Shares,
}

/// What an order that passed its checks keeps.
struct Kept {
    way: Way,
    opens: bool,
    price: Price,
    aside: Usd,
    for_fees: Usd,
}

pub struct Account {
    cash: Usd,
    schedule: Schedule,
    limits: Limits,
    /// Largest share of the account each strategy may use.
    may_use: BTreeMap<StrategyId, f64>,
    held: BTreeMap<(StockId, StrategyId), Position>,
    open: BTreeMap<Ticket, Open>,
    last: BTreeMap<StockId, Seen>,
    shorts: Option<Shorts>,
    /// Those not named are long only.
    may: BTreeMap<StrategyId, Direction>,
    /// Of each opening order, what it filled and no exit of it has closed.
    lots: BTreeMap<Ticket, Lot>,
    stops: BTreeSet<Stop>,
    /// Not yet told.
    alerts: Vec<Alert>,
    sent: VecDeque<Ts>,
    next: u64,
    at_day_start: Usd,
}

fn schedule_side(side: Side) -> Trade {
    match side {
        Side::Buy => Trade::Buy,
        Side::Sell => Trade::Sale,
    }
}

impl Account {
    pub fn new(cash: Usd, schedule: Schedule, limits: Limits, may_use: BTreeMap<StrategyId, f64>) -> Account {
        assert!(cash >= Usd::ZERO, "an account starts with money, not with a debt");
        Account {
            cash,
            schedule,
            limits,
            may_use,
            held: BTreeMap::new(),
            open: BTreeMap::new(),
            last: BTreeMap::new(),
            shorts: None,
            may: BTreeMap::new(),
            lots: BTreeMap::new(),
            stops: BTreeSet::new(),
            alerts: Vec::new(),
            sent: VecDeque::new(),
            next: 1,
            at_day_start: cash,
        }
    }

    /// Lets strategies sell short.
    pub fn with_shorts(mut self, shorts: Shorts, may: BTreeMap<StrategyId, Direction>) -> Account {
        (self.shorts, self.may) = (Some(shorts), may);
        self
    }

    pub fn directions(&self) -> impl Iterator<Item = (StrategyId, Direction)> + '_ {
        self.may_use.keys().map(|&s| (s, self.direction(s)))
    }

    fn direction(&self, strategy: StrategyId) -> Direction {
        self.may.get(&strategy).copied().unwrap_or(Direction::Long)
    }

    pub fn position(&self, strategy: StrategyId, stock: StockId) -> Option<Position> {
        self.held.get(&(stock, strategy)).copied()
    }

    /// All money, that of open orders included.
    pub fn cash(&self) -> Usd {
        self.cash
    }

    /// Money that no open order and no short needs.
    pub fn free(&self) -> Usd {
        let free = self.cash - self.open.values().map(|o| o.aside).sum();
        let Some(rules) = self.shorts else { return free };
        let short = self.held.iter().filter(|(_, p)| p.way == Way::Short);
        free - short.map(|(&k, p)| self.value(k) + rules.ties(p.shares, self.value(k))).sum()
    }

    /// What a purchase sets aside.
    pub fn needs(&self, shares: Shares, limit: Price, days: u32) -> Usd {
        let value = shares.at(limit);
        value + at_most(self.schedule, Trade::Buy, shares, value, days)
    }

    /// The most shares that this strategy could sell short now with an order for this day, by money and limits. Nothing while the account is stopped, or before a price is known.
    pub fn most_short(&self, strategy: StrategyId, stock: StockId) -> Shares {
        let (Some(last), Some(&may_use), Some(rules)) = (self.last.get(&stock), self.may_use.get(&strategy), self.shorts) else { return Shares::ZERO };
        if self.stopped() || self.direction(strategy) == Direction::Long {
            return Shares::ZERO;
        }
        let (one, worth) = (Shares::new(1).at(last.ask), self.worth());
        let room = worth.part(self.limits.order).min(worth.part(self.limits.stock) - self.in_stock(stock)).min(worth.part(may_use) - self.used(|_, x| x == strategy));
        let whole = |x: f64| Shares::new(x.max(0.0) as u64); // cut off, never up
        let by_limits = whole(room.dollars() / one.dollars());
        let tied = rules.ties(Shares::new(1), one).dollars();
        let without_fees = whole(self.free().dollars() / tied);
        let fees = self.sale_costs(without_fees, without_fees.at(last.ask), 1);
        whole((self.free() - fees).dollars() / tied).min(by_limits)
    }

    /// The most that fees and borrowing of a short sale can be.
    fn sale_costs(&self, shares: Shares, value: Usd, days: u32) -> Usd {
        at_most(self.schedule, Trade::Sale, shares, value, days) + value.part(self.shorts.map_or(0.0, |s| s.first_day))
    }

    /// Cash and all positions at their last prices. A stock never seen since it was bought counts at its cost.
    pub fn worth(&self) -> Usd {
        self.held.iter().fold(self.cash, |sum, (&k, p)| match p.way {
            Way::Long => sum + self.value(k),
            Way::Short => sum - self.value(k),
        })
    }

    /// Dollars in a stock over all strategies, long or short: held, and ordered.
    pub fn in_stock(&self, stock: StockId) -> Usd {
        self.used(|s, _| s == stock)
    }

    /// The best price among the orders of one side that rest in a stock, but for one: what an order from outside would meet first.
    pub fn best(&self, stock: StockId, side: Side, but: Option<Ticket>) -> Option<Price> {
        let limits = self.open.iter().filter(|(t, o)| o.ask.stock == stock && o.ask.side == side && Some(**t) != but).filter_map(|(_, o)| match o.ask.at {
            At::Limit(p) => Some(p),
            At::Market | At::Stop(_) => None,
        });
        match side {
            Side::Buy => limits.max(),
            Side::Sell => limits.min(),
        }
    }

    /// The worst price that an order can get. `None`: for a market order that cannot be said.
    pub fn reaches(&self, ask: &Ask) -> Option<Price> {
        let beyond = |p: Price| {
            let room = self.limits.market_room?;
            Price::new(p.dollars() * if ask.side == Side::Buy { 1.0 + room } else { 1.0 - room })
        };
        let last = self.last.get(&ask.stock).map(|s| if ask.side == Side::Buy { s.ask } else { s.bid });
        match ask.at {
            At::Limit(p) => Some(p),
            At::Market => beyond(last?),
            At::Stop(p) => beyond(match ask.side {
                Side::Buy => p.max(last?),
                Side::Sell => p.min(last?),
            }),
        }
    }

    /// Without its sign. A long position is worth the bid, a short one costs the ask.
    fn value(&self, key: (StockId, StrategyId)) -> Usd {
        let p = &self.held[&key];
        self.last.get(&key.0).map_or(p.cost, |x| p.shares.at(if p.way == Way::Long { x.bid } else { x.ask }))
    }

    /// What is held and ordered, of the positions and opening orders that `which` picks.
    fn used(&self, which: impl Fn(StockId, StrategyId) -> bool) -> Usd {
        let held: Usd = self.held.keys().filter(|k| which(k.0, k.1)).map(|&k| self.value(k)).sum();
        held + self.open.values().filter(|o| which(o.ask.stock, o.ask.strategy)).map(|o| match o.way {
            Way::Long => o.aside,
            Way::Short if o.opens => o.left.at(o.price),
            Way::Short => Usd::ZERO,
        }).sum()
    }

    /// One price for both sides, from a trade or a bar.
    pub fn see(&mut self, stock: StockId, price: Price) {
        self.see_quote(stock, price, price);
    }

    pub fn see_quote(&mut self, stock: StockId, bid: Price, ask: Price) {
        self.last.insert(stock, Seen { bid, ask });
        self.margin();
        if self.limits.day_loss.is_some_and(|x| self.worth() < self.at_day_start.part(1.0 - x)) {
            self.stop(Stop::LossLimit);
        }
    }

    fn margin(&mut self) {
        let short = self.shorts.is_some() && self.held.values().any(|p| p.way == Way::Short);
        if short && self.free() < Usd::ZERO {
            self.stop(Stop::NoMargin);
        } else if self.shorts.is_some() {
            self.resume(Stop::NoMargin);
        }
    }

    pub fn stop(&mut self, why: Stop) {
        if self.stops.insert(why) {
            self.alerts.push(Alert { why, on: true });
        }
    }

    /// Ends one reason; the others still hold.
    pub fn resume(&mut self, why: Stop) {
        if self.stops.remove(&why) {
            self.alerts.push(Alert { why, on: false });
        }
    }

    pub fn stopped(&self) -> bool {
        !self.stops.is_empty()
    }

    /// The stops that began or ended since the last call, in order.
    pub fn alerts(&mut self) -> Vec<Alert> {
        std::mem::take(&mut self.alerts)
    }

    /// Where the broker's statement cannot be ours. A fill or an end that we have not heard of yet explains a difference: of an order that the broker still has open, the
    /// shares it has filled more than we know; of one it has no longer, anything from none to all that was left.
    pub fn differences(&self, said: &Statement) -> Vec<Difference> {
        let mut out = Vec::new();
        for (&ticket, &left) in &said.open {
            match self.open.get(&ticket) {
                None => out.push(Difference::UnknownOrder(ticket)),
                Some(o) if left > o.left => out.push(Difference::LessFilled { ticket, broker: left, ours: o.left }),
                Some(_) => {}
            }
        }
        let held = self.held.keys().map(|k| k.0);
        let stocks: BTreeSet<StockId> = held.chain(self.open.values().map(|o| o.ask.stock)).chain(said.held.keys().copied()).collect();
        for stock in stocks {
            let signed = |p: &Position| if p.way == Way::Long { p.shares.count() as i64 } else { -(p.shares.count() as i64) };
            let ours = self.held.iter().filter(|(k, _)| k.0 == stock).map(|(_, p)| signed(p)).sum::<i64>();
            let (mut least, mut most) = (ours, ours);
            for (ticket, o) in self.open.iter().filter(|(_, o)| o.ask.stock == stock) {
                let ours = o.left.count() as i64;
                let (sure, may) = said.open.get(ticket).map_or((0, ours), |left| (ours - left.count() as i64, ours - left.count() as i64));
                match o.ask.side {
                    Side::Buy => (least, most) = (least + sure, most + may),
                    Side::Sell => (least, most) = (least - may, most - sure),
                }
            }
            let broker = said.held.get(&stock).copied().unwrap_or(0);
            if !(least..=most).contains(&broker) {
                out.push(Difference::Held { stock, broker, least, most });
            }
        }
        out
    }

    /// Orders left from the day before are new orders for the fees; shorts have been borrowed for a night.
    pub fn new_day(&mut self) -> Vec<Paid> {
        for o in self.open.values_mut() {
            o.today = Bill::new(self.schedule, schedule_side(o.ask.side));
        }
        let night = self.shorts.map_or(0.0, |s| s.night);
        let borrowed = self.held.iter().filter(|(_, p)| p.way == Way::Short && night > 0.0);
        let paid: Vec<Paid> = borrowed
            .map(|(&k, p)| Paid { strategy: k.1, stock: k.0, shares: p.shares.count() as f64, usd: Usd::ZERO - self.value(k).part(night), why: PaidFor::Borrow })
            .collect();
        self.cash += paid.iter().map(|p| p.usd).sum();
        self.at_day_start = self.worth();
        paid
    }

    /// Checks an order and, if it passes, sets its money or shares aside. The order may then be sent.
    pub fn ask(&mut self, ask: Ask, now: Ts) -> Result<Ticket, Refusal> {
        while self.sent.front().is_some_and(|&t| now - t >= 60 * SEC) {
            self.sent.pop_front();
        }
        let Kept { way, opens, price, aside, for_fees } = self.check(&ask)?;
        let ticket = Ticket(self.next);
        self.next += 1;
        self.sent.push_back(now);
        let today = Bill::new(self.schedule, schedule_side(ask.side));
        self.open.insert(ticket, Open { ask, way, opens, left: ask.shares, price, aside, for_fees, today });
        if opens {
            self.lots.insert(ticket, Lot { of: (ask.stock, ask.strategy), left: Shares::ZERO });
        }
        Ok(ticket)
    }

    /// The direction of the position that an order is about, and whether it opens it or adds to it.
    fn meant(&self, ask: &Ask) -> Result<(Way, bool), Refusal> {
        let of = (ask.stock, ask.strategy);
        let way = match self.direction(ask.strategy) {
            Direction::Long => Way::Long,
            Direction::Short => Way::Short,
            Direction::Both => {
                let ordered = self.open.values().find(|o| o.opens && (o.ask.stock, o.ask.strategy) == of).map(|o| o.way);
                self.held.get(&of).map(|p| p.way).or(ordered).unwrap_or(Way::opened_by(ask.side))
            }
        };
        match ask.closes {
            None => Ok((way, ask.side == way.opens())),
            Some(t) if ask.side == way.closes() && self.lots.get(&t).is_some_and(|l| l.of == of) => Ok((way, false)),
            Some(_) => Err(Refusal::NoExits),
        }
    }

    /// Whether it would open a position or add to one.
    pub fn opens(&self, ask: &Ask) -> bool {
        self.meant(ask).is_ok_and(|m| m.1)
    }

    /// Whether enough is held that no other open order will take.
    fn can_close(&self, ask: &Ask) -> bool {
        let of = (ask.stock, ask.strategy);
        let closing = || self.open.values().filter(|o| !o.opens && (o.ask.stock, o.ask.strategy) == of);
        let alone = closing().filter(|o| o.ask.closes.is_none()).fold(Shares::ZERO, |n, o| n + o.left);
        let mut lots: BTreeSet<Ticket> = closing().filter_map(|o| o.ask.closes).collect();
        let more = match ask.closes {
            None => ask.shares,
            Some(t) => {
                lots.insert(t);
                Shares::ZERO
            }
        };
        let promised = lots.iter().filter_map(|t| self.lots.get(t)).fold(alone + more, |n, l| n + l.left);
        self.held.get(&of).map_or(Shares::ZERO, |p| p.shares).less(promised).is_some()
    }

    fn check(&self, ask: &Ask) -> Result<Kept, Refusal> {
        if ask.shares == Shares::ZERO {
            return Err(Refusal::NoShares);
        }
        let may_use = *self.may_use.get(&ask.strategy).ok_or(Refusal::UnknownStrategy)?;
        let last = *self.last.get(&ask.stock).ok_or(Refusal::NoPrice)?;
        let wrong_way = match (ask.at, ask.side) {
            (At::Limit(p), Side::Buy) => p.dollars() / last.bid.dollars() - 1.0,
            (At::Limit(p), Side::Sell) => 1.0 - p.dollars() / last.bid.dollars(),
            (At::Market | At::Stop(_), _) => 0.0,
        };
        if wrong_way > self.limits.from_price {
            return Err(Refusal::FarFromPrice);
        }
        if self.sent.len() >= self.limits.orders_a_minute {
            return Err(Refusal::TooManyOrders);
        }
        if self.limits.market_room.is_none() && !matches!(ask.at, At::Limit(_)) {
            return Err(Refusal::NeedsLimit);
        }
        let (way, opens) = self.meant(ask)?;
        if !opens {
            return if self.can_close(ask) { Ok(Kept { way, opens, price: last.bid, aside: Usd::ZERO, for_fees: Usd::ZERO }) } else { Err(Refusal::NotHeld) };
        }
        if let Some(&why) = self.stops.first() {
            return Err(Refusal::Stopped(why));
        }
        let ordered = self.open.values().filter(|o| o.opens && o.ask.stock == ask.stock).map(|o| o.way);
        if self.held.iter().filter(|(k, _)| k.0 == ask.stock).map(|(_, p)| p.way).chain(ordered).any(|w| w != way) {
            return Err(Refusal::OtherDirection);
        }
        // a purchase counts at the worst price; a short sale at the best now known, because it ties up more the more it brings
        let price = match (way, ask.at) {
            (Way::Long, _) => self.reaches(ask).ok_or(Refusal::NoPrice)?,
            (Way::Short, At::Limit(p)) => p.max(last.ask),
            (Way::Short, At::Market | At::Stop(_)) => last.ask,
        };
        let value = ask.shares.at(price);
        let for_fees = match way {
            Way::Long => at_most(self.schedule, Trade::Buy, ask.shares, value, ask.days),
            Way::Short => self.sale_costs(ask.shares, value, ask.days),
        };
        let worth = self.worth();
        if value > worth.part(self.limits.order) {
            return Err(Refusal::OrderTooLarge);
        }
        if self.in_stock(ask.stock) + value > worth.part(self.limits.stock) {
            return Err(Refusal::StockFull);
        }
        if self.used(|_, x| x == ask.strategy) + value > worth.part(may_use) {
            return Err(Refusal::StrategyFull);
        }
        let aside = self.keeps(way, ask.shares, price) + for_fees;
        if aside > self.free() {
            return Err(Refusal::NoCash);
        }
        Ok(Kept { way, opens, price, aside, for_fees })
    }

    /// Money that shares still to be opened need, without fees.
    fn keeps(&self, way: Way, shares: Shares, price: Price) -> Usd {
        match way {
            Way::Long => shares.at(price),
            Way::Short => self.shorts.map_or(shares.at(price), |s| s.ties(shares, shares.at(price))),
        }
    }

    /// The market filled a part of an order.
    pub fn fill(&mut self, ticket: Ticket, shares: Shares, price: Price, role: Role) -> Result<Booked, Mismatch> {
        let o = self.open.get_mut(&ticket).ok_or(Mismatch::UnknownTicket(ticket))?;
        let ask = o.ask;
        let left = o.left.less(shares).ok_or(Mismatch::MoreThanOrdered(ticket))?;
        let worse = match (ask.at, ask.side) {
            (At::Limit(p), Side::Buy) => price > p,
            (At::Limit(p), Side::Sell) => price < p,
            (At::Market | At::Stop(_), _) => false,
        };
        if worse {
            return Err(Mismatch::WorseThanLimit(ticket));
        }
        let key = (ask.stock, ask.strategy);
        let rest = self.held.get(&key).and_then(|p| p.shares.less(shares));
        if !o.opens && rest.is_none() {
            return Err(Mismatch::MoreThanHeld(ticket));
        }
        let value = shares.at(price);
        let borrow = if o.opens && o.way == Way::Short { self.shorts.map_or(0.0, |s| s.first_day) } else { 0.0 };
        let fee = o.today.add(shares, value, role) + value.part(borrow);
        o.left = left;
        let (way, opens, counted) = (o.way, o.opens, o.price);
        if opens {
            let for_fees = (o.for_fees - fee).max(Usd::ZERO);
            let aside = self.keeps(way, left, counted) + for_fees;
            if let Some(o) = self.open.get_mut(&ticket) {
                (o.for_fees, o.aside) = (for_fees, aside);
            }
            let p = self.held.entry(key).or_insert(Position { way, shares: Shares::ZERO, cost: Usd::ZERO });
            p.shares += shares;
            p.cost += value;
            if let Some(l) = self.lots.get_mut(&ticket) {
                l.left += shares;
            }
        } else if let (Some(p), Some(rest)) = (self.held.get_mut(&key), rest) {
            p.cost = if rest == Shares::ZERO { Usd::ZERO } else { p.cost.part(rest.count() as f64 / p.shares.count() as f64) };
            p.shares = rest;
            if let Some(l) = ask.closes.and_then(|t| self.lots.get_mut(&t)) {
                l.left = l.left.less(shares).unwrap_or(Shares::ZERO);
            }
        }
        match ask.side {
            Side::Buy => self.cash -= value + fee,
            Side::Sell => self.cash += value - fee,
        }
        if left == Shares::ZERO {
            self.open.remove(&ticket);
        }
        if rest == Some(Shares::ZERO) && !opens {
            self.held.remove(&key);
            // only orders that can still fill have anything to be closed
            self.lots.retain(|t, l| l.of != key || self.open.contains_key(t));
            self.lots.values_mut().filter(|l| l.of == key).for_each(|l| l.left = Shares::ZERO);
        }
        self.margin();
        Ok(Booked { ticket, strategy: ask.strategy, stock: ask.stock, side: ask.side, shares, price, fee })
    }

    /// The broker says that the order has ended: what it kept is free again. Returns the shares not filled.
    pub fn end(&mut self, ticket: Ticket) -> Result<Shares, Mismatch> {
        let o = self.open.remove(&ticket).ok_or(Mismatch::UnknownTicket(ticket))?;
        if self.lots.get(&ticket).is_some_and(|l| l.left == Shares::ZERO) {
            self.lots.remove(&ticket);
        }
        Ok(o.left)
    }

    /// A stock begins to trade on a new scale, or under a new ticker (`before` = `after`). The broker has ended its orders, so they end
    /// here. The fraction of a share that is left over is paid at the last price.
    /// Exits of an order from before are over with it: what is held is closed by orders of its own.
    pub fn split(&mut self, stock: StockId, before: Scale, after: Scale) -> Vec<Paid> {
        self.open.retain(|_, o| o.ask.stock != stock);
        self.lots.retain(|_, l| l.of.0 != stock);
        let new = |p: Price| after.raw(before.adjust(p));
        let seen = self.last.get(&stock).and_then(|s| Some(Seen { bid: new(s.bid)?, ask: new(s.ask)? }));
        let mut paid = Vec::new();
        for (k, p) in self.held.iter_mut().filter(|(k, _)| k.0 == stock) {
            let (whole, over) = after.shares(before.adjust_shares(p.shares));
            p.shares = whole;
            let usd = match p.way {
                Way::Long => Usd::new(over * seen.map_or(0.0, |s| s.bid.dollars())),
                Way::Short => Usd::ZERO - Usd::new(over * seen.map_or(0.0, |s| s.ask.dollars())),
            };
            if usd != Usd::ZERO {
                paid.push(Paid { strategy: k.1, stock, shares: over, usd, why: PaidFor::Fraction });
                self.cash += usd;
            }
        }
        self.held.retain(|_, p| p.shares > Shares::ZERO);
        match seen {
            Some(s) => self.last.insert(stock, s),
            None => self.last.remove(&stock),
        };
        paid
    }

    /// Every share held is paid `a_share`, every share sold short costs it, and is worth as much less. Booked on the first day without the dividend, though the money
    /// comes some weeks later.
    pub fn dividend(&mut self, stock: StockId, a_share: Usd) -> Vec<Paid> {
        let paid = self.for_each_share(stock, a_share, PaidFor::Dividend);
        let less = |p: Price| Price::new(p.dollars() - a_share.dollars()).unwrap_or(p);
        if let Some(s) = self.last.get_mut(&stock) {
            *s = Seen { bid: less(s.bid), ask: less(s.ask) };
        }
        paid
    }

    fn for_each_share(&mut self, stock: StockId, a_share: Usd, why: PaidFor) -> Vec<Paid> {
        let held = self.held.iter().filter(|(k, _)| k.0 == stock);
        let paid: Vec<Paid> = held
            .map(|(k, p)| (k.1, p.shares.count() as f64, if p.way == Way::Long { 1.0 } else { -1.0 }))
            .map(|(strategy, shares, sign)| Paid { strategy, stock, shares, usd: a_share.part(shares * sign), why })
            .collect();
        self.cash += paid.iter().map(|p| p.usd).sum();
        paid
    }

    /// A stock has ended: every share is paid `a_share` (a takeover, or nothing), and costs it who is short.
    pub fn ended(&mut self, stock: StockId, a_share: Usd) -> Vec<Paid> {
        self.open.retain(|_, o| o.ask.stock != stock);
        self.lots.retain(|_, l| l.of.0 != stock);
        let paid = self.for_each_share(stock, a_share, PaidFor::Ended);
        self.held.retain(|k, _| k.0 != stock);
        self.last.remove(&stock);
        paid
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fees::{Finra, Plan};

    const A: StrategyId = StrategyId(1);
    const B: StrategyId = StrategyId(2);
    const X: StockId = StockId(10);
    const Y: StockId = StockId(11);

    fn p(x: f64) -> Price {
        Price::new(x).unwrap()
    }
    fn n(x: u64) -> Shares {
        Shares::new(x)
    }
    fn wide() -> Limits {
        Limits { order: 1.0, stock: 1.0, from_price: 0.1, orders_a_minute: 100, market_room: None, day_loss: None }
    }
    fn account(dollars: f64, limits: Limits, a: f64, b: f64) -> Account {
        let s = Schedule { plan: Plan::Tiered, finra: Finra::From2027 };
        let mut d = Account::new(Usd::new(dollars), s, limits, BTreeMap::from([(A, a), (B, b)]));
        d.see(X, p(10.0));
        d.see(Y, p(2.0));
        d
    }
    fn buy(strategy: StrategyId, stock: StockId, shares: u64, limit: f64) -> Ask {
        Ask { strategy, stock, side: Side::Buy, shares: n(shares), at: At::Limit(p(limit)), days: 2, closes: None }
    }
    fn sell(strategy: StrategyId, stock: StockId, shares: u64, limit: f64) -> Ask {
        Ask { side: Side::Sell, ..buy(strategy, stock, shares, limit) }
    }

    #[test]
    fn a_waiting_purchase_keeps_its_money_and_gives_back_the_rest() {
        let mut d = account(1000.0, wide(), 1.0, 1.0);
        let t = d.ask(buy(A, X, 50, 10.0), 0).unwrap();
        assert!(d.free() < Usd::new(500.0) && d.worth() == Usd::new(1000.0));
        assert_eq!(d.ask(buy(B, Y, 250, 2.0), 0), Err(Refusal::NoCash));
        let b = d.fill(t, n(20), p(9.9), Role::Waited).unwrap();
        assert_eq!(d.end(t), Ok(n(30)));
        assert_eq!(d.free(), Usd::new(1000.0 - 198.0) - b.fee);
        assert_eq!(d.position(A, X), Some(Position { way: Way::Long, shares: n(20), cost: Usd::new(198.0) }));
    }

    #[test]
    fn cash_is_never_below_nothing_however_the_last_order_is_filled() {
        for (first, second) in [(1, 98), (49, 50), (98, 1)] {
            let mut d = account(1000.0, wide(), 1.0, 1.0);
            let t = d.ask(buy(A, X, 99, 10.0), 0).unwrap();
            d.fill(t, n(first), p(10.0), Role::Took).unwrap();
            assert!(d.free() >= Usd::ZERO);
            d.new_day();
            d.fill(t, n(second), p(10.0), Role::Took).unwrap();
            assert!(d.free() >= Usd::ZERO && d.free() == d.cash);
        }
    }

    #[test]
    fn a_strategy_stays_under_its_share_and_another_uses_what_is_left() {
        let mut d = account(1000.0, wide(), 0.3, 0.9);
        assert_eq!(d.ask(buy(A, X, 31, 10.0), 0), Err(Refusal::StrategyFull));
        d.ask(buy(A, X, 20, 10.0), 0).unwrap();
        assert_eq!(d.ask(buy(A, Y, 60, 2.0), 0), Err(Refusal::StrategyFull)); // the waiting order counts
        d.ask(buy(B, Y, 390, 2.0), 0).unwrap();
        assert_eq!(d.ask(buy(StrategyId(9), X, 1, 10.0), 0), Err(Refusal::UnknownStrategy));
    }

    #[test]
    fn two_strategies_share_the_limit_of_a_stock_and_keep_their_own_shares() {
        let mut d = account(1000.0, Limits { stock: 0.5, ..wide() }, 1.0, 1.0);
        let t = d.ask(buy(A, X, 30, 10.0), 0).unwrap();
        d.fill(t, n(30), p(10.0), Role::Took).unwrap();
        assert_eq!(d.ask(buy(B, X, 25, 10.0), 0), Err(Refusal::StockFull));
        let t = d.ask(buy(B, X, 10, 10.0), 0).unwrap();
        d.fill(t, n(10), p(10.0), Role::Took).unwrap();
        assert_eq!(d.ask(sell(B, X, 11, 10.0), 0), Err(Refusal::NotHeld));
    }

    #[test]
    fn shares_are_promised_to_one_sale_only() {
        let mut d = account(1000.0, wide(), 1.0, 1.0);
        let t = d.ask(buy(A, X, 30, 10.0), 0).unwrap();
        d.fill(t, n(30), p(10.0), Role::Took).unwrap();
        let s = d.ask(sell(A, X, 20, 12.0), 0).unwrap();
        assert_eq!(d.ask(sell(A, X, 11, 12.0), 0), Err(Refusal::NotHeld));
        d.fill(s, n(5), p(12.5), Role::Waited).unwrap();
        assert_eq!(d.position(A, X), Some(Position { way: Way::Long, shares: n(25), cost: Usd::new(250.0) }));
        d.end(s).unwrap();
        d.ask(sell(A, X, 25, 12.0), 0).unwrap();
    }

    #[test]
    fn a_stop_ends_purchases_and_leaves_sales() {
        let mut d = account(1000.0, wide(), 1.0, 1.0);
        let t = d.ask(buy(A, X, 30, 10.0), 0).unwrap();
        d.fill(t, n(30), p(10.0), Role::Took).unwrap();
        d.stop(Stop::NoPrices);
        d.stop(Stop::BrokerDiffers);
        d.resume(Stop::NoPrices);
        assert_eq!(d.ask(buy(A, X, 1, 10.0), 0), Err(Refusal::Stopped(Stop::BrokerDiffers)));
        d.ask(sell(A, X, 30, 10.0), 0).unwrap();
        d.resume(Stop::BrokerDiffers);
        d.ask(buy(A, X, 1, 10.0), 0).unwrap();
    }

    #[test]
    fn a_stop_is_told_once_when_it_begins_and_when_it_ends() {
        let mut d = account(1000.0, wide(), 1.0, 1.0);
        d.stop(Stop::NoPrices);
        d.stop(Stop::NoPrices);
        d.resume(Stop::ByHand);
        assert_eq!(d.alerts(), vec![Alert { why: Stop::NoPrices, on: true }]);
        d.resume(Stop::NoPrices);
        assert_eq!(d.alerts(), vec![Alert { why: Stop::NoPrices, on: false }]);
        assert!(d.alerts().is_empty() && !d.stopped());
    }

    #[test]
    fn only_what_no_order_explains_is_a_difference_with_the_broker() {
        let mut d = account(1000.0, wide(), 1.0, 1.0);
        let t = d.ask(buy(A, X, 30, 10.0), 0).unwrap();
        d.fill(t, n(30), p(10.0), Role::Took).unwrap();
        let sale = d.ask(sell(A, X, 20, 12.0), 0).unwrap();
        let more = d.ask(buy(B, X, 10, 10.0), 0).unwrap();
        let ask = |open: &[(Ticket, u64)], x: i64| d.differences(&Statement { open: open.iter().map(|&(t, s)| (t, n(s))).collect(), held: BTreeMap::from([(X, x)]) });
        assert_eq!(ask(&[(sale, 20), (more, 10)], 30), vec![]);
        // 5 sold and 10 bought that we have not heard of
        assert_eq!(ask(&[(sale, 15), (more, 0)], 35), vec![]);
        assert_eq!(ask(&[(sale, 15), (more, 10)], 30), vec![Difference::Held { stock: X, broker: 30, least: 25, most: 25 }]);
        // the sale is gone: filled, cancelled or partly
        for x in 10..=30 {
            assert_eq!(ask(&[(more, 10)], x), vec![]);
        }
        for x in [9, 31] {
            assert_eq!(ask(&[(more, 10)], x), vec![Difference::Held { stock: X, broker: x, least: 10, most: 30 }]);
        }
        assert_eq!(ask(&[(sale, 20), (more, 10), (Ticket(9), 1)], 30), vec![Difference::UnknownOrder(Ticket(9))]);
        assert_eq!(ask(&[(sale, 21), (more, 10)], 29)[0], Difference::LessFilled { ticket: sale, broker: n(21), ours: n(20) });
        // a stock of which we know nothing, and one that the broker does not have
        let other = Statement { open: BTreeMap::new(), held: BTreeMap::from([(Y, -3)]) };
        assert_eq!(d.differences(&other), vec![Difference::Held { stock: X, broker: 0, least: 10, most: 40 }, Difference::Held { stock: Y, broker: -3, least: 0, most: 0 }]);
    }

    #[test]
    fn a_day_that_loses_too_much_ends_purchases() {
        let mut d = account(1000.0, Limits { day_loss: Some(0.1), ..wide() }, 1.0, 1.0);
        let t = d.ask(buy(A, X, 90, 10.0), 0).unwrap();
        d.fill(t, n(90), p(10.0), Role::Took).unwrap();
        d.see(X, p(9.0));
        assert!(d.ask(buy(A, Y, 1, 2.0), 0).is_ok());
        d.see(X, p(8.8));
        assert_eq!(d.ask(buy(A, Y, 1, 2.0), 0), Err(Refusal::Stopped(Stop::LossLimit)));
    }

    #[test]
    fn mistaken_orders_are_refused() {
        let mut d = account(1000.0, Limits { order: 0.2, orders_a_minute: 2, ..wide() }, 1.0, 1.0);
        assert_eq!(d.ask(buy(A, X, 0, 10.0), 0), Err(Refusal::NoShares));
        assert_eq!(d.ask(buy(A, StockId(99), 1, 10.0), 0), Err(Refusal::NoPrice));
        assert_eq!(d.ask(buy(A, X, 1, 100.0), 0), Err(Refusal::FarFromPrice)); // ten times the price
        assert_eq!(d.ask(sell(A, X, 1, 1.0), 0), Err(Refusal::FarFromPrice));
        assert_eq!(d.ask(buy(A, X, 21, 10.0), 0), Err(Refusal::OrderTooLarge));
        d.ask(buy(A, X, 1, 10.0), 0).unwrap();
        d.ask(buy(A, X, 1, 10.0), 0).unwrap();
        assert_eq!(d.ask(buy(A, X, 1, 10.0), 59 * SEC), Err(Refusal::TooManyOrders));
        assert!(d.ask(buy(A, X, 1, 10.0), 60 * SEC).is_ok());
    }

    #[test]
    fn a_report_that_does_not_fit_changes_nothing() {
        let mut d = account(1000.0, wide(), 1.0, 1.0);
        let t = d.ask(buy(A, X, 10, 10.0), 0).unwrap();
        let free = d.free();
        assert_eq!(d.fill(t, n(11), p(10.0), Role::Took), Err(Mismatch::MoreThanOrdered(t)));
        assert_eq!(d.fill(t, n(1), p(10.01), Role::Took), Err(Mismatch::WorseThanLimit(t)));
        assert_eq!(d.fill(Ticket(77), n(1), p(1.0), Role::Took), Err(Mismatch::UnknownTicket(Ticket(77))));
        assert_eq!((d.free(), d.position(A, X)), (free, None));
        d.fill(t, n(10), p(10.0), Role::Took).unwrap();
        assert_eq!(d.fill(t, n(10), p(10.0), Role::Took), Err(Mismatch::UnknownTicket(t))); // told twice
    }

    #[test]
    fn a_reverse_split_keeps_the_worth_and_ends_the_orders() {
        let mut d = account(1000.0, wide(), 1.0, 1.0);
        let t = d.ask(buy(A, Y, 105, 2.0), 0).unwrap();
        d.fill(t, n(105), p(2.0), Role::Took).unwrap();
        d.ask(sell(A, Y, 105, 3.0), 0).unwrap();
        let worth = d.worth();
        let (before, after) = (Scale::new(10.0).unwrap(), Scale::new(1.0).unwrap());
        let paid = Paid { strategy: A, stock: Y, shares: 0.5, usd: Usd::new(10.0), why: PaidFor::Fraction };
        assert_eq!(d.split(Y, before, after), vec![paid]);
        d.ask(sell(A, Y, 10, 30.0), 0).unwrap();
        assert_eq!(d.position(A, Y).unwrap().shares, n(10));
        assert_eq!(d.worth(), worth);
    }

    const S: StrategyId = StrategyId(3);
    const SHORTS: Shorts = Shorts { own: 0.5, own_all_to: Usd::ZERO, own_a_share: Usd::ZERO, night: 0.001, first_day: 0.0 };

    /// A long, S short, B both.
    fn with_shorts(dollars: f64, room: Option<f64>) -> Account {
        let limits = Limits { market_room: room, ..wide() };
        let s = Schedule { plan: Plan::Tiered, finra: Finra::From2027 };
        let d = Account::new(Usd::new(dollars), s, limits, BTreeMap::from([(A, 1.0), (B, 1.0), (S, 1.0)]));
        let mut d = d.with_shorts(SHORTS, BTreeMap::from([(S, Direction::Short), (B, Direction::Both)]));
        d.see(X, p(10.0));
        d.see(Y, p(2.0));
        d
    }
    fn at_market(ask: Ask) -> Ask {
        Ask { at: At::Market, ..ask }
    }

    #[test]
    fn a_short_ties_up_what_it_brought_and_own_money_and_gains_when_the_price_falls() {
        let mut d = with_shorts(1000.0, None);
        let t = d.ask(sell(S, X, 40, 10.0), 0).unwrap();
        let fee = d.fill(t, n(40), p(10.0), Role::Took).unwrap().fee;
        assert_eq!(d.position(S, X), Some(Position { way: Way::Short, shares: n(40), cost: Usd::new(400.0) }));
        assert_eq!((d.worth(), d.free()), (Usd::new(1000.0) - fee, Usd::new(800.0) - fee)); // 1400 less 400 and 200
        d.see_quote(X, p(7.5), p(8.0));
        assert_eq!((d.worth(), d.free()), (Usd::new(1080.0) - fee, Usd::new(920.0) - fee)); // it costs the ask to buy back
        assert_eq!(d.in_stock(X), Usd::new(320.0));
        let t = d.ask(buy(S, X, 40, 8.0), 0).unwrap();
        let more = d.fill(t, n(40), p(8.0), Role::Took).unwrap().fee;
        assert_eq!((d.position(S, X), d.free()), (None, Usd::new(1080.0) - fee - more));
        assert_eq!(d.ask(buy(S, X, 1, 8.0), 0), Err(Refusal::NotHeld)); // short only
        assert_eq!(d.ask(sell(A, X, 1, 8.0), 0), Err(Refusal::NotHeld)); // long only
    }

    #[test]
    fn cheap_shares_tie_up_so_much_each() {
        let mut d = with_shorts(1000.0, None);
        d.shorts = Some(Shorts { own_a_share: Usd::new(2.5), ..SHORTS });
        assert_eq!(d.ask(sell(S, Y, 400, 2.0), 0), Err(Refusal::NoCash));
        d.ask(sell(S, Y, 390, 2.0), 0).unwrap();
    }

    /// The table of Interactive Brokers of 2026-12-29: 31.5%, at least $5 a share, all of the value below $5, at least $2.50 a share.
    #[test]
    fn the_brokers_table_of_own_money() {
        let table = Shorts { own: 0.315, own_all_to: Usd::new(5.0), own_a_share: Usd::new(2.5), night: 0.0, first_day: 0.0 };
        for (price, own) in [(1.0, 2.5), (2.5, 2.5), (4.0, 4.0), (5.0, 5.0), (10.0, 5.0), (15.0, 5.0), (20.0, 6.3)] {
            assert_eq!(table.ties(n(100), n(100).at(p(price))), Usd::new(100.0 * own), "{price}");
        }
    }

    #[test]
    fn the_most_that_can_be_sold_short_passes_and_a_little_more_does_not() {
        let table = Shorts { own: 0.315, own_all_to: Usd::new(5.0), own_a_share: Usd::new(2.5), night: 0.0, first_day: 0.01 };
        let limits = [(1.0, 1.0, Refusal::NoCash), (0.4, 1.0, Refusal::OrderTooLarge), (1.0, 0.4, Refusal::StockFull)];
        for (order, stock, why) in limits {
            for price in [2.0, 4.0, 4.99, 12.0] {
                let mut d = with_shorts(10_000.0, Some(0.5));
                (d.shorts, d.limits.order, d.limits.stock) = (Some(table), order, stock);
                d.see(X, p(price));
                let most = d.most_short(S, X);
                let ask = |shares: u64| Ask { days: 1, ..at_market(sell(S, X, shares, price)) };
                let more = d.ask(ask(most.count() + 5), 0);
                assert!(more == Err(why) || more == Err(Refusal::OrderTooLarge), "{price}: {more:?}");
                let t = d.ask(ask(most.count()), 0).unwrap();
                assert!(why == Refusal::OrderTooLarge || d.most_short(S, X).count() <= 1 + most.count() / 100, "{price}"); // else another order may follow
                d.fill(t, most, p(price), Role::Took).unwrap();
                assert!(d.free() >= Usd::ZERO);
                d.stop(Stop::ByHand);
                assert_eq!((d.most_short(S, X), d.most_short(A, X)), (n(0), n(0)));
            }
        }
    }

    #[test]
    fn borrowing_for_the_first_day_is_in_the_fee_of_the_sale() {
        let sold = |first_day: f64| {
            let mut d = with_shorts(1000.0, None);
            d.shorts = Some(Shorts { first_day, ..SHORTS });
            let t = d.ask(sell(S, X, 40, 10.0), 0).unwrap();
            let sale = d.fill(t, n(40), p(10.0), Role::Took).unwrap().fee;
            let t = d.ask(buy(S, X, 40, 10.0), 0).unwrap();
            let bought = d.fill(t, n(40), p(10.0), Role::Took).unwrap().fee;
            assert_eq!(d.worth(), Usd::new(1000.0) - sale - bought);
            (sale, bought)
        };
        let (none, some) = (sold(0.0), sold(0.01));
        assert_eq!((some.0 - none.0, some.1), (Usd::new(4.0), none.1));
    }

    #[test]
    fn a_short_that_goes_up_ends_openings_until_there_is_money_again() {
        let mut d = with_shorts(1000.0, None);
        let t = d.ask(sell(S, X, 60, 10.0), 0).unwrap();
        d.fill(t, n(60), p(10.0), Role::Took).unwrap();
        d.see(X, p(18.0)); // 1600 less 1620
        assert_eq!(d.alerts(), vec![Alert { why: Stop::NoMargin, on: true }]);
        assert_eq!(d.ask(buy(A, Y, 1, 2.0), 0), Err(Refusal::Stopped(Stop::NoMargin)));
        d.ask(buy(S, X, 60, 18.0), 0).unwrap();
        d.see(X, p(15.0));
        assert_eq!(d.alerts(), vec![Alert { why: Stop::NoMargin, on: false }]);
        d.ask(buy(A, Y, 1, 2.0), 0).unwrap();
    }

    #[test]
    fn strategies_of_an_account_hold_a_stock_only_in_one_direction() {
        let mut d = with_shorts(10_000.0, None);
        let long = d.ask(buy(A, X, 10, 9.0), 0).unwrap();
        assert_eq!(d.ask(sell(S, X, 10, 11.0), 0), Err(Refusal::OtherDirection)); // the order counts already
        d.end(long).unwrap();
        let t = d.ask(sell(S, X, 10, 10.0), 0).unwrap();
        d.fill(t, n(10), p(10.0), Role::Took).unwrap();
        assert_eq!(d.ask(buy(A, X, 10, 10.0), 0), Err(Refusal::OtherDirection));
        d.ask(buy(A, Y, 10, 2.0), 0).unwrap(); // another stock
        // who may do both adds on one side and closes on the other, never more than it has
        let t = d.ask(sell(B, X, 5, 10.0), 0).unwrap();
        assert_eq!(d.ask(buy(B, X, 5, 9.0), 0), Err(Refusal::NotHeld));
        d.fill(t, n(5), p(10.0), Role::Took).unwrap();
        assert_eq!(d.ask(buy(B, X, 6, 9.0), 0), Err(Refusal::NotHeld));
        let t = d.ask(buy(B, X, 5, 10.0), 0).unwrap();
        d.fill(t, n(5), p(10.0), Role::Took).unwrap();
        assert_eq!(d.ask(buy(B, X, 5, 10.0), 0), Err(Refusal::OtherDirection)); // flat, so it would open
    }

    #[test]
    fn exits_of_one_order_share_its_shares_and_nobody_else_sells_them() {
        let mut d = with_shorts(1000.0, Some(0.1));
        let first = d.ask(buy(A, X, 30, 10.0), 0).unwrap();
        d.fill(first, n(30), p(10.0), Role::Took).unwrap();
        let second = d.ask(buy(A, X, 20, 10.0), 0).unwrap();
        let exit = |of, at| Ask { at, closes: Some(of), ..sell(A, X, 50, 10.0) };
        let stop = d.ask(exit(second, At::Stop(p(9.0))), 0).unwrap(); // before anything is filled
        let goal = d.ask(exit(second, At::Limit(p(12.0))), 0).unwrap();
        d.fill(second, n(15), p(10.0), Role::Took).unwrap();
        assert_eq!(d.ask(sell(A, X, 31, 12.0), 0), Err(Refusal::NotHeld));
        let plain = d.ask(sell(A, X, 30, 12.0), 0).unwrap();
        assert_eq!(d.ask(exit(first, At::Market), 0), Err(Refusal::NotHeld)); // its shares are promised to the plain sale
        d.fill(goal, n(5), p(12.0), Role::Waited).unwrap();
        d.fill(second, n(5), p(10.0), Role::Took).unwrap();
        d.end(goal).unwrap();
        d.fill(stop, n(15), p(8.0), Role::Took).unwrap(); // worse than its price: a stop has no limit
        d.end(stop).unwrap();
        assert_eq!(d.position(A, X).unwrap().shares, n(30));
        d.end(plain).unwrap();
        d.ask(exit(first, At::Market), 0).unwrap();
        // not of another strategy, not on the same side
        assert_eq!(d.ask(Ask { strategy: B, ..exit(first, At::Market) }, 0), Err(Refusal::NoExits));
        assert_eq!(d.ask(Ask { side: Side::Buy, ..exit(first, At::Market) }, 0), Err(Refusal::NoExits));
    }

    #[test]
    fn a_market_order_sets_aside_more_than_the_last_price() {
        let mut d = with_shorts(1000.0, None);
        assert_eq!(d.ask(at_market(buy(A, X, 1, 10.0)), 0), Err(Refusal::NeedsLimit));
        let mut d = with_shorts(1000.0, Some(0.25));
        assert_eq!(d.ask(at_market(buy(A, X, 81, 10.0)), 0), Err(Refusal::OrderTooLarge));
        let t = d.ask(at_market(buy(A, X, 79, 10.0)), 0).unwrap();
        assert!(d.free() < Usd::new(1000.0 - 79.0 * 12.5));
        d.fill(t, n(79), p(13.0), Role::Took).unwrap(); // more than that is booked as it is
        assert!(d.free() < Usd::ZERO);
        // a stop above the market is counted from its own price
        let mut d = with_shorts(1000.0, Some(0.25));
        assert_eq!(d.ask(Ask { at: At::Stop(p(20.0)), ..buy(A, X, 41, 10.0) }, 0), Err(Refusal::OrderTooLarge));
        d.ask(Ask { at: At::Stop(p(20.0)), ..buy(A, X, 39, 10.0) }, 0).unwrap();
    }

    #[test]
    fn who_is_short_pays_dividends_nights_and_fractions() {
        let mut d = with_shorts(1000.0, None);
        let t = d.ask(sell(S, X, 25, 10.0), 0).unwrap();
        d.fill(t, n(25), p(10.0), Role::Took).unwrap();
        let worth = d.worth();
        assert_eq!(d.new_day().iter().map(|p| (p.why, p.usd)).collect::<Vec<_>>(), vec![(PaidFor::Borrow, Usd::new(-0.25))]);
        assert_eq!(d.dividend(X, Usd::new(1.0))[0].usd, Usd::new(-25.0));
        assert_eq!(d.worth(), worth - Usd::new(0.25)); // the price fell by as much
        let paid = d.split(X, Scale::new(10.0).unwrap(), Scale::new(1.0).unwrap());
        assert_eq!((paid[0].usd, d.position(S, X).unwrap().shares), (Usd::new(-45.0), n(2)));
        assert_eq!(d.worth(), worth - Usd::new(0.25));
        assert_eq!(d.ended(X, Usd::new(100.0))[0].usd, Usd::new(-200.0));
        assert_eq!(d.worth(), d.free());
    }

    #[test]
    fn a_stock_that_ends_is_paid_once() {
        let mut d = account(1000.0, wide(), 1.0, 1.0);
        let t = d.ask(buy(A, Y, 100, 2.0), 0).unwrap();
        let fee = d.fill(t, n(100), p(2.0), Role::Took).unwrap().fee;
        assert_eq!(d.ended(Y, Usd::new(0.25)).iter().map(|p| p.usd).sum::<Usd>(), Usd::new(25.0));
        assert_eq!(d.ended(Y, Usd::new(0.25)), vec![]);
        assert_eq!(d.worth(), Usd::new(825.0) - fee);
    }
}
