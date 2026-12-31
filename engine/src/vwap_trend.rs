//! With the day's average price (Zarattini and Aziz 2023) on minute bars: after each minute, long when its last price is above the average price of
//! regular trading so far (weighted by volume), short when it is below. `Days` says when it leaves and with how much it trades.
use crate::calendar::Session;
use crate::daytrade::{Days, Stance};
use crate::strategy::{Ctx, Strategy};
use crate::types::*;

pub struct VwapTrend {
    dollars: f64,
    days: Days,
    /// Regular trading before `Days::leave`.
    open: Option<Session>,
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
    pub fn new(dollars: f64, days: impl Into<Days>) -> VwapTrend {
        VwapTrend { dollars, days: days.into(), open: None, names: Vec::new() }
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
                self.open = Some(s);
                for n in &mut self.names {
                    (n.dollars, n.shares) = (0.0, 0.0);
                    n.stance.new_day();
                }
                ctx.timer(self.days.leave(s), 0);
            }
            Phase::Close => self.open = None,
        }
    }

    fn on_timer(&mut self, _: Ts, _: u64, ctx: &mut Ctx) {
        self.open = None;
        for (sym, n) in self.names.iter_mut().enumerate() {
            n.stance.leave(sym as SymId, &self.days, ctx);
        }
    }

    fn on_bar(&mut self, b: &Bar, ctx: &mut Ctx) {
        let Some(s) = self.open else { return };
        let n = &mut self.names[b.sym as usize];
        n.dollars += b.vwap * b.volume;
        n.shares += b.volume;
        if n.shares > 0.0 {
            let average = n.dollars / n.shares;
            let side = (b.close > average) as i64 - (b.close < average) as i64;
            let dollars = self.days.dollars(self.dollars, s.day, &n.stance, b.close);
            // the minute that ends when we leave decides nothing any more
            if let Some(dollars) = dollars.filter(|_| side != 0 && b.ts + 1 < self.days.leave(s)) {
                n.stance.turn(b.sym, side, dollars, b.close, ctx);
            }
        }
    }

    fn on_fill(&mut self, f: &Fill, _: &mut Ctx) {
        self.names[f.sym as usize].stance.filled(f);
    }

    fn on_done(&mut self, order: OrderId, _: u32, _: Done, _: &mut Ctx) {
        self.names.iter_mut().any(|n| n.stance.done(order));
    }

    fn on_position(&mut self, sym: SymId, shares: i64, _: &mut Ctx) {
        self.names[sym as usize].stance.is(shares);
    }
}
