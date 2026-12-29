//! Which splits, dividends and spin-offs hit a series of bars, and on which bar.
//!
//! A split is looked up under the ticker the stock carried that day, under its other tickers and by its CUSIP, and placed on the bar where
//! the raw price shows it. A payment of at least `LARGE` of the price is booked so that the day's return is the holder's; the usual
//! factor, 1 - payment / close before, magnifies the return the more the larger the payment is.
use crate::actions::{issued, Action, Kind};
use crate::tickers::{Run, TickerHistory, SLACK};
use crate::Ticker;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use tl_engine::calendar::Day;

/// |log ratio| under which the price cannot tell (stock dividends, 6 for 5).
const SMALL: f64 = 0.18;
/// Bars around the ex-date searched for the price step, in this order.
const SHIFTS: [i64; 11] = [0, 1, -1, 2, -2, 3, -3, 4, -4, 5, -5];
/// A spin-off value that leaves a day's return beyond this is not trusted.
const SPIN_LIMIT: f64 = 0.25;
const LARGE: f64 = 0.05;
/// A split and a payment that belong together leave a holder with what he had, within this (log) ...
const NEUTRAL: f64 = 0.10;
/// ... and are listed within this many days of each other.
const TOGETHER: i32 = 10;
/// A listed split that leaves a step larger than this needs a source.
const BEYOND: f64 = 2.0;
/// A payment that takes the price below this share of itself must show in the price.
const BIG_CASH: f64 = 0.8;

/// A listed split; `ratio` new shares for one old.
#[derive(Clone, Debug)]
pub struct Split {
    pub symbol: Ticker,
    pub ex: Day,
    pub ratio: f64,
    pub source: &'static str,
    pub old_cusip: Option<Ticker>,
    pub new_cusip: Option<Ticker>,
    pub id: Option<Ticker>,
}

impl Split {
    fn of(a: &Action) -> Option<Split> {
        let (symbol, ex, ratio, source, old, new) = match a.kind {
            Kind::ForwardSplit | Kind::ReverseSplit => (&a.symbol, a.ex, a.new_rate? / a.old_rate?, a.kind.name(), &a.old_cusip, &a.new_cusip),
            Kind::StockDividend => (&a.symbol, a.ex, a.rate?, a.kind.name(), &a.old_cusip, &a.new_cusip),
            Kind::StockMerger | Kind::StockAndCashMerger if a.takes_over_itself() =>
                (&a.acquiree_symbol, a.effective, a.acquirer_rate? / a.acquiree_rate?, "share_exchange", &a.acquiree_cusip, &a.acquirer_cusip),
            _ => return None,
        };
        let s = Split { symbol: issued(symbol.as_ref()?), ex: ex?, ratio, source, old_cusip: old.clone(), new_cusip: new.clone(), id: a.id.clone() };
        (ratio.is_finite() && ratio > 0.0 && ratio != 1.0).then_some(s)
    }
    fn cusips(&self) -> impl Iterator<Item = &Ticker> {
        self.old_cusip.iter().chain(&self.new_cusip)
    }
}

/// How a split was found; the surest first. The last two need a price step that fits.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum How {
    /// under the ticker the stock carried that day
    Ticker,
    /// under another of its tickers
    Linked,
    /// by its CUSIP only
    Cusip,
}

