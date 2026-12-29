//! One stock after the other: wrong prints repaired, the ticker's owners told apart, every action applied.
//!
//! A price step is repaired only for a listed action or a proven exchange of shares; every other one that looks like a split stays in the
//! prices, marked `unexplained`.
use crate::evidence::{Break, Evidence, Step, Why};
use crate::fold::Rows;
use crate::hand::Hand;
use crate::match_actions::{factors, ByHand, Event, EventKind, Looked, Matcher, Series, Verdict};
use crate::securities::Ending;
use crate::store::{Bars, Row};
use crate::tickers::{runs, Run};
use crate::{base, Res, Sid, Ticker};
use rayon::prelude::*;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use tl_engine::calendar::Day;

/// A log move that counts as a jump, and how near to where it came from it must come back the next day.
const JUMP: f64 = 0.30;
const BACK: f64 = 0.10;
/// Times one listing can be cut into two companies, one inside the other.
const MAX_CUTS: usize = 4;

/// The raw bars of one stock, in order of the days, repaired.
#[derive(Clone, Debug, Default)]
pub struct Stock {
    pub row: Vec<Row>,
    pub day: Vec<Day>,
    pub ticker: Vec<Ticker>,
    pub open: Vec<f64>,
    pub high: Vec<f64>,
    pub low: Vec<f64>,
    pub close: Vec<f64>,
    pub volume: Vec<f64>,
}

/// A price replaced because it is a wrong print.
#[derive(Clone, Debug)]
pub struct Repair {
    pub sid: Sid,
    pub day: Day,
    pub field: &'static str,
    pub old: f64,
    pub new: f64,
}

impl Stock {
    pub fn of(bars: &Bars, rows: &[Row]) -> Stock {
        let col = |x: &[f64]| rows.iter().map(|r| x[*r as usize]).collect::<Vec<f64>>();
        Stock {
            row: rows.to_vec(), day: rows.iter().map(|r| bars.day[*r as usize]).collect(), ticker: rows.iter().map(|r| bars.name(*r).clone()).collect(),
            open: col(&bars.open), high: col(&bars.high), low: col(&bars.low), close: col(&bars.close), volume: col(&bars.volume),
        }
    }

    pub fn len(&self) -> usize {
        self.day.len()
    }
    pub fn is_empty(&self) -> bool {
        self.day.is_empty()
    }
    pub fn series(&self) -> Series<'_> {
        Series { day: &self.day, open: &self.open, close: &self.close }
    }

    /// The first `i` bars stay, the others are returned.
    fn split_off(&mut self, i: usize) -> Stock {
        Stock {
            row: self.row.split_off(i), day: self.day.split_off(i), ticker: self.ticker.split_off(i), open: self.open.split_off(i), high: self.high.split_off(i),
            low: self.low.split_off(i), close: self.close.split_off(i), volume: self.volume.split_off(i),
        }
    }

    /// One entry per stretch filed under one ticker.
    pub fn runs(&self) -> Vec<Run> {
        runs(&self.ticker, &self.day)
    }

    /// Replaces a close that jumps by more than `JUMP` and comes back the next day, then an open that far from the closes before and after it
    /// which agree; the high and low are widened to hold open and close.
    pub fn repair(&mut self, sid: &Sid) -> Vec<Repair> {
        let mut out = Vec::new();
        let n = self.len();
        let ln = |x: &[f64]| x.iter().map(|v| if *v > 0.0 { v.ln() } else { f64::NAN }).collect::<Vec<f64>>();
        let back = |a: f64, b: f64, whole: f64| a.abs() > JUMP && b.abs() > JUMP && a * b < 0.0 && whole.abs() < BACK;
        let c = ln(&self.close);
        let bad: Vec<usize> = (1..n.saturating_sub(1)).filter(|&i| back(c[i] - c[i - 1], c[i + 1] - c[i], (c[i] - c[i - 1]) + (c[i + 1] - c[i]))).collect();
        for i in bad {
            let (old, new) = (self.close[i], (self.close[i - 1] * self.close[i + 1]).sqrt());
            out.push(Repair { sid: sid.clone(), day: self.day[i], field: "close", old, new });
            if self.high[i] == old {
                self.high[i] = self.open[i].max(new);
            }
            if self.low[i] == old {
                self.low[i] = self.open[i].min(new);
            }
            self.close[i] = new;
        }
        let (o, c) = (ln(&self.open), ln(&self.close));
        let bad: Vec<usize> = (1..n).filter(|&i| back(o[i] - c[i - 1], c[i] - o[i], c[i] - c[i - 1])).collect();
        for i in bad {
            let new = (self.close[i - 1] * self.close[i]).sqrt();
            out.push(Repair { sid: sid.clone(), day: self.day[i], field: "open", old: self.open[i], new });
            self.open[i] = new;
        }
        for i in 0..n {
            self.high[i] = self.high[i].max(self.open[i]).max(self.close[i]);
            self.low[i] = self.low[i].min(self.open[i]).min(self.close[i]);
        }
        out
    }

    /// Each bar against the one before it, with the prices times `f`; the first has none.
    pub fn steps(&self, f: &[f64]) -> Vec<Step> {
        let mut out = vec![Step { open: f64::NAN, close: f64::NAN, volume: f64::NAN, gap: 0 }];
        for i in 1..self.len() {
            let before = self.close[i - 1] * f[i - 1];
            let mut v = self.volume[i.saturating_sub(5)..i].to_vec();
            v.sort_by(f64::total_cmp);
            let median = if v.len() % 2 == 1 { v[v.len() / 2] } else { (v[v.len() / 2 - 1] + v[v.len() / 2]) / 2.0 };
            out.push(Step { open: self.open[i] * f[i] / before, close: self.close[i] * f[i] / before, volume: self.volume[i] / median, gap: self.day[i].0 - self.day[i - 1].0 });
        }
        out
    }
}

