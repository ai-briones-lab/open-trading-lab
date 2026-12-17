//! What a strategy sees and can do. The same trait serves replay and, later, live.
use crate::types::*;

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
    fn on_fill(&mut self, f: &Fill, ctx: &mut Ctx) {}
    /// `filled` is the total quantity filled. Comes after the last `on_fill` of the order.
    fn on_done(&mut self, order: OrderId, filled: u32, why: Done, ctx: &mut Ctx) {}
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Action {
    Order(OrderId, NewOrder),
    Cancel(OrderId),
    Timer { at: Ts, tag: u64 },
}

/// Handed to every callback. Actions take effect in the order they were asked for.
pub struct Ctx<'a> {
    now: Ts,
    names: &'a [Name],
    next_order: &'a mut OrderId,
    actions: &'a mut Vec<Action>,
}

impl<'a> Ctx<'a> {
    pub fn new(now: Ts, names: &'a [Name], next_order: &'a mut OrderId, actions: &'a mut Vec<Action>) -> Self {
        Ctx { now, names, next_order, actions }
    }
    pub fn now(&self) -> Ts {
        self.now
    }
    pub fn names(&self) -> &'a [Name] {
        self.names
    }
    /// Ids count up from 1 within a lane.
    pub fn order(&mut self, o: NewOrder) -> OrderId {
        let id = *self.next_order;
        *self.next_order += 1;
        self.actions.push(Action::Order(id, o));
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
