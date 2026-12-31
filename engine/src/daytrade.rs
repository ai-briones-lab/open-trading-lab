//! What strategies share that hold one side at a time, turn at the market and keep nothing overnight.
use crate::calendar::{Day, NyClock, Session};
use crate::strategy::Ctx;
use crate::types::*;
use std::collections::BTreeMap;
use std::sync::Arc;

/// Minutes before the close at which the order for the close goes out and nothing new is begun: exchanges take such orders until 15:50.
pub const LEAVE: i64 = 10;

/// So many minutes before the close a book like the paper trader's gives back what it holds, at the market.
const FLATTEN: i64 = 2;

/// The trading day of a moment, how the day ends and how large a position is.
pub struct Days {
    sessions: Arc<[Session]>,
    clock: NyClock,
    /// `None`: out at the close, the same dollars every day.
    paper: Option<BTreeMap<Day, f64>>,
}

impl From<Arc<[Session]>> for Days {
    /// `sessions`: all trading days of the run.
    fn from(sessions: Arc<[Session]>) -> Days {
        Days { sessions, clock: NyClock::default(), paper: None }
    }
}

impl Days {
    /// As the paper trader: out at the market `FLATTEN` minutes before the close, and a position is all that the book owns, `worth` at the start of the day
    /// with what the day has brought since. For a book of one name.
    pub fn as_paper(sessions: Arc<[Session]>, worth: BTreeMap<Day, f64>) -> Days {
        Days { paper: Some(worth), ..sessions.into() }
    }

    pub fn session(&mut self, now: Ts) -> Session {
        let day: Day = self.clock.split(now).0;
        self.sessions[self.sessions.binary_search_by_key(&day, |s| s.day).expect("every day of the feed is one of the sessions")]
    }

    /// From this moment on nothing begins, and what is held is given back.
    pub fn leave(&self, s: Session) -> Ts {
        s.day.at(s.close - if self.paper.is_some() { FLATTEN } else { LEAVE })
    }

    fn out(&self) -> OrderKind {
        if self.paper.is_some() { OrderKind::Market } else { OrderKind::AtClose }
    }

    /// Dollars of a new position; `None` on a day for which the worth of the book is not known.
    pub fn dollars(&self, always: f64, day: Day, stance: &Stance, last: f64) -> Option<f64> {
        match &self.paper {
            None => Some(always),
            Some(worth) => worth.get(&day).map(|w| w + stance.made + stance.held as f64 * last),
        }
    }
}

/// Of one name: shares held (below nothing: short), and what they will be once all orders are filled.
#[derive(Default)]
pub struct Stance {
    held: i64,
    meant: i64,
    /// Today, dollars got for sales less those paid.
    made: f64,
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
            let meant = side * (dollars / last) as i64;
            self.order(sym, meant - self.meant, OrderKind::Market, ctx);
        }
    }

    /// So much is held, whatever was thought before (`Strategy::on_position`).
    pub fn is(&mut self, shares: i64) {
        (self.held, self.meant) = (shares, shares);
        self.working.clear();
    }

    /// A new day: what was made before is in the worth it starts with.
    pub fn new_day(&mut self) {
        self.made = 0.0;
    }

    /// Ends what is still open and gives back what is held.
    pub fn leave(&mut self, sym: SymId, days: &Days, ctx: &mut Ctx) {
        for id in &self.working {
            ctx.cancel(*id);
        }
        self.order(sym, -self.held, days.out(), ctx);
    }

    fn order(&mut self, sym: SymId, shares: i64, kind: OrderKind, ctx: &mut Ctx) {
        if shares != 0 {
            let side = if shares > 0 { Side::Buy } else { Side::Sell };
            self.working.push(ctx.order(NewOrder { sym, side, qty: shares.unsigned_abs() as u32, kind }));
            self.meant += shares;
        }
    }

    pub fn filled(&mut self, f: &Fill) {
        let shares = match f.side {
            Side::Buy => f.qty as i64,
            Side::Sell => -(f.qty as i64),
        };
        self.held += shares;
        self.made -= shares as f64 * f.price;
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
