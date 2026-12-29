//! Proof from the SEC's files for a price step that no listed action explains: the CUSIPs in the fails-to-deliver files and the
//! items of the 8-K filings around a day.
use crate::actions::Action;
use crate::columns::Table;
use crate::securities::Ending;
use crate::tickers::{Run, TickerHistory, SLACK};
use crate::{Res, Ticker};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tl_engine::calendar::Day;

const YEAR: i32 = 370;

/// A paper as the fails files describe it under one ticker, and the days between which they do.
#[derive(Clone, Debug)]
pub struct Fail {
    pub cusip: Arc<str>,
    pub name: Arc<str>,
    pub first: Day,
    pub last: Day,
    pub rows: i64,
}

pub type Fails = HashMap<Ticker, Vec<Fail>>;

pub fn read_fails(file: &Path) -> Res<Fails> {
    let t = Table::read(file, &["symbol", "cusip", "name", "first", "last", "n"])?;
    let (s, c, name, first, last, n) = (t.text("symbol")?, t.text("cusip")?, t.text("name")?, t.day("first")?, t.day("last")?, t.number("n")?);
    let mut out = Fails::new();
    for i in 0..s.len() {
        if let (Some(s), Some(c), Some(first), Some(last)) = (&s[i], &c[i], first[i], last[i]) {
            let name = name[i].clone().unwrap_or_else(|| "".into());
            out.entry(s.clone()).or_default().push(Fail { cusip: c.clone(), name, first, last, rows: n[i].unwrap_or(0.0) as i64 });
        }
    }
    Ok(out)
}

/// The 8-K filings on a bankruptcy (1.03), changed rights of holders (3.03) and changed articles (5.03): company -> (day, items).
pub type Filings = HashMap<i64, Vec<(Day, Arc<str>)>>;

pub fn read_filings(files: &[PathBuf]) -> Res<Filings> {
    let mut out = Filings::new();
    for f in files {
        crate::columns::scan(f, &["cik", "form", "items", "filed"], |b| {
            let t = Table::of(f, b.clone());
            let (cik, form, items, filed) = (t.number("cik")?, t.text("form")?, t.text("items")?, t.day("filed")?);
            for i in 0..cik.len() {
                let (Some(cik), Some("8-K" | "8-K/A"), Some(items), Some(day)) = (cik[i], form[i].as_deref(), &items[i], filed[i]) else { continue };
                if ["1.03", "3.03", "5.03"].iter().any(|x| items.contains(x)) {
                    out.entry(cik as i64).or_default().push((day, items.clone()));
                }
            }
            Ok(())
        })?;
    }
    Ok(out)
}

pub struct Evidence<'a> {
    pub history: &'a TickerHistory,
    pub fails: &'a Fails,
    pub filings: Filings,
    /// ticker -> days on which its company was taken over
    taken: HashMap<Ticker, Vec<(Option<Day>, Ending)>>,
}

