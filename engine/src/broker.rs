//! Where orders go and where their fate comes from: a simulated market now, a real broker later.
//!
//! The engine asks nothing else of either. Orders and cancels go in; what happened comes back as [`Report`]s in the order in which it became
//! known. A simulated market also takes the price events and has moments of its own (an order arrives, a time runs out); a real
//! broker leaves those three methods as they are here and only fills its queue of reports.
use crate::account::Refusal;
use crate::types::*;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Report {
    Fill(Fill),
    /// `filled` is the total. Comes after the last `Fill` of the order.
    Done { order: OrderId, filled: u32, why: Done },
}

pub trait Broker {
    /// The strategy decided at `now`. Ids count up from 1.
    fn send(&mut self, id: OrderId, order: NewOrder, now: Ts);
    /// The same for an order that closes what `parent` opened (`Ctx::exit`).
    fn send_exit(&mut self, id: OrderId, parent: OrderId, order: NewOrder, now: Ts);
    /// Our own account refused the order. It goes nowhere; its strategy hears it like any other end.
    fn refuse(&mut self, id: OrderId, order: NewOrder, why: Refusal, now: Ts);
    /// Travels like an order; does nothing if the order has ended when it arrives.
    fn cancel(&mut self, id: OrderId, now: Ts);
    /// When the next report becomes known.
    fn next_report(&self) -> Option<Ts>;
    fn take_report(&mut self) -> Option<Report>;

    /// An event at the market, at its own time.
    fn on_market(&mut self, _event: &Event) {}
    /// The next moment at which something happens at the market without an event, and its rank there
    /// (`engine`, order of what happens at the same moment).
    fn next_step(&self) -> Option<(Ts, u8)> {
        None
    }
    fn step(&mut self) {}
}
