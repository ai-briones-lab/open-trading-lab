//! With the day's average price (Zarattini and Aziz 2023) on minute bars: after each minute, long when its last price is above the average price of
//! regular trading so far (weighted by volume), short when it is below. From `LEAVE` minutes before the close nothing changes any more; out at the close.
use crate::calendar::Session;
use crate::daytrade::{Days, Stance, LEAVE};
use crate::strategy::{Ctx, Strategy};
use crate::types::*;
use std::sync::Arc;

pub struct VwapTrend {
    dollars: f64,
    days: Days,
    /// Regular trading before `LEAVE`.
    open: bool,
    names: Vec<OneName>,
}

/// Dollars and shares traded in today's regular trading.
#[derive(Default)]
struct OneName {
    dollars: f64,
    shares: f64,
    stance: Stance,
}

impl VwapTrend {
    /// `dollars` a position.
    pub fn new(dollars: f64, sessions: Arc<[Session]>) -> VwapTrend {
        VwapTrend { dollars, days: Days::new(sessions), open: false, names: Vec::new() }
    }
}

impl Strategy for VwapTrend {
    fn on_start(&mut self, ctx: &mut Ctx) {
        self.names = ctx.names().iter().map(|_| OneName::default()).collect();
    }

    fn on_phase(&mut self, phase: Phase, ctx: &mut Ctx) {
        match phase {
            Phase::Day => {}
            Phase::Open => {
                let s = self.days.session(ctx.now());
                self.open = true;
                self.names.iter_mut().for_each(|n| (n.dollars, n.shares) = (0.0, 0.0));
                ctx.timer(s.day.at(s.close - LEAVE), 0);
            }
            Phase::Close => self.open = false,
        }
    }

    fn on_timer(&mut self, _: Ts, _: u64, ctx: &mut Ctx) {
        self.open = false;
        for (sym, n) in self.names.iter_mut().enumerate() {
            n.stance.leave(sym as SymId, ctx);
        }
    }

    fn on_bar(&mut self, b: &Bar, ctx: &mut Ctx) {
        if !self.open {
            return;
        }
        let n = &mut self.names[b.sym as usize];
        n.dollars += b.vwap * b.volume;
        n.shares += b.volume;
        if n.shares > 0.0 {
            let average = n.dollars / n.shares;
            let side = (b.close > average) as i64 - (b.close < average) as i64;
            if side != 0 {
                n.stance.turn(b.sym, side, self.dollars, b.close, ctx);
            }
        }
    }

    fn on_fill(&mut self, f: &Fill, _: &mut Ctx) {
        self.names[f.sym as usize].stance.filled(f);
    }

    fn on_done(&mut self, order: OrderId, _: u32, _: Done, _: &mut Ctx) {
        self.names.iter_mut().any(|n| n.stance.done(order));
    }
}