impl How {
    pub fn name(self) -> &'static str {
        match self {
            How::Ticker => "ticker",
            How::Linked => "linked",
            How::Cusip => "cusip",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Candidate {
    pub split: Split,
    pub listed_under: Ticker,
    pub how: How,
}

/// The listed splits, looked up for one stock.
pub struct SplitBook {
    splits: Vec<Split>,
    by_ticker: HashMap<Ticker, Vec<usize>>,
    by_cusip: HashMap<Ticker, BTreeSet<usize>>,
}

impl SplitBook {
    pub fn new(actions: &[Action]) -> SplitBook {
        // a listed ratio first, then the exchanges a company makes with itself, as the order decides which of two equal ones stays
        let mut splits: Vec<Split> = actions.iter().filter(|a| !a.kind.merges()).chain(actions.iter().filter(|a| a.kind.merges())).filter_map(Split::of).collect();
        let without = |s: &Split| s.new_cusip.as_ref().is_none_or(|c| c.chars().count() != 9);
        splits.sort_by(|a, b| (&a.symbol, a.ex).cmp(&(&b.symbol, b.ex)).then(a.ratio.total_cmp(&b.ratio)).then(without(a).cmp(&without(b))));
        splits.dedup_by(|b, a| a.symbol == b.symbol && a.ex == b.ex && a.ratio == b.ratio);
        let (mut by_ticker, mut by_cusip): (HashMap<_, Vec<_>>, HashMap<_, BTreeSet<_>>) = Default::default();
        for (i, s) in splits.iter().enumerate() {
            by_ticker.entry(s.symbol.clone()).or_default().push(i);
            for q in s.cusips() {
                if q.chars().count() == 9 && q.chars().collect::<HashSet<_>>().len() > 2 {
                    by_cusip.entry(q.clone()).or_default().insert(i);
                }
            }
        }
        SplitBook { splits, by_ticker, by_cusip }
    }

    /// The ticker and the ex-date of every split.
    pub fn listed(&self) -> impl Iterator<Item = (&Ticker, Day)> {
        self.splits.iter().map(|s| (&s.symbol, s.ex))
    }

    /// Splits that may belong to a stock whose bars are filed under `runs`.
    pub fn candidates(&self, runs: &[Run], cusips: &[Ticker], history: &TickerHistory) -> Vec<Candidate> {
        let (Some(first), Some(last)) = (runs.iter().map(|r| r.first).min(), runs.iter().map(|r| r.last).max()) else { return Vec::new() };
        let mut found: Vec<(usize, How, Ticker)> = Vec::new();
        let mut seen: HashSet<usize> = HashSet::new();
        for r in runs {
            for s in history.spans(&r.ticker, first, r.last) {
                for &i in self.by_ticker.get(&s.ticker).into_iter().flatten() {
                    let x = self.splits[i].ex;
                    let own = s.from.0 - SLACK <= x.0 && x.0 <= s.to.0 + SLACK && r.first.0 - SLACK <= x.0;
                    if own && first < x && x <= last && seen.insert(i) {
                        found.push((i, How::Ticker, s.ticker.clone()));
                    }
                }
            }
        }
        let mut todo: Vec<Ticker> = cusips.iter().filter(|q| !q.is_empty()).cloned().collect();
        todo.extend(found.iter().flat_map(|(i, ..)| self.splits[*i].cusips().cloned()));
        let within = |i: usize| first < self.splits[i].ex && self.splits[i].ex <= last;
        for t in history.linked(&runs.iter().map(|r| r.ticker.clone()).collect::<Vec<_>>(), first) {
            for &i in self.by_ticker.get(&t).into_iter().flatten() {
                if within(i) && seen.insert(i) {
                    found.push((i, How::Linked, t.clone()));
                }
            }
        }
        let mut asked: HashSet<Ticker> = HashSet::new();
        while let Some(q) = todo.pop() {
            if !asked.insert(q.clone()) {
                continue;
            }
            for &i in self.by_cusip.get(&q).into_iter().flatten() {
                if within(i) && seen.insert(i) {
                    found.push((i, How::Cusip, self.splits[i].symbol.clone()));
                    todo.extend(self.splits[i].cusips().cloned());
                }
            }
        }
        let mut out: Vec<Candidate> = found.into_iter().map(|(i, how, listed_under)| Candidate { split: self.splits[i].clone(), listed_under, how }).collect();
        out.sort_by_key(|c| (c.how, c.split.ex));
        out
    }
}

/// What became of a listed split, a payment or a day entered by hand.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// the price steps by it
    Fits,
    /// the step is nearer to the split than to none: the stock moved a lot that day
    Moved,
    /// the ratio is too small for the price to tell
    Small,
    Duplicate,
    NoStep,
    /// it and a payment of those days together leave the price where it was
    WithPayment,
    /// the day gets the return of a holder, as entered by hand
    TotalReturn,
    /// the day gets the market's return: the value is not known
    MarketReturn,
    /// holders also got something without a price
    Unmeasured,
    /// an exchange of shares is proven, its ratio is not known
    NoRatio,
}

impl Verdict {
    pub fn name(self) -> &'static str {
        match self {
            Verdict::Fits => "fits",
            Verdict::Moved => "moved",
            Verdict::Small => "small",
            Verdict::Duplicate => "duplicate",
            Verdict::NoStep => "no_step",
            Verdict::WithPayment => "with_payment",
            Verdict::TotalReturn => "total_return",
            Verdict::MarketReturn => "market_return",
            Verdict::Unmeasured => "unmeasured",
            Verdict::NoRatio => "no_ratio",
        }
    }
}

