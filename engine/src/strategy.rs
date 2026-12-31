//! What a strategy sees and can do. The same trait serves replay and, later, live.
use crate::account::{Position, Stop, StrategyId};
use crate::house::{AccountId, House};
use crate::types::*;
use crate::units::{Price, Shares, StockId, Usd};

/// Callbacks run at the strategy's own clock `ctx.now()`: event time plus the feed delay.
/// Only regular trades and valid quotes arrive as `on_trade` and `on_quote`.
#[allow(unused_variables)]
pub trait Strategy: Send {
    fn on_start(&mut self, ctx: &mut Ctx) {}
    fn on_quote(&mut self, q: &Quote, ctx: &mut Ctx) {}
    /// Each invalid quote (zero, crossed, locked): there is nothing to trade on until the
    /// next `on_quote`. Its prices are not given.
    fn on_bad_quote(&mut self, sym: SymId, ctx: &mut Ctx) {}
    fn on_trade(&mut self, t: &Trade, ctx: &mut Ctx) {}
    /// `at` is the time asked for, `tag` the number given. Runs before any event that arrives at the same moment,
    /// so a timer on a full second sees exactly the seconds before it.
    fn on_timer(&mut self, at: Ts, tag: u64, ctx: &mut Ctx) {}
    fn on_halt(&mut self, sym: SymId, halted: bool, ctx: &mut Ctx) {}
    /// The purchases of its account are refused from now on for this reason, or no longer (`on` false). With `NoPrices` nothing heard means nothing known, not that
    /// nothing traded. Without an account only what concerns everybody comes.
    fn on_stop(&mut self, why: Stop, on: bool, ctx: &mut Ctx) {}
    fn on_bar(&mut self, b: &Bar, ctx: &mut Ctx) {}
    fn on_phase(&mut self, phase: Phase, ctx: &mut Ctx) {}
    /// One share has become `ratio` shares; all orders in the stock have ended.
    fn on_split(&mut self, sym: SymId, ratio: f64, ctx: &mut Ctx) {}
    /// `a_share` dollars were paid for each share held at the last close.
    fn on_dividend(&mut self, sym: SymId, a_share: f64, ctx: &mut Ctx) {}
    /// The stock has ended; what was held has been paid.
    fn on_gone(&mut self, sym: SymId, a_share: f64, ctx: &mut Ctx) {}
    fn on_fill(&mut self, f: &Fill, ctx: &mut Ctx) {}
    /// `filled` is the total quantity filled. Comes after the last `on_fill` of the order.
    fn on_done(&mut self, order: OrderId, filled: u32, why: Done, ctx: &mut Ctx) {}
    /// What is really held of a stock, below nothing: short. Said from outside when no order of the strategy is on its way: a trader that begins in the
    /// middle of a day, or something sold by hand. A run on stored prices never says it.
    fn on_position(&mut self, sym: SymId, shares: i64, ctx: &mut Ctx) {}
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Action {
    Order(OrderId, NewOrder),
    /// The order whose fills it closes, itself.
    Exit(OrderId, OrderId, NewOrder),
    Cancel(OrderId),
    Timer { at: Ts, tag: u64 },
}

/// Handed to every callback. Actions take effect in the order they were asked for.
pub struct Ctx<'a> {
    now: Ts,
    names: &'a [Name],
    next_order: &'a mut OrderId,
    actions: &'a mut Vec<Action>,
    purse: Option<Purse<'a>>,
}

/// What a strategy sees of its account. As it was when the callback began: orders asked for in the same callback do not count yet.
#[derive(Clone, Copy)]
pub struct Purse<'a> {
    pub house: &'a House,
    pub account: AccountId,
    pub strategy: StrategyId,
    /// The company behind each name of the run.
    pub stocks: &'a [StockId],
}

impl Purse<'_> {
    /// Money that no open purchase of the account needs.
    pub fn free(&self) -> Usd {
        self.of(|a| a.free())
    }
    /// The whole account.
    pub fn worth(&self) -> Usd {
        self.of(|a| a.worth())
    }
    /// Held and set aside for purchases in a stock, by all strategies of the account.
    pub fn in_stock(&self, sym: SymId) -> Usd {
        self.of(|a| a.in_stock(self.stocks[sym as usize]))
    }
    /// What a purchase needs: its shares at the limit, and the most its fees can be when it may be filled on `days` days.
    pub fn needs(&self, shares: Shares, limit: Price, days: u32) -> Usd {
        self.of(|a| a.needs(shares, limit, days))
    }
    /// The most shares that this strategy could sell short now.
    pub fn most_short(&self, sym: SymId) -> Shares {
        self.house.account(self.account).map_or(Shares::ZERO, |a| a.most_short(self.strategy, self.stocks[sym as usize]))
    }
    /// What this strategy holds, long or short.
    pub fn position(&self, sym: SymId) -> Option<Position> {
        self.house.account(self.account)?.position(self.strategy, self.stocks[sym as usize])
    }
    /// Shares of this strategy, held or sold short.
    pub fn held(&self, sym: SymId) -> Shares {
        self.position(sym).map_or(Shares::ZERO, |p| p.shares)
    }
    fn of(&self, f: impl Fn(&crate::account::Account) -> Usd) -> Usd {
        self.house.account(self.account).map_or(Usd::ZERO, f)
    }
}

impl<'a> Ctx<'a> {
    pub fn new(now: Ts, names: &'a [Name], next_order: &'a mut OrderId, actions: &'a mut Vec<Action>, purse: Option<Purse<'a>>) -> Self {
        Ctx { now, names, next_order, actions, purse }
    }
    pub fn now(&self) -> Ts {
        self.now
    }
    pub fn names(&self) -> &'a [Name] {
        self.names
    }
    /// `None`: a run without money.
    pub fn purse(&self) -> Option<Purse<'a>> {
        self.purse
    }
    /// Ids count up from 1 within a lane.
    pub fn order(&mut self, o: NewOrder) -> OrderId {
        let id = *self.next_order;
        *self.next_order += 1;
        self.actions.push(Action::Order(id, o));
        id
    }
    /// An order that closes what `parent` opened, sent with it or later: a stop, a limit, a market order. It can fill only for what `parent` has filled and no
    /// other exit has closed, so several can wait beside each other and never sell twice; a stop is moved by a new one and a cancel. When nothing is left they end as `NothingLeft`.
    /// `o.qty` is the most it closes. A new order in the same stock on the other side of `parent`, else it is rejected.
    pub fn exit(&mut self, parent: OrderId, o: NewOrder) -> OrderId {
        let id = *self.next_order;
        *self.next_order += 1;
        self.actions.push(Action::Exit(id, parent, o));
        id
    }
    /// Travels like an order; does nothing if the order has ended when it arrives.
    pub fn cancel(&mut self, id: OrderId) {
        self.actions.push(Action::Cancel(id));
    }
    /// A time in the past fires at once, after the current callback.
    pub fn timer(&mut self, at: Ts, tag: u64) {
        self.actions.push(Action::Timer { at, tag });
    }
}