/// The two sides of a break: the ticker its bars are filed under and the last day it is theirs.
pub struct Break<'a> {
    pub before: (&'a Ticker, Day),
    pub after: (&'a Ticker, Day),
    pub prev: Day,
    pub day: Day,
}

fn add(d: Day, n: i32) -> Day {
    Day(d.0 + n)
}

impl<'a> Evidence<'a> {
    pub fn new(actions: &[Action], history: &'a TickerHistory, fails: &'a Fails, filings: Filings) -> Evidence<'a> {
        let mut taken: HashMap<Ticker, Vec<(Option<Day>, Ending)>> = HashMap::new();
        for a in actions.iter().filter(|a| a.kind.merges() && a.acquiree_symbol != a.acquirer_symbol) {
            let how = if a.kind == crate::actions::Kind::CashMerger { Ending::CashMerger } else { Ending::StockMerger };
            if let Some(s) = &a.acquiree_symbol {
                taken.entry(s.clone()).or_default().push((a.effective.or(a.process), how));
            }
        }
        Evidence { history, fails, filings, taken }
    }

    pub fn takeovers(&self, t: &Ticker) -> impl Iterator<Item = Day> + '_ {
        self.taken.get(t).into_iter().flatten().filter_map(|x| x.0)
    }

    /// CUSIPs under the stock's tickers while it carried them. Shares fail to be delivered long after the last bar.
    pub fn cusips(&self, runs: &[Run]) -> BTreeSet<Arc<str>> {
        let first = runs.iter().map(|r| r.first).min().unwrap_or(Day(0));
        let mut out = BTreeSet::new();
        for r in runs {
            for s in self.history.spans(&r.ticker, first, r.last) {
                let (lo, hi) = (s.from.max(r.first), add(s.to.min(r.last), YEAR));
                out.extend(self.fails.get(&s.ticker).into_iter().flatten().filter(|f| f.last >= lo && f.first <= hi).map(|f| f.cusip.clone()));
            }
        }
        out
    }

    /// The papers of one side in a stretch of days, under the ticker its bars have if the files know it then, else under the one it had.
    fn side(&self, run: (&Ticker, Day), lo: Day, hi: Day) -> Vec<&Fail> {
        for end in [hi, run.1.max(hi)] {
            let tickers: BTreeSet<Ticker> = self.history.spans(run.0, lo, end).into_iter().filter(|s| s.to >= lo && s.from <= hi).map(|s| s.ticker).collect();
            let g: Vec<&Fail> = tickers.iter().filter_map(|t| self.fails.get(t)).flatten().filter(|f| f.first <= hi && f.last >= lo).collect();
            if !g.is_empty() {
                return g;
            }
        }
        Vec::new()
    }

    fn around(&self, b: &Break) -> (Vec<&Fail>, Vec<&Fail>) {
        let (mut x, mut y) = (self.side(b.before, add(b.prev, -YEAR), b.prev), self.side(b.after, b.day, add(b.day, YEAR)));
        x.sort_by_key(|f| f.last);
        y.sort_by_key(|f| f.first);
        (x, y)
    }

    /// Is there a new CUSIP and the old one gone? `within`: the new one must be there in this many days.
    pub fn cusip_changed(&self, b: &Break, within: Option<i32>) -> bool {
        let (x, y) = self.around(b);
        let Some(old) = x.last().map(|f| &f.cusip) else { return false };
        let new: Vec<_> = y.iter().filter(|f| f.cusip != *old && f.first >= add(b.day, -SLACK)).collect();
        let still = y.iter().any(|f| f.cusip == *old && f.last > add(b.day, 12));
        !new.is_empty() && !still && within.is_none_or(|n| new.iter().any(|f| f.first <= add(b.day, n)))
    }

    pub fn issuer_changed(&self, b: &Break) -> bool {
        let (x, y) = self.around(b);
        let of = |v: &[&Fail]| v.iter().map(|f| f.cusip.chars().take(6).collect::<String>()).collect::<HashSet<_>>();
        let (x, y) = (of(&x), of(&y));
        !x.is_empty() && !y.is_empty() && x.is_disjoint(&y)
    }

    /// Did the company file one of these items between two days?
    pub fn filed(&self, cik: Option<i64>, lo: Day, hi: Day, items: &[&str]) -> bool {
        let of = |s: &str| s.split(',').any(|i| items.contains(&i.trim()));
        cik.and_then(|c| self.filings.get(&c)).is_some_and(|v| v.iter().any(|(d, s)| *d >= lo && *d <= hi && of(s)))
    }

    fn merger(&self, t: &Ticker, day: Day) -> Option<Ending> {
        let near = self.taken.get(t)?.iter().filter_map(|(d, e)| Some(((d.as_ref()?.0 - day.0).abs(), *e))).filter(|x| x.0 <= 2 * SLACK);
        near.min_by_key(|x| (x.0, x.1.name())).map(|x| x.1)
    }

    /// What a break in the price level is, or `None` when nothing proves it. `splits`: the days on which listed ones were applied.
    pub fn explain(&self, cik: Option<i64>, b: &Break, s: &Step, splits: &[Day]) -> Option<Why> {
        let step = s.open;
        if !(step > 1.0 / 1.25 && step < 1.25) && self.issuer_changed(b) {
            let spans = self.history.spans(b.after.0, add(b.prev, -YEAR), b.after.1);
            let linked = spans.iter().any(|x| x.from >= add(b.prev, -SLACK) && x.from <= add(b.day, SLACK));
            let m = self.merger(b.before.0, b.day);
            if !linked && b.before.0 == b.after.0 && (s.gap >= 15 || m.is_some() || self.history.left(b.before.0, b.day)) {
                return Some(Why::NewSecurity(m.unwrap_or(Ending::ToOtcOrUnknown)));
            }
        }
        if s.gap >= 20 && step >= 5.0 && self.filed(cik, add(b.day, -500), b.day, &["1.03"]) {
            return Some(Why::NewSecurity(Ending::Worthless));
        }
        if !(step > STEP || step < 1.0 / STEP) || splits.iter().any(|d| (d.0 - b.day.0).abs() <= 30) {
            return None; // near a listed split the new CUSIP and the filing belong to it
        }
        if self.cusip_changed(b, if step > 1.0 { None } else { Some(20) }) {
            return Some(Why::Exchange("CUSIP changed")); // a crash is no exchange: there the new CUSIP must come at once
        }
        let quiet = s.volume < if step > 8.0 { QUIET } else { QUIET / 2.0 };
        (step > STEP && quiet && self.filed(cik, add(b.day, -12), add(b.day, 12), &["3.03", "5.03"])).then_some(Why::Exchange("8-K on changed share rights"))
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Why {
    /// the bars from here on are another paper's: the ticker went to another company, or the old shares were cancelled in a bankruptcy
    NewSecurity(Ending),
    /// the same holders got new shares for old ones in a ratio nobody listed
    Exchange(&'static str),
}

/// A step this large (or 1/STEP) to the open, and STEP_CLOSE to the close, is looked at.
const STEP: f64 = 1.9;
const STEP_CLOSE: f64 = 1.5;
/// Share volume under this multiple of the median of the 5 days before: not a news day.
const QUIET: f64 = 3.0;

/// A bar against the one before it, in adjusted prices.
#[derive(Clone, Copy, Debug)]
pub struct Step {
    pub open: f64,
    pub close: f64,
    /// share volume against the median of the 5 bars before
    pub volume: f64,
    /// calendar days
    pub gap: i32,
}

impl Step {
    /// Does the price level change like in a split, without the volume of a news day?
    pub fn like_a_split(&self) -> bool {
        (self.open > STEP && self.close > STEP_CLOSE && self.volume < QUIET) || (self.open < 1.0 / STEP && self.close < 1.0 / STEP_CLOSE && self.volume < QUIET / 2.0)
    }
}