/// One listed split looked at, payment the price never shows, or day entered by hand.
#[derive(Clone, Debug)]
pub struct Looked {
    pub ex: Day,
    pub candidate: Option<Candidate>,
    pub source: String,
    pub listed_under: Option<Ticker>,
    pub verdict: Verdict,
    /// bar on which it takes effect
    pub row: Option<usize>,
    pub step_open: f64,
    pub step_close: f64,
    /// why somebody has to look at it and enter what a source says
    pub review: Option<String>,
}

/// One stock's bars in order of the days, raw prices.
pub struct Series<'a> {
    pub day: &'a [Day],
    pub open: &'a [f64],
    pub close: &'a [f64],
}

impl Series<'_> {
    /// First bar on or after a day.
    pub fn at(&self, d: Day) -> usize {
        self.day.partition_point(|x| *x < d)
    }
    fn inside(&self, i: usize) -> bool {
        0 < i && i < self.day.len()
    }
}

/// Log step from the previous close to the open and to the close, without the cash paid that day.
fn step(s: &Series, i: usize, cash: &HashMap<usize, f64>) -> (f64, f64) {
    let m = cash.get(&i).copied().unwrap_or(1.0);
    let of = |x: f64| if x > 0.0 && s.close[i - 1] > 0.0 { (x / s.close[i - 1] / m).ln() } else { f64::NAN };
    (of(s.open[i]), of(s.close[i]))
}

/// How far the nearer of both steps is from a split in the ratio `v` (log).
fn miss(st: (f64, f64), v: f64) -> f64 {
    (st.0 + v.ln()).abs().min((st.1 + v.ln()).abs()).min(9.0)
}

fn close_ratio(a: f64, b: f64, scale: f64) -> bool {
    (a / b).ln().abs() < 0.05 * scale.ln().abs().max(0.05)
}

/// Several splits of one day (5 for 1 with 1 for 10): their product, by day.
fn joint(cand: &[Candidate]) -> HashMap<Day, f64> {
    let mut by: BTreeMap<Day, Vec<f64>> = BTreeMap::new();
    for c in cand.iter().filter(|c| c.how == How::Ticker) {
        let v = by.entry(c.split.ex).or_default();
        if !v.iter().any(|x| close_ratio(c.split.ratio, *x, *x)) {
            v.push(c.split.ratio);
        }
    }
    by.into_iter().filter(|(_, v)| v.len() > 1).map(|(d, v)| (d, v.iter().product())).collect()
}

/// The bar on which each candidate takes effect: its ex-date or up to five bars around it, where the step to the open or to the close fits
/// within a quarter of the ratio (log). One listed under the ticker of the day is also placed on its ex-date when the step is nearer to the
/// split than to none, and when the ratio is too small for the price to tell.
pub fn place_splits(s: &Series, cand: &[Candidate], cash: &HashMap<usize, f64>) -> Vec<Looked> {
    let joint = joint(cand);
    let (mut out, mut used, mut taken): (Vec<Looked>, Vec<(Day, f64)>, HashSet<usize>) = Default::default();
    for c in cand {
        let (ex, v, own) = (c.split.ex, c.split.ratio, c.how == How::Ticker);
        let i0 = s.at(ex);
        let mut rec = Looked {
            ex, candidate: Some(c.clone()), source: c.split.source.into(), listed_under: Some(c.listed_under.clone()), verdict: Verdict::NoStep, row: None,
            step_open: f64::NAN, step_close: f64::NAN, review: None,
        };
        let shown = |i: usize| {
            let x = step(s, i, cash);
            (x.0.exp(), x.1.exp())
        };
        if used.iter().any(|(d, u)| close_ratio(v, *u, v) && (ex.0 - d.0).abs() <= 2 * SLACK) {
            rec.verdict = Verdict::Duplicate;
            out.push(rec);
            continue;
        }
        if s.inside(i0) {
            (rec.step_open, rec.step_close) = shown(i0);
        }
        if let Some((i, why)) = place(s, i0, c, cash, joint.get(&ex).copied(), &taken) {
            if own || v.ln().abs() > SMALL {
                (rec.row, rec.verdict) = (Some(i), why);
                (rec.step_open, rec.step_close) = shown(i);
                used.push((ex, v));
                if !joint.contains_key(&ex) {
                    taken.insert(i);
                }
            }
        }
        out.push(rec);
    }
    out
}

