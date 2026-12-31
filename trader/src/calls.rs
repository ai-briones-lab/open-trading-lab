//! What a strategy wants now: the same object as in a run on stored prices, given the prices of the last weeks and then those of the last minute.
//!
//! It begins anew every time. Prices of the last minutes are corrected later (`bars`), so a strategy that had kept them would go on with wrong ones; and after a
//! restart there is nothing to restore. Up to the last minute on which its book has acted, its orders are refused. Then it is told what the book holds
//! ([`tl_engine::strategy::Strategy::on_position`]), and what it orders from there on is what it wants. After a break it so goes through all minutes that were missed.
use crate::names::Held;
use crate::Res;
use serde::Deserialize;
use std::cmp::Reverse;
use std::collections::{BTreeMap, BinaryHeap, VecDeque};
use std::sync::Arc;
use tl_engine::calendar::Session;
use tl_engine::daytrade::Days;
use tl_engine::fees::Role;
use tl_engine::noise_area::{self, NoiseArea, Steady};
use tl_engine::rsi_scalp::{self, RsiScalp};
use tl_engine::strategy::{Action, Ctx, Strategy};
use tl_engine::types::{Done, Event, Fill, Name, NewOrder, Ts, MINUTE};
use tl_engine::units::{Price, Shares};
use tl_engine::vwap_trend::VwapTrend;

/// The strategies that can be traded. To add one of your own: a line here and one in `make`.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Rule {
    NoiseArea {
        exit: Exit,
        #[serde(default = "fourteen")]
        days: usize,
        #[serde(default = "thirty")]
        every: usize,
    },
    VwapTrend {},
    RsiScalp {
        minutes: u32,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Exit {
    Band,
    Vwap,
}

fn fourteen() -> usize {
    14
}
fn thirty() -> usize {
    30
}

/// A book of so many dollars makes the strategy order whole shares of anything; how many it gets is decided by the book.
const DOLLARS: f64 = 1e6;
const NO_STEADY: Option<Steady> = None;

impl Rule {
    pub fn check(&self) -> Res<()> {
        match self {
            Rule::NoiseArea { days: 2.., every: 1.., .. } | Rule::VwapTrend {} | Rule::RsiScalp { minutes: 1.. } => Ok(()),
            Rule::NoiseArea { .. } => Err("noise_area: at least 2 days, and checks at least a minute apart".into()),
            Rule::RsiScalp { .. } => Err("rsi_scalp: a step has at least a minute".into()),
        }
    }

    fn make(&self, days: Days) -> Box<dyn Strategy> {
        match *self {
            Rule::NoiseArea { exit, days: n, every } => {
                let exit = match exit {
                    Exit::Band => noise_area::Exit::Band,
                    Exit::Vwap => noise_area::Exit::Vwap,
                };
                Box::new(NoiseArea::new(noise_area::Rules { exit, days: n, every, dollars: DOLLARS, steady: NO_STEADY }, days))
            }
            Rule::VwapTrend {} => Box::new(VwapTrend::new(DOLLARS, days)),
            Rule::RsiScalp { minutes } => Box::new(RsiScalp::new(rsi_scalp::Rules { minutes, dollars: DOLLARS }, days)),
        }
    }

    /// Whether a side that was right some minutes ago is still worth taking. A bet on the turn of a quick move is not: missed, it is left alone.
    fn enters_late(&self) -> bool {
        match self {
            Rule::NoiseArea { .. } | Rule::VwapTrend {} => true,
            Rule::RsiScalp { .. } => false,
        }
    }
}

/// The side a strategy wants to be on, and the price it saw last.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Call {
    /// 1 long, -1 short, 0 nothing.
    pub side: i64,
    pub price: Price,
}

/// `events`: one stock's bars, splits, dividends and phases of the days, in order, up to `now`, a full minute. `acted`: the book has acted on everything up to
/// then. `None`: the strategy wants nothing else than `held`.
pub fn call(rule: &Rule, sessions: &Arc<[Session]>, events: &[Event], acted: Ts, now: Ts, held: Held) -> Res<Option<Call>> {
    // the last price of the day tells how large the book has to look, so that a side always means shares
    let Some(last) = events.iter().rev().find_map(|e| if let Event::Bar(b) = e { Some(b.close) } else { None }) else { return Ok(None) };
    let worth = DOLLARS.max(10.0 * held.0.unsigned_abs() as f64 * last);
    let days = Days::as_paper(sessions.clone(), sessions.iter().map(|s| (s.day, worth)).collect::<BTreeMap<_, _>>());
    let mut run = Run::new(rule.make(days), acted, held);
    run.give(|s, ctx| s.on_start(ctx))?;
    for e in events.iter().take_while(|e| e.ts() <= now) {
        run.until(e.ts())?;
        run.event(e)?;
    }
    run.until(now)?;
    if run.held.side() == held.side() {
        return Ok(None);
    }
    let fresh = run.turned.is_some_and(|t| t > now - MINUTE);
    let side = if fresh || rule.enters_late() { run.held.side() } else { 0 };
    let price = Price::new(run.last).ok_or("a strategy decided without a price")?;
    Ok((side != held.side()).then_some(Call { side, price }))
}

