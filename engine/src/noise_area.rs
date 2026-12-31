//! Noise-area momentum (Zarattini, Aziz and Barbon 2024) on minute bars: the price leaves the range that is usual for the time of day, and we go with it.
//!
//! At 10:00 and `Rules::every` so many minutes after it, until half an hour before the close, on the last price: the usual move is the mean of
//! |price / open - 1| at that time over the last `Rules::days` trading days, five sevenths of which had it (days that end early lack the afternoon). The band reaches that far above
//! the higher and below the lower of today's open and yesterday's close (less a dividend paid today). Above it we are long, below it short, inside it flat.
//! `Exit::Vwap` also wants the price on our side of the day's average price. Out at the close.
//!
//! All that is used was known at the check: bars are seen when they are over, and the day enters the means and deviations at its close.
use crate::calendar::{Session, OPEN};
use crate::daytrade::{Days, Stance};
use crate::strategy::{Ctx, Strategy};
use crate::types::*;
use std::collections::VecDeque;

/// Daily returns behind `Steady`.
const RETURNS: usize = 14;
/// The first check is so long after the opening, the last so long before the close.
const HALF_HOUR: i64 = 30;
/// Of the timer; the checks count from 0.
const LEAVE_TAG: u64 = u64::MAX;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exit {
    /// Back inside the band.
    Band,
    /// Also on the wrong side of the day's average price.
    Vwap,
}

/// Dollars times `daily` over the deviation of the last daily returns, at most `most` times the dollars.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Steady {
    pub daily: f64,
    pub most: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rules {
    pub exit: Exit,
    /// Days behind the usual move; the paper has 14.
    pub days: usize,
    /// Minutes from check to check; the paper has 30.
    pub every: usize,
    pub dollars: f64,
    pub steady: Option<Steady>,
}

pub struct NoiseArea {
    rules: Rules,
    days: Days,
    /// During regular trading.
    today: Option<Session>,
    names: Vec<OneName>,
}

#[derive(Default)]
struct OneName {
    /// Of today's regular trading: first and last price, dollars and shares traded.
    open: Option<f64>,
    last: f64,
    dollars: f64,
    shares: f64,
    /// Of the last trading day, in today's shares.
    before: Option<f64>,
    dividend: f64,
    /// By check, up to the last one of the day.
    moves: Vec<Option<f64>>,
    past_moves: VecDeque<Vec<Option<f64>>>,
    returns: VecDeque<f64>,
    stance: Stance,
}

impl Rules {
    /// Of `days`, so many must have had the time of the check.
    fn least(&self) -> usize {
        ((self.days as f64 * 10.0 / 14.0).round_ties_even() as usize).max(2)
    }
    fn minute(&self, check: usize) -> i64 {
        OPEN + HALF_HOUR + (check * self.every) as i64
    }
}

impl NoiseArea {
    pub fn new(rules: Rules, days: impl Into<Days>) -> NoiseArea {
        assert!(rules.every > 0, "checks are minutes apart");
        NoiseArea { rules, days: days.into(), today: None, names: Vec::new() }
    }

    fn check(&mut self, k: usize, s: Session, ctx: &mut Ctx) {
        let minute = self.rules.minute(k);
        for (sym, n) in self.names.iter_mut().enumerate() {
            let Some(open) = n.open else { continue };
            n.moves.resize(k, None);
            n.moves.push(Some((n.last / open - 1.0).abs()));
            if minute > s.close - HALF_HOUR {
                continue; // noted for the days to come
            }
            let dollars = self.days.dollars(self.rules.dollars, s.day, &n.stance, n.last);
            let (Some(side), Some(dollars), Some(part)) = (n.side(k, open, &self.rules), dollars, n.part(&self.rules)) else { continue };
            n.stance.turn(sym as SymId, side, dollars * part, n.last, ctx);
        }
    }

    fn leave(&mut self, ctx: &mut Ctx) {
        for (sym, n) in self.names.iter_mut().enumerate() {
            n.stance.leave(sym as SymId, &self.days, ctx);
        }
    }
}