fn place(s: &Series, i0: usize, c: &Candidate, cash: &HashMap<usize, f64>, joint: Option<f64>, taken: &HashSet<usize>) -> Option<(usize, Verdict)> {
    let (v, own) = (c.split.ratio, c.how == How::Ticker && s.inside(i0));
    let size = v.ln().abs();
    let at = |i: usize| step(s, i, cash);
    if let (true, Some(all)) = (own, joint) {
        if miss(at(i0), all) < (0.25 * all.ln().abs()).max(0.03).min(miss(at(i0), v)) {
            return Some((i0, Verdict::Fits));
        }
    }
    for shift in SHIFTS {
        let i = i0 as i64 + shift;
        if i <= 0 || i >= s.day.len() as i64 || taken.contains(&(i as usize)) || (s.day[i as usize].0 - c.split.ex.0).abs() > 15 {
            continue;
        }
        if shift != 0 && size <= SMALL {
            break;
        }
        if miss(at(i as usize), v) < (0.25 * size).max(0.03) {
            return Some((i as usize, Verdict::Fits));
        }
    }
    if !own {
        return None;
    }
    let st = at(i0);
    let first = if st.0.is_finite() { st.0 } else { st.1 }; // the open: the least time for news to move it
    if size <= SMALL {
        return (!(miss(st, v) > 0.06 && miss(st, 1.0) < miss(st, v) - 0.03)).then_some((i0, Verdict::Small));
    }
    ((first + v.ln()).abs() < first.abs()).then_some((i0, Verdict::Moved))
}

/// A cash payment, or a spun-off company at its price; dollars a share.
#[derive(Clone, Debug)]
pub struct Payment {
    pub symbol: Ticker,
    pub ex: Day,
    pub split: bool,
    pub value: f64,
    pub source: String,
}

/// What a source says about a day, entered by hand; it replaces whatever is listed.
#[derive(Clone, Debug)]
pub enum ByHand {
    /// what a holder of one share has after it: shares of the same stock, and dollars (cash, and other companies' shares at their price)
    Holding { why: String, own: f64, paid: f64 },
    /// holders also got something nobody can put a price on: the return stays that of the price
    Unmeasured(String),
    /// a spin-off whose value is not known: the market's return
    Market(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EventKind {
    /// `value` new shares for one
    Split,
    /// `value` dollars a share
    Cash,
    /// `value` is the factor of the earlier prices itself
    Factor,
}

impl EventKind {
    pub fn name(self) -> &'static str {
        match self {
            EventKind::Split => "split",
            EventKind::Cash => "cash",
            EventKind::Factor => "factor",
        }
    }
}

/// An adjustment applied on the bar of `day`.
#[derive(Clone, Debug)]
pub struct Event {
    pub day: Day,
    pub kind: EventKind,
    pub value: f64,
    pub source: String,
    pub symbol: Option<Ticker>,
    pub why: String,
}

/// A number as Python's `%g` writes it: six digits, no zeros behind.
pub fn short(x: f64) -> String {
    if x == 0.0 || !x.is_finite() {
        return format!("{x}");
    }
    let e = format!("{x:.5e}");
    let exp: i32 = e.split_once('e').and_then(|(_, p)| p.parse().ok()).unwrap_or(0);
    let trim = |s: &str| if s.contains('.') { s.trim_end_matches('0').trim_end_matches('.').to_string() } else { s.to_string() };
    if (-4..6).contains(&exp) {
        trim(&format!("{x:.*}", (5 - exp) as usize))
    } else {
        let sign = if exp < 0 { '-' } else { '+' };
        format!("{}e{sign}{:02}", trim(e.split('e').next().unwrap_or("")), exp.abs())
    }
}

/// All that can change the price scale of a stock.
pub struct Matcher<'a> {
    pub history: &'a TickerHistory,
    pub splits: SplitBook,
    pub payments: HashMap<Ticker, Vec<Payment>>,
    /// the market's return of a day
    pub market: HashMap<Day, f64>,
    /// listed splits whose ratio a filing states: ticker listed under, ex-date
    pub confirmed: &'a HashSet<(Ticker, Day)>,
}

