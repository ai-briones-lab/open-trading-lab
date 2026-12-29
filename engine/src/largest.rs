//! The largest companies in equal parts, chosen anew every month: a textbook portfolio and the example of a strategy that holds for months.
//!
//! **Rule.** After the close of the last trading day of a month the candidates are ranked by market value: their number of shares as known on that day
//! (`Counts`, read, not made here) times the closing price. The first `n` are held in equal parts for the next month. On the next trading day everything that
//! is too much is sold at the opening price, and what is missing is bought at the closing price, with the money of the sales.
//! Dividends stay in cash until the next month. A stock that ends pays into the cash as well.
//! A stock that did not trade on the day of the ranking is not ranked. An order counts for its day only; what it did not get is seen to a month later.
use crate::calendar::{Day, NyClock};
use crate::strategy::{Ctx, Strategy};
use crate::types::*;
use crate::units::Usd;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

/// By the last trading day of a month: the candidates and their number of shares, in shares of that day.
pub type Counts = BTreeMap<Day, Vec<(SymId, f64)>>;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rules {
    /// Companies held.
    pub n: usize,
    /// Part of the account that is invested; the rest pays for fees and for prices that moved between the opening and the close.
    pub invested: f64,
}

/// What the account was worth at the close of a day.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Worth {
    pub day: Day,
    pub worth: Usd,
    pub stocks: usize,
}

pub struct Largest {
    rules: Rules,
    counts: Counts,
    clock: NyClock,
    today: Day,
    /// Last price and its day.
    last: BTreeMap<SymId, (Day, f64)>,
    held: BTreeSet<SymId>,
    /// Chosen at the last ranking and not bought yet.
    chosen: Option<Vec<SymId>>,
    out: Arc<Mutex<Vec<Worth>>>,
}

impl Largest {
    pub fn new(rules: Rules, counts: Counts) -> (Largest, Arc<Mutex<Vec<Worth>>>) {
        let out = Arc::default();
        let l = Largest { rules, counts, clock: NyClock::default(), today: Day(0), last: BTreeMap::new(), held: BTreeSet::new(), chosen: None, out: Arc::clone(&out) };
        (l, out)
    }

    /// The largest of the day's candidates that traded today.
    fn rank(&self, list: &[(SymId, f64)]) -> Vec<SymId> {
        let value = |&(sym, shares): &(SymId, f64)| self.last.get(&sym).filter(|p| p.0 == self.today).map(|p| (shares * p.1, sym));
        let mut by_value: Vec<(f64, SymId)> = list.iter().filter_map(value).collect();
        by_value.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
        by_value.into_iter().take(self.rules.n).map(|x| x.1).collect()
    }

    /// Shares of each chosen stock at the last prices.
    fn wanted(&self, chosen: &[SymId], worth: Usd) -> BTreeMap<SymId, u32> {
        let each = worth.dollars() * self.rules.invested / self.rules.n as f64;
        chosen.iter().filter_map(|&s| Some((s, (each / self.last.get(&s)?.1) as u32))).collect()
    }

    /// Orders for the difference to `wanted`, on one side only.
    fn trade(&self, side: Side, kind: OrderKind, wanted: &BTreeMap<SymId, u32>, ctx: &mut Ctx) {
        let Some(purse) = ctx.purse() else { return };
        for &sym in self.held.iter().chain(wanted.keys()).collect::<BTreeSet<_>>() {
            let has = purse.held(sym).count() as u32;
            let want = wanted.get(&sym).copied().unwrap_or(0);
            let qty = match side {
                Side::Buy => want.saturating_sub(has),
                Side::Sell => has.saturating_sub(want),
            };
            if qty > 0 {
                ctx.order(NewOrder { sym, side, qty, kind });
            }
        }
    }
}

impl Strategy for Largest {
    fn on_bar(&mut self, b: &Bar, _: &mut Ctx) {
        self.last.insert(b.sym, (self.clock.split(b.ts).0, b.close));
    }

    fn on_split(&mut self, sym: SymId, ratio: f64, _: &mut Ctx) {
        // the account changes its shares itself; ours is the price they are counted at until the next one
        if let Some(p) = self.last.get_mut(&sym) {
            p.1 /= ratio;
        }
    }

    fn on_fill(&mut self, f: &Fill, ctx: &mut Ctx) {
        if ctx.purse().is_some_and(|p| p.held(f.sym).count() > 0) {
            self.held.insert(f.sym);
        } else {
            self.held.remove(&f.sym);
        }
    }

    fn on_gone(&mut self, sym: SymId, _: f64, _: &mut Ctx) {
        self.held.remove(&sym);
        self.last.remove(&sym);
    }

    fn on_phase(&mut self, phase: Phase, ctx: &mut Ctx) {
        let Some(worth) = ctx.purse().map(|p| p.worth()) else { return };
        match phase {
            Phase::Day => {
                self.today = self.clock.split(ctx.now()).0;
                if let Some(chosen) = &self.chosen {
                    self.trade(Side::Sell, OrderKind::Market, &self.wanted(chosen, worth), ctx);
                }
            }
            Phase::Open => {
                // sent once the sales at the opening price are booked
                if self.chosen.is_some() {
                    ctx.timer(ctx.now() + 2 * MINUTE, 0);
                }
            }
            Phase::Close => {
                self.out.lock().expect("nobody panics while holding it").push(Worth { day: self.today, worth, stocks: self.held.len() });
                self.chosen = self.counts.get(&self.today).map(|list| self.rank(list));
            }
        }
    }

    fn on_timer(&mut self, _: Ts, _: u64, ctx: &mut Ctx) {
        if let (Some(chosen), Some(worth)) = (&self.chosen, ctx.purse().map(|p| p.worth())) {
            self.trade(Side::Buy, OrderKind::AtClose, &self.wanted(chosen, worth), ctx);
        }
    }
}