/// A listing cut in two because its bars are two companies'.
#[derive(Clone, Debug)]
pub struct Cut {
    pub was: Sid,
    pub old: Sid,
    pub new: Sid,
    pub last: Day,
    pub first: Day,
    pub last_close: f64,
    pub first_open: f64,
    pub ending: Ending,
    pub why: &'static str,
}

/// A step like a split without one behind it.
#[derive(Clone, Debug)]
pub struct Unexplained {
    pub sid: Sid,
    pub ticker: Ticker,
    pub day: Day,
    pub step: Step,
    pub before: f64,
    pub open: f64,
    pub close: f64,
}

/// A stock of the history: its repaired raw bars and the factor of each that makes prices comparable.
pub struct Adjusted {
    pub sid: Sid,
    pub stock: Stock,
    pub factor: Vec<f64>,
    pub unexplained: Vec<bool>,
}

/// What was found on the way, in the order of the stocks.
#[derive(Default)]
pub struct Found {
    pub repairs: Vec<Repair>,
    pub events: Vec<(Sid, Event)>,
    pub looked: Vec<(Sid, Looked)>,
    pub unexplained: Vec<Unexplained>,
    pub cuts: Vec<Cut>,
}

impl Found {
    pub fn add(&mut self, mut o: Found) {
        self.repairs.append(&mut o.repairs);
        self.events.append(&mut o.events);
        self.looked.append(&mut o.looked);
        self.unexplained.append(&mut o.unexplained);
        self.cuts.append(&mut o.cuts);
    }
}

/// What the security table and the filings say about a listing; both halves of a cut inherit it.
#[derive(Clone, Default)]
pub struct Known {
    pub cusips: Vec<Ticker>,
    pub cik: Option<i64>,
}

pub struct Builder<'a> {
    pub matcher: Matcher<'a>,
    pub evidence: Evidence<'a>,
    pub hand: &'a Hand,
    /// days entered by hand, by ticker of the bars
    pub by_hand: HashMap<Ticker, BTreeMap<Day, ByHand>>,
    pub known: HashMap<Sid, Known>,
    /// ids of the security table by ticker: a new one must differ
    pub taken: HashMap<Ticker, HashSet<Sid>>,
}