/// One stock as `Matcher::events` works on it.
struct Work<'a> {
    s: &'a Series<'a>,
    by_hand: BTreeMap<usize, &'a ByHand>,
    keep: Vec<Event>,
    notes: Vec<Looked>,
    cash: HashMap<usize, f64>,
    /// spin-offs whose value does not fit the price
    doubtful: Vec<(usize, Payment)>,
}

impl Work<'_> {
    fn covered(&self, d: Day) -> bool {
        self.by_hand.keys().any(|i| (self.s.day[*i].0 - d.0).abs() <= TOGETHER)
    }
    fn note(&mut self, ex: Day, i: usize, source: String, verdict: Verdict, symbol: Option<Ticker>, review: Option<String>, row: Option<usize>) {
        let (o, c, before) = (self.s.open[i], self.s.close[i], self.s.close[i - 1]);
        self.notes.push(Looked { ex, candidate: None, source, listed_under: symbol, verdict, row, step_open: o / before, step_close: c / before, review });
    }

    fn pay(&mut self, p: &Payment, own: bool, cand: &[Candidate]) {
        let (s, mut i) = (self.s, self.s.at(p.ex));
        if !s.inside(i) || self.by_hand.contains_key(&i) {
            return;
        }
        let spin = p.source.starts_with("spin_offs");
        if !p.split {
            let before = s.close[i - 1];
            if (spin || p.value > LARGE * before) && self.covered(p.ex) {
                return;
            }
            if spin && ((s.close[i] + p.value) / before - 1.0).abs() > SPIN_LIMIT {
                self.doubtful.push((i, p.clone()));
                return;
            }
            if !spin && 1.0 - p.value / before < BIG_CASH {
                match place_cash(s, i, p.value, cand) {
                    Some(j) => i = j,
                    None => {
                        self.note(p.ex, i, format!("{} {} without a price step", p.source, short(p.value)), Verdict::NoStep, Some(p.symbol.clone()), None, None);
                        return;
                    }
                }
            }
            let m = 1.0 - p.value / s.close[i - 1];
            if 0.0 < m && m < 1.0 {
                *self.cash.entry(i).or_insert(1.0) *= m;
            }
        }
        let kind = if p.split { EventKind::Split } else { EventKind::Cash };
        let why = if own { "own ticker" } else { "old ticker" };
        self.keep.push(Event { day: s.day[i], kind, value: p.value, source: p.source.clone(), symbol: Some(p.symbol.clone()), why: why.into() });
    }

    /// Books a split that the price shows, or one that it does not show because a payment of those days made up for it.
    fn split(&mut self, r: &mut Looked, c: &Candidate, own: bool, pay: &[(Payment, bool)], confirmed: bool) {
        let (s, v) = (self.s, c.split.ratio);
        let why = if own { "own ticker" } else if c.how != How::Cusip { "old ticker" } else { "cusip" };
        let event = |i: usize| Event { day: s.day[i], kind: EventKind::Split, value: v, source: c.split.source.into(), symbol: Some(c.listed_under.clone()), why: why.into() };
        if let Some(i) = r.row {
            self.keep.push(event(i));
            let known = confirmed || c.split.id.as_ref().is_some_and(|i| i.contains("SEC "));
            if r.verdict == Verdict::Moved && !known && (r.step_open * v).ln().abs() > BEYOND.ln() {
                r.review = Some(format!("split {} leaves a step of {:.2}", short(v), r.step_open * v));
            }
            return;
        }
        let i = s.at(r.ex);
        if r.verdict != Verdict::NoStep || c.how != How::Ticker || !s.inside(i) {
            return;
        }
        let before = s.close[i - 1];
        let with: Vec<&Payment> = pay.iter().map(|x| &x.0).filter(|p| !p.split && (p.ex.0 - r.ex.0).abs() <= TOGETHER && p.value > 0.02 * before).collect();
        let paid: f64 = with.iter().map(|p| p.value).sum();
        let left = |x: f64| ((x * v + paid) / before).ln().abs();
        if paid == 0.0 || left(s.open[i]).min(left(s.close[i])) > NEUTRAL {
            let and = if paid != 0.0 { format!(", nor with a payment of {}", short(paid)) } else { String::new() };
            r.review = Some(format!("split {} the price does not show{and}", short(v)));
            return;
        }
        let got = |value: f64, source: &str| with.iter().any(|p| p.value == value && p.source == source);
        self.keep.retain(|e| !(e.kind == EventKind::Cash && got(e.value, &e.source) && (e.day.0 - r.ex.0).abs() <= 3 * TOGETHER));
        for p in &with {
            self.keep.push(Event { day: s.day[i], kind: EventKind::Cash, value: p.value, source: p.source.clone(), symbol: Some(p.symbol.clone()), why: "with a split".into() });
        }
        self.keep.push(event(i));
        (r.row, r.verdict) = (Some(i), Verdict::WithPayment);
        self.doubtful.retain(|(_, p)| !got(p.value, &p.source));
        self.notes.retain(|n| !with.iter().any(|p| n.source == format!("{} {} without a price step", p.source, short(p.value))));
    }

    fn hand(&mut self, market: &HashMap<Day, f64>) {
        for (i, what) in std::mem::take(&mut self.by_hand) {
            let (day, before, c) = (self.s.day[i], self.s.day[i - 1], self.s.close);
            self.keep.retain(|e| !(before < e.day && e.day <= day));
            let (gross, why, verdict) = match what {
                ByHand::Unmeasured(why) => {
                    self.note(day, i, why.clone(), Verdict::Unmeasured, None, None, Some(i));
                    continue;
                }
                ByHand::Holding { why, own, paid } => ((c[i] * own + paid) / c[i - 1], why, Verdict::TotalReturn),
                ByHand::Market(why) => (1.0 + market.get(&day).copied().unwrap_or(0.0), why, Verdict::MarketReturn),
            };
            self.keep.push(Event { day, kind: EventKind::Factor, value: c[i] / c[i - 1] / gross, source: verdict.name().into(), symbol: None, why: why.clone() });
            self.note(day, i, why.clone(), verdict, None, None, Some(i));
        }
    }
}