/// A strategy, its clock and its timers. Its orders are refused up to `acted`, and filled at once and whole after it.
struct Run {
    strategy: Box<dyn Strategy>,
    names: [Name; 1],
    now: Ts,
    acted: Ts,
    /// What the book holds, and it was said to the strategy.
    book: Held,
    told: bool,
    held: Held,
    /// When it last ordered.
    turned: Option<Ts>,
    last: f64,
    next_order: u64,
    /// Time, order in which they were set, tag.
    timers: BinaryHeap<Reverse<(Ts, u64, u64)>>,
    set: u64,
}

impl Run {
    fn new(strategy: Box<dyn Strategy>, acted: Ts, book: Held) -> Run {
        let names = [Name { symbol: String::new(), t_active: Ts::MIN }];
        let (now, last) = (Ts::MIN, 0.0);
        Run { strategy, names, now, acted, book, told: false, held: Held::NONE, turned: None, last, next_order: 1, timers: BinaryHeap::new(), set: 0 }
    }

    fn give(&mut self, f: impl FnOnce(&mut dyn Strategy, &mut Ctx)) -> Res<()> {
        let mut todo = Vec::new();
        f(&mut *self.strategy, &mut Ctx::new(self.now, &self.names, &mut self.next_order, &mut todo, None));
        let mut todo = VecDeque::from(todo);
        while let Some(a) = todo.pop_front() {
            let mut more = Vec::new();
            let ctx = &mut Ctx::new(self.now, &self.names, &mut self.next_order, &mut more, None);
            match a {
                Action::Order(id, NewOrder { sym, side, qty, .. }) if self.told => {
                    let price = self.last;
                    self.strategy.on_fill(&Fill { order: id, sym, side, qty, price, ts: self.now, quote: None, role: Role::Took }, ctx);
                    self.strategy.on_done(id, qty, Done::Filled, ctx);
                    self.held = self.held.plus(Held::of(side, Shares::new(qty as u64)));
                    self.turned = Some(self.now);
                }
                Action::Order(id, _) => self.strategy.on_done(id, 0, Done::Rejected, ctx),
                Action::Timer { at, tag } => {
                    self.timers.push(Reverse((at, self.set, tag)));
                    self.set += 1;
                }
                Action::Cancel(_) => {} // no order is ever open
                Action::Exit(..) => return Err("a strategy with exits that rest at the broker cannot be traded yet".into()),
            }
            todo.extend(more);
        }
        Ok(())
    }

    /// The first moment on which the book has not acted has come: from here on orders count.
    fn at(&mut self, t: Ts) -> Res<()> {
        self.now = t;
        if t > self.acted && !self.told {
            self.told = true;
            self.held = self.book;
            let held = self.book.0;
            self.give(|s, ctx| s.on_position(0, held, ctx))?;
        }
        Ok(())
    }

    /// The timers up to a moment. They come before the events of the same moment, as in the engine.
    fn until(&mut self, t: Ts) -> Res<()> {
        while let Some(&Reverse((at, _, tag))) = self.timers.peek().filter(|x| x.0 .0 <= t) {
            self.timers.pop();
            self.at(at.max(self.now))?;
            self.give(|s, ctx| s.on_timer(at, tag, ctx))?;
        }
        self.at(t.max(self.now))
    }

    fn event(&mut self, e: &Event) -> Res<()> {
        match *e {
            Event::Bar(b) => {
                self.last = b.close;
                self.give(|s, ctx| s.on_bar(&b, ctx))
            }
            Event::Phase { phase, .. } => self.give(|s, ctx| s.on_phase(phase, ctx)),
            Event::Split { sym, ratio, .. } => self.give(|s, ctx| s.on_split(sym, ratio, ctx)),
            Event::Dividend { sym, a_share, .. } => self.give(|s, ctx| s.on_dividend(sym, a_share, ctx)),
            Event::Gone { .. } | Event::Halt { .. } | Event::Resume { .. } | Event::Stop { .. } | Event::Quote(_) | Event::Trade(_) => {
                Err("live prices are minutes only".into())
            }
        }
    }
}
