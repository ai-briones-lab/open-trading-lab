//! What strategies share that hold one side at a time, turn at the market and keep nothing overnight.
use crate::calendar::{Day, NyClock, Session};
use crate::strategy::Ctx;
use crate::types::*;
use std::sync::Arc;

/// Minutes before the close at which the order for the close goes out and nothing new is begun: exchanges take such orders until 15:50.
pub const LEAVE: i64 = 10;

/// The trading day of a moment.
pub struct Days {
    sessions: Arc<[Session]>,
    clock: NyClock,
}

impl Days {
    /// `sessions`: all trading days of the run.
    pub fn new(sessions: Arc<[Session]>) -> Days {
        Days { sessions, clock: NyClock::default() }
    }
    pub fn session(&mut self, now: Ts) -> Session {
        let day: Day = self.clock.split(now).0;
        self.sessions[self.sessions.binary_search_by_key(&day, |s| s.day).expect("every day of the feed is one of the sessions")]
    }
}

/// Of one name: shares held (below nothing: short), and what they will be once all orders are filled.
#[derive(Default)]
pub struct Stance {
    held: i64,
    meant: i64,
    working: Vec<OrderId>,
}

impl Stance {
    /// 1 long, -1 short, 0 flat, once all orders are filled.
    pub fn side(&self) -> i64 {
        self.meant.signum()
    }

    /// To `side` with `dollars` at the last price; nothing when it is on that side or on its way.
    pub fn turn(&mut self, sym: SymId, side: i64, dollars: f64, last: f64, ctx: &mut Ctx) {
        if side != self.side() {
            let meant = side * (dollars / last).round() as i64;
            self.order(sym, meant - self.meant, OrderKind::Market, ctx);
        }
    }

    /// Ends what is still open and gives back what is held at the close.
    pub fn leave(&mut self, sym: SymId, ctx: &mut Ctx) {
        for id in &self.working {
            ctx.cancel(*id);
        }
        self.order(sym, -self.held, OrderKind::AtClose, ctx);
    }

    fn order(&mut self, sym: SymId, shares: i64, kind: OrderKind, ctx: &mut Ctx) {
        if shares != 0 {
            let side = if shares > 0 { Side::Buy } else { Side::Sell };
            self.working.push(ctx.order(NewOrder { sym, side, qty: shares.unsigned_abs() as u32, kind }));
            self.meant += shares;
        }
    }

    pub fn filled(&mut self, f: &Fill) {
        self.held += match f.side {
            Side::Buy => f.qty as i64,
            Side::Sell => -(f.qty as i64),
        };
    }

    /// Whether the order was one of this name.
    pub fn done(&mut self, order: OrderId) -> bool {
        let before = self.working.len();
        self.working.retain(|&o| o != order);
        let ours = self.working.len() < before;
        if ours && self.working.is_empty() {
            self.meant = self.held; // what was not filled is not meant any more
        }
        ours
    }
}