/// Bar on which a large payment left the price: its ex-date, or (due bills, wrong dates) one of the ten bars after or five before.
fn place_cash(s: &Series, i0: usize, value: f64, cand: &[Candidate]) -> Option<usize> {
    let mut split: HashMap<usize, f64> = HashMap::new();
    for c in cand.iter().filter(|c| c.how == How::Ticker) {
        *split.entry(s.at(c.split.ex)).or_insert(0.0) -= c.split.ratio.ln();
    }
    let look = |i: i64| {
        let i = usize::try_from(i).ok().filter(|i| s.inside(*i) && s.open[*i] > 0.0 && value < s.close[*i - 1])?;
        Some((i, (s.open[i] / s.close[i - 1]).ln() - split.get(&i).copied().unwrap_or(0.0), (1.0 - value / s.close[i - 1]).ln()))
    };
    let i0 = i0 as i64;
    if let Some((i, seen, due)) = look(i0) {
        if (seen - due).abs() < seen.abs() {
            return Some(i);
        }
    }
    (1..=10).map(|k| i0 + k).chain((1..=5).map(|k| i0 - k)).filter_map(look).find(|(_, seen, due)| (seen - due).abs() < 0.25 * due.abs()).map(|x| x.0)
}

/// The events with every payment of at least `LARGE` of the price turned into the factor that leaves the holder's return of that day; the
/// splits of the day stay beside it.
fn holders_return(keep: Vec<Event>, s: &Series) -> Vec<Event> {
    let mut days: Vec<(usize, Vec<Event>)> = Vec::new();
    for e in keep {
        let i = s.at(e.day);
        match days.iter_mut().find(|d| d.0 == i) {
            Some(d) => d.1.push(e),
            None => days.push((i, vec![e])),
        }
    }
    let mut out = Vec::new();
    for (i, es) in days {
        let paid: Vec<&Event> = es.iter().filter(|e| e.kind == EventKind::Cash).collect();
        let total: f64 = paid.iter().map(|e| e.value).sum();
        if paid.is_empty() || !s.inside(i) || total < LARGE * s.close[i - 1] {
            out.extend(es);
            continue;
        }
        let worth = s.close[i] * es.iter().filter(|e| e.kind == EventKind::Split).map(|e| e.value).product::<f64>();
        let sources: BTreeSet<&str> = paid.iter().map(|e| e.source.as_str()).collect();
        let why = format!("payment of {}, with what holders got: {}", short(total), sources.into_iter().collect::<Vec<_>>().join(" + "));
        let e = Event { day: es[0].day, kind: EventKind::Factor, value: worth / (worth + total), source: "total_return".into(), symbol: paid[0].symbol.clone(), why };
        out.extend(es.into_iter().filter(|e| e.kind != EventKind::Cash));
        out.push(e);
    }
    out
}