/// The listings of one ticker while they are worked on: a new id is named after the ticker.
struct Ids {
    taken: HashSet<Sid>,
}

impl Ids {
    fn new_sid(&mut self, sid: &Sid, day: Day) -> Sid {
        let t = base(sid);
        let mut s: Sid = format!("{t}@{}", day.ymd().0).into();
        if self.taken.contains(&s) {
            s = format!("{t}@{}", day.month()).into();
        }
        self.taken.insert(s.clone());
        s
    }
}

impl Builder<'_> {
    /// Every stock, on all threads; `write` gets the results in the order of the ids. Holds at most a few hundred stocks at a time.
    pub fn all(&self, bars: &Bars, rows: &Rows, mut write: impl FnMut(Adjusted) -> Res<()>) -> Res<Found> {
        let mut by: BTreeMap<&str, Vec<&Sid>> = BTreeMap::new();
        rows.keys().for_each(|s| by.entry(base(s)).or_default().push(s));
        let mut found = Found::default();
        let groups: Vec<Vec<&Sid>> = by.into_values().collect();
        for some in groups.chunks(rayon::current_num_threads() * 16) {
            let done: Vec<(Vec<Adjusted>, Found)> = some.par_iter().map(|sids| self.ticker(bars, rows, sids)).collect();
            for (stocks, f) in done {
                found.add(f);
                stocks.into_iter().try_for_each(&mut write)?;
            }
        }
        Ok(found)
    }

    fn ticker(&self, bars: &Bars, rows: &Rows, sids: &[&Sid]) -> (Vec<Adjusted>, Found) {
        let mut ids = Ids { taken: self.taken.get(base(sids[0])).cloned().unwrap_or_default() };
        let (mut out, mut found) = (Vec::new(), Found::default());
        for sid in sids {
            let mut g = Stock::of(bars, &rows[*sid]);
            found.repairs.extend(g.repair(sid));
            let known = self.known.get(*sid).cloned().unwrap_or_default();
            self.segment((*sid).clone(), g, &known, 0, &mut ids, &mut out, &mut found);
        }
        (out, found)
    }

    fn segment(&self, sid: Sid, g: Stock, known: &Known, depth: usize, ids: &mut Ids, out: &mut Vec<Adjusted>, found: &mut Found) {
        let names: BTreeSet<&Ticker> = g.ticker.iter().collect();
        let given = self.hand.reused.iter().map(|(t, d, e)| (t, g.series().at(*d), e)).find(|(t, i, _)| names.contains(t) && 0 < *i && *i < g.len());
        if let Some((_, i, e)) = given {
            let ending = Ending::parse(e).unwrap_or(Ending::ToOtcOrUnknown);
            return self.cut(sid, g, i, ending, "reviewed by hand", known, depth, ids, out, found);
        }
        let runs = g.runs();
        let mut cusips = known.cusips.clone();
        cusips.extend(self.evidence.cusips(&runs));
        let mut extra = BTreeMap::new();
        names.iter().filter_map(|n| self.by_hand.get(*n)).for_each(|m| extra.extend(m.iter().map(|(d, w)| (*d, w.clone()))));
        let others: HashSet<Day> = self.hand.other_company.iter().filter(|(s, _)| *s == sid).map(|x| x.1).collect();
        let (events, mut looked) = self.matcher.events(&g.series(), &runs, &cusips, &extra, &others);
        let f = factors(&g.series(), &events);
        let steps = g.steps(&f);
        match self.breaks(&g, known, &steps, &events, &names, depth, &mut looked) {
            Some((i, ending)) => self.cut(sid, g, i, ending, "SEC files", known, depth, ids, out, found),
            None => out.push(self.finish(sid, g, f, steps, events, looked, found)),
        }
    }

    /// Looks for proof behind steps no action explains. Returns the bar on which another company's bars begin.
    fn breaks(&self, g: &Stock, known: &Known, steps: &[Step], events: &[Event], names: &BTreeSet<&Ticker>, depth: usize, looked: &mut Vec<Looked>) -> Option<(usize, Ending)> {
        let after_gap = |s: &Step| (s.open > 1.4 || s.open < 1.0 / 1.4) && s.gap >= 15;
        let mut look: BTreeSet<usize> = (1..g.len()).filter(|i| steps[*i].like_a_split() || after_gap(&steps[*i])).collect();
        for d in names.iter().flat_map(|n| self.evidence.takeovers(n)) {
            // a merger that ended the ticker's old owner
            look.extend([g.series().at(d), g.series().at(d) + 1]);
        }
        let of = |i: usize| (&g.ticker[i], g.day[g.ticker.iter().rposition(|t| *t == g.ticker[i]).unwrap_or(i)]);
        let splits: Vec<Day> = events.iter().filter(|e| e.kind == EventKind::Split).map(|e| e.day).collect();
        for i in look.into_iter().filter(|i| 0 < *i && *i < g.len()) {
            let day = g.day[i];
            if events.iter().any(|e| e.kind != EventKind::Cash && e.day == day) || names.iter().any(|n| self.hand.same_ratio.contains(&((*n).clone(), day))) {
                continue;
            }
            let b = Break { before: of(i - 1), after: of(i), prev: g.day[i - 1], day };
            match self.evidence.explain(known.cik, &b, &steps[i], &splits) {
                Some(Why::NewSecurity(ending)) if depth < MAX_CUTS => return Some((i, ending)),
                Some(Why::NewSecurity(_)) | None => {}
                // the price stays as it is: without a filed ratio the return is not known
                Some(Why::Exchange(proof)) => looked.push(Looked {
                    ex: day, candidate: None, source: format!("exchange of shares nobody listed ({proof})"), listed_under: None, verdict: Verdict::NoRatio, row: None,
                    step_open: steps[i].open, step_close: steps[i].close,
                    review: Some(format!("exchange of shares nobody listed ({proof}): enter its ratio, or that there was none")),
                }),
            }
        }
        None
    }

    #[allow(clippy::too_many_arguments)]
    fn cut(&self, sid: Sid, mut a: Stock, i: usize, ending: Ending, why: &'static str, known: &Known, depth: usize, ids: &mut Ids, out: &mut Vec<Adjusted>, found: &mut Found) {
        let b = a.split_off(i);
        let old = if sid.contains('@') { sid.clone() } else { ids.new_sid(&sid, a.day[0]) };
        let new = ids.new_sid(&sid, b.day[0]);
        found.cuts.push(Cut {
            was: sid, old: old.clone(), new: new.clone(), last: a.day[i - 1], first: b.day[0], last_close: a.close[i - 1], first_open: b.open[0], ending, why,
        });
        self.segment(old, a, known, depth + 1, ids, out, found);
        self.segment(new, b, known, depth + 1, ids, out, found);
    }

    #[allow(clippy::too_many_arguments)]
    fn finish(&self, sid: Sid, g: Stock, factor: Vec<f64>, steps: Vec<Step>, events: Vec<Event>, looked: Vec<Looked>, found: &mut Found) -> Adjusted {
        let mut unexplained = vec![false; g.len()];
        for i in 1..g.len() {
            let known = || events.iter().any(|e| e.kind != EventKind::Cash && e.day == g.day[i]) || self.hand.real_move.contains(&(sid.clone(), g.day[i]));
            if steps[i].like_a_split() && !known() {
                unexplained[i] = true;
                found.unexplained.push(Unexplained {
                    sid: sid.clone(), ticker: g.ticker[i].clone(), day: g.day[i], step: steps[i], before: g.close[i - 1], open: g.open[i], close: g.close[i],
                });
            }
        }
        // the return of these days is a stand-in, or leaves out part of what holders got
        for r in looked.iter().filter(|l| matches!(l.verdict, Verdict::MarketReturn | Verdict::Unmeasured)).filter_map(|l| l.row) {
            unexplained[r] = true;
        }
        found.events.extend(events.into_iter().map(|e| (sid.clone(), e)));
        found.looked.extend(looked.into_iter().map(|l| (sid.clone(), l)));
        Adjusted { sid, stock: g, factor, unexplained }
    }
}