impl OneName {
    /// 1 long, -1 short, 0 flat; `None` before enough days are known.
    fn side(&self, k: usize, open: f64, r: &Rules) -> Option<i64> {
        let usual: Vec<f64> = self.past_moves.iter().filter_map(|d| *d.get(k)?).collect();
        if usual.len() < r.least() {
            return None;
        }
        let usual = usual.iter().sum::<f64>() / usual.len() as f64;
        let before = self.before.map_or(open, |b| b - self.dividend);
        let (mut above, mut below) = (open.max(before) * (1.0 + usual), open.min(before) * (1.0 - usual));
        if r.exit == Exit::Vwap && self.shares > 0.0 {
            let average = self.dollars / self.shares;
            (above, below) = (above.max(average), below.min(average));
        }
        Some((self.last > above) as i64 - (self.last < below) as i64)
    }

    /// Of the dollars of a position.
    fn part(&self, r: &Rules) -> Option<f64> {
        let Some(s) = r.steady else { return Some(1.0) };
        if self.returns.len() < RETURNS {
            return None;
        }
        let n = self.returns.len() as f64;
        let mean = self.returns.iter().sum::<f64>() / n;
        let deviation = (self.returns.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / (n - 1.0)).sqrt();
        Some((s.daily / deviation).min(s.most))
    }

    fn end_day(&mut self, days: usize) {
        if let Some(open) = self.open.take() {
            let gained = self.before.map_or(self.last / open, |b| (self.last + self.dividend) / b) - 1.0;
            keep(&mut self.returns, gained, RETURNS);
            keep(&mut self.past_moves, std::mem::take(&mut self.moves), days);
            self.before = Some(self.last);
            (self.dollars, self.shares, self.dividend) = (0.0, 0.0, 0.0);
        }
    }
}

fn keep<T>(past: &mut VecDeque<T>, x: T, most: usize) {
    past.push_back(x);
    if past.len() > most {
        past.pop_front();
    }
}

impl Strategy for NoiseArea {
    fn on_start(&mut self, ctx: &mut Ctx) {
        self.names = ctx.names().iter().map(|_| OneName::default()).collect();
    }

    fn on_phase(&mut self, phase: Phase, ctx: &mut Ctx) {
        match phase {
            Phase::Day => {}
            Phase::Open => {
                let s = self.days.session(ctx.now());
                self.today = Some(s);
                for (k, minute) in (0..).map(|k| (k, self.rules.minute(k))).take_while(|&(_, m)| m <= s.close) {
                    ctx.timer(s.day.at(minute), k as u64);
                }
                self.names.iter_mut().for_each(|n| n.stance.new_day());
                ctx.timer(self.days.leave(s), LEAVE_TAG);
            }
            Phase::Close => {
                self.today = None;
                self.names.iter_mut().for_each(|n| n.end_day(self.rules.days));
            }
        }
    }

    fn on_timer(&mut self, _: Ts, tag: u64, ctx: &mut Ctx) {
        match self.today {
            Some(_) if tag == LEAVE_TAG => self.leave(ctx),
            Some(s) => self.check(tag as usize, s, ctx),
            None => {}
        }
    }

    fn on_bar(&mut self, b: &Bar, _: &mut Ctx) {
        if self.today.is_some() {
            let n = &mut self.names[b.sym as usize];
            n.open.get_or_insert(b.open);
            n.last = b.close;
            n.dollars += b.vwap * b.volume;
            n.shares += b.volume;
        }
    }

    fn on_split(&mut self, sym: SymId, ratio: f64, _: &mut Ctx) {
        let n = &mut self.names[sym as usize];
        n.before = n.before.map(|b| b / ratio);
        n.dividend /= ratio;
    }

    fn on_dividend(&mut self, sym: SymId, a_share: f64, _: &mut Ctx) {
        self.names[sym as usize].dividend += a_share;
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