impl Matcher<'_> {
    /// The payments of a stock, each with whether it is listed under a ticker of its bars.
    fn payments_of(&self, runs: &[Run], first: Day, last: Day) -> Vec<(Payment, bool)> {
        let mut out: Vec<(Payment, bool)> = Vec::new();
        for r in runs {
            for s in self.history.spans(&r.ticker, first, r.last) {
                for p in self.payments.get(&s.ticker).into_iter().flatten() {
                    let x = p.ex;
                    let own = x.0 >= s.from.0 - SLACK && x.0 <= s.to.0 + SLACK && x.0 >= r.first.0 - SLACK;
                    let there = || out.iter().any(|(q, _)| q.ex == x && q.split == p.split && q.value == p.value);
                    if own && x > first && x <= last && !there() {
                        out.push((p.clone(), runs.iter().any(|r| r.ticker == s.ticker)));
                    }
                }
            }
        }
        out.sort_by_key(|p| p.0.ex);
        out
    }

    /// Every adjustment of a stock, in order of the days, and what was looked at. `others`: days of splits listed for this ticker that are
    /// another company's.
    pub fn events(&self, s: &Series, runs: &[Run], cusips: &[Ticker], extra: &BTreeMap<Day, ByHand>, others: &HashSet<Day>) -> (Vec<Event>, Vec<Looked>) {
        let (first, last) = (s.day[0], s.day[s.day.len() - 1]);
        let by_hand = extra.iter().filter(|(d, _)| s.inside(s.at(**d)) && s.day[s.at(**d)] == **d).map(|(d, w)| (s.at(*d), w)).collect();
        let mut w = Work { s, by_hand, keep: Vec::new(), notes: Vec::new(), cash: HashMap::new(), doubtful: Vec::new() };
        let mut cand = self.splits.candidates(runs, cusips, self.history);
        cand.retain(|c| !w.covered(c.split.ex) && !others.contains(&c.split.ex));
        let pay = self.payments_of(runs, first, last);
        pay.iter().for_each(|(p, own)| w.pay(p, *own, &cand));
        let mut log = place_splits(s, &cand, &w.cash);
        for (r, c) in log.iter_mut().zip(&cand) {
            let own = runs.iter().any(|r| r.ticker == c.listed_under);
            w.split(r, c, own, &pay, self.confirmed.contains(&(c.listed_under.clone(), c.split.ex)));
        }
        for (i, p) in std::mem::take(&mut w.doubtful) {
            // a split that fits the price explains the day; the spin-off record does not
            if !w.keep.iter().any(|e| e.kind == EventKind::Split && e.day == s.day[i]) {
                let review = format!("{} worth {} does not fit the price", p.source, short(p.value));
                w.note(p.ex, i, p.source.clone(), Verdict::NoStep, Some(p.symbol.clone()), Some(review), None);
            }
        }
        w.keep = holders_return(std::mem::take(&mut w.keep), s);
        w.hand(&self.market);
        w.keep.sort_by_key(|e| e.day);
        log.append(&mut w.notes);
        (w.keep, log)
    }
}

/// The factor of each bar that makes its price comparable with the last one's: 1 on the last bar. An event counts from the first bar
/// on or after its day; a payment of the whole price or more is left out.
pub fn factors(s: &Series, events: &[Event]) -> Vec<f64> {
    let mut f = vec![1.0; s.day.len()];
    for e in events {
        let i = s.at(e.day);
        if !s.inside(i) {
            continue;
        }
        let m = match e.kind {
            EventKind::Split => 1.0 / e.value,
            EventKind::Factor => e.value,
            EventKind::Cash => 1.0 - e.value / s.close[i - 1],
        };
        if (e.kind == EventKind::Split && e.value <= 0.0) || (e.kind == EventKind::Cash && !(0.0 < m && m < 1.0)) {
            continue;
        }
        f[i - 1] *= m;
    }
    let mut all = 1.0;
    for x in f.iter_mut().rev() {
        all *= *x;
        *x = all;
    }
    f
}
