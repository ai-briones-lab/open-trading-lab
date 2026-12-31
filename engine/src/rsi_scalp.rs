//! Against a fast move, on minute bars: Wilder's relative strength of the last `PERIOD` steps of `minutes`. Below `LOW` long, above `HIGH` short, and
//! back at `MIDDLE` out. `Days` says when it leaves and with how much it trades.
//!
//! The steps go on over the nights: the first of a day compares with the last price of the day before, in today's shares. A step without a trade is a
//! step without a change; before a stock's first trade of the day there are none. With steps of one minute only a minute that traded decides.
use crate::calendar::{Session, OPEN};
use crate::daytrade::{Days, Stance};
use crate::strategy::{Ctx, Strategy};
use crate::types::*;

const PERIOD: u32 = 14;
const LOW: f64 = 30.0;
const HIGH: f64 = 70.0;
const MIDDLE: f64 = 50.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rules {
    pub minutes: u32,
    /// A position.
    pub dollars: f64,
}

pub struct RsiScalp {
    rules: Rules,
    days: Days,
    /// During regular trading.
    today: Option<Session>,
    names: Vec<OneName>,
}

#[derive(Default)]
struct OneName {
    /// Last price of today's regular trading, and whether it is of this step.
    last: Option<f64>,
    fresh: bool,
    strength: Strength,
    stance: Stance,
}

/// Averages of the rises and of the falls from step to step.
#[derive(Default)]
struct Strength {
    before: Option<f64>,
    steps: u32,
    rise: f64,
    fall: f64,
}

impl Strength {
    /// `None` before `PERIOD` steps, and where nothing has moved.
    fn step(&mut self, price: f64) -> Option<f64> {
        let change = price - self.before.replace(price)?;
        let (rise, fall) = (change.max(0.0), (-change).max(0.0));
        let new = if self.steps == 0 { 1.0 } else { 1.0 / PERIOD as f64 };
        self.rise += new * (rise - self.rise);
        self.fall += new * (fall - self.fall);
        self.steps += 1;
        let known = self.steps >= PERIOD && self.rise + self.fall > 0.0;
        known.then(|| 100.0 * self.rise / (self.rise + self.fall))
    }
}

/// `None`: stay.
fn wanted(side: i64, strength: f64) -> Option<i64> {
    match side {
        0 if strength < LOW => Some(1),
        0 if strength > HIGH => Some(-1),
        1 if strength >= MIDDLE => Some(0),
        -1 if strength <= MIDDLE => Some(0),
        _ => None,
    }
}

impl RsiScalp {
    pub fn new(rules: Rules, days: impl Into<Days>) -> RsiScalp {
        assert!(rules.minutes > 0, "a step has minutes");
        RsiScalp { rules, days: days.into(), today: None, names: Vec::new() }
    }

    fn step(&mut self, s: Session, may_trade: bool, ctx: &mut Ctx) {
        for (sym, n) in self.names.iter_mut().enumerate() {
            let Some(last) = n.last else { continue };
            let strength = n.strength.step(last);
            let traded = std::mem::take(&mut n.fresh);
            let Some(strength) = strength else { continue };
            if may_trade && (traded || self.rules.minutes > 1) {
                let dollars = self.days.dollars(self.rules.dollars, s.day, &n.stance, last);
                if let (Some(side), Some(dollars)) = (wanted(n.stance.side(), strength), dollars) {
                    n.stance.turn(sym as SymId, side, dollars, last, ctx);
                }
            }
        }
    }
}

const LEAVE_TAG: u64 = 0;

impl Strategy for RsiScalp {
    fn on_start(&mut self, ctx: &mut Ctx) {
        self.names = ctx.names().iter().map(|_| OneName::default()).collect();
    }

    fn on_phase(&mut self, phase: Phase, ctx: &mut Ctx) {
        match phase {
            Phase::Day => {}
            Phase::Open => {
                let s = self.days.session(ctx.now());
                self.today = Some(s);
                self.names.iter_mut().for_each(|n| n.stance.new_day());
                ctx.timer(self.days.leave(s), LEAVE_TAG);
                for minute in (OPEN..=s.close).step_by(self.rules.minutes as usize).skip(1) {
                    ctx.timer(s.day.at(minute), minute as u64);
                }
            }
            Phase::Close => {
                self.today = None;
                self.names.iter_mut().for_each(|n| (n.last, n.fresh) = (None, false));
            }
        }
    }

    fn on_timer(&mut self, _: Ts, tag: u64, ctx: &mut Ctx) {
        let Some(s) = self.today else { return };
        if tag == LEAVE_TAG {
            for (sym, n) in self.names.iter_mut().enumerate() {
                n.stance.leave(sym as SymId, &self.days, ctx);
            }
        } else {
            self.step(s, s.day.at(tag as i64) < self.days.leave(s), ctx);
        }
    }

    fn on_bar(&mut self, b: &Bar, _: &mut Ctx) {
        if self.today.is_some() {
            let n = &mut self.names[b.sym as usize];
            (n.last, n.fresh) = (Some(b.close), true);
        }
    }

    fn on_split(&mut self, sym: SymId, ratio: f64, _: &mut Ctx) {
        let s = &mut self.names[sym as usize].strength;
        s.before = s.before.map(|b| b / ratio);
        (s.rise, s.fall) = (s.rise / ratio, s.fall / ratio);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strength_is_known_after_its_period_and_reads_100_when_all_rose() {
        let mut s = Strength::default();
        let found: Vec<_> = (0..16).map(|i| s.step(100.0 + i as f64)).collect();
        assert_eq!(found.iter().position(Option::is_some), Some(14)); // the 15th price is the 14th change
        assert_eq!(found[15], Some(100.0));
        // one fall of 13 beside rises of 1: averages 13/14 and 13/14
        assert!((s.step(115.0 - 13.0).unwrap() - 50.0).abs() < 1e-9);
    }

    #[test]
    fn a_position_ends_only_at_the_middle() {
        assert_eq!([wanted(0, 29.9), wanted(0, 30.0), wanted(0, 70.1)], [Some(1), None, Some(-1)]);
        assert_eq!([wanted(1, 49.9), wanted(1, 50.0), wanted(-1, 50.0), wanted(-1, 50.1), wanted(1, 80.0)], [None, Some(0), Some(0), None, Some(0)]);
    }
}
