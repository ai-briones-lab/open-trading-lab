//! The SEC's fails-to-deliver files: which papers traded under a ticker, and what a share was worth after its last day on an exchange.
//!
//! A row names a paper (CUSIP and the ticker of that day) with open fails on a settlement date, and the closing price of the day before. We
//! hold no bars from over the counter; this is the only price of that kind we have. The rule of `first_price`:
//!
//! - The paper is the one that carried the listing's ticker at its last bar: the CUSIP of the newest row under that ticker from 90 days
//!   before the last bar to the session after it, else of the first row in the 5 days after it; without such a row the listing's own CUSIP,
//!   when only one of them has rows after the end. From there on the CUSIP is followed, not the ticker, so a new name does no harm.
//! - A row dated the second session after the last bar, or later, carries a price from after the exchange. Earlier ones repeat it.
//! - The price counts from the first day on which it differs from the last close: one that only repeats it shows no trade (`Unchanged`).
//! - It may be at most `MAX_DAYS` after the last bar.
//! - A split listed for one of the two tickers in between scales the price; a new CUSIP of the same issuer under the same ticker, a return
//!   outside `BOUND` and a price that the next ones contradict make the case `Odd`: nothing is taken until somebody has read it
//!   (`otc_reviewed.csv`).
use crate::evidence::{Fail, Fails};
use crate::{Res, Sid, Ticker};
use rayon::prelude::*;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tl_engine::calendar::Day;

const MAX_DAYS: i32 = 30;
const BOUND: (f64, f64) = (-0.90, 0.50);
/// The median of the next prices is this many times higher or lower.
const CONTRADICT: f64 = 3.0;

/// The half-month files of some folders in order of time, each once: the first folder that has it counts.
pub fn files(folders: &[PathBuf]) -> Res<Vec<PathBuf>> {
    let mut out: BTreeMap<String, PathBuf> = BTreeMap::new();
    for d in folders.iter().filter(|d| d.exists()) {
        for f in std::fs::read_dir(d).map_err(|x| format!("{}: {x}", d.display()))? {
            let f = f.map_err(|x| format!("{}: {x}", d.display()))?.path();
            let name = f.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            if let Some(half) = name.strip_suffix(".zip").and_then(|n| n.get(n.len().checked_sub(7)?..)).filter(|_| !name.starts_with('.')) {
                out.entry(half.to_string()).or_insert(f);
            }
        }
    }
    Ok(out.into_values().collect())
}

/// One line of a file, its fields as they stand there.
struct Line<'a> {
    day: Day,
    cusip: &'a str,
    symbol: &'a str,
    name: &'a str,
    price: Option<f64>,
}

/// Runs `each` on the lines of a file that begin with a date.
fn lines(file: &Path, mut each: impl FnMut(Line)) -> Res<()> {
    let e = |x: String| format!("{}: {x}", file.display());
    let f = std::fs::File::open(file).map_err(|x| e(x.to_string()))?;
    let mut z = zip::ZipArchive::new(f).map_err(|x| e(x.to_string()))?;
    let mut raw = Vec::new();
    z.by_index(0).map_err(|x| e(x.to_string()))?.read_to_end(&mut raw).map_err(|x| e(x.to_string()))?;
    let text: String = raw.iter().map(|b| *b as char).collect(); // Latin-1
    drop(raw);
    let mut last = (String::new(), Day(0));
    for l in text.lines() {
        let a: Vec<&str> = l.split('|').collect();
        if a.len() < 5 || a[0].len() != 8 || !a[0].bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        if last.0 != a[0] {
            last = (a[0].into(), Day::parse(&format!("{}-{}-{}", &a[0][..4], &a[0][4..6], &a[0][6..])).map_err(&e)?);
        }
        let price = if a.len() >= 6 { a[a.len() - 1].trim().parse().ok().filter(|p: &f64| *p > 0.0) } else { None };
        each(Line { day: last.1, cusip: a[1].trim(), symbol: a[2].trim(), name: a[4].trim(), price });
    }
    Ok(())
}

/// The papers described under each ticker.
pub fn papers(files: &[PathBuf]) -> Res<Fails> {
    type Seen = HashMap<(String, String, String), (Day, Day, i64)>;
    let read = |f: &PathBuf| {
        let mut seen = Seen::new();
        lines(f, |l| {
            let e = seen.entry((l.symbol.into(), l.cusip.into(), l.name.into())).or_insert((l.day, l.day, 0));
            *e = (e.0.min(l.day), e.1.max(l.day), e.2 + 1);
        })?;
        Ok::<_, String>(seen)
    };
    let join = |a: Seen, b: Seen| {
        let (mut a, b) = if a.len() < b.len() { (b, a) } else { (a, b) };
        for (k, (first, last, n)) in b {
            let e = a.entry(k).or_insert((first, last, 0));
            *e = (e.0.min(first), e.1.max(last), e.2 + n);
        }
        a
    };
    let all = files.par_iter().map(read).try_reduce(Seen::new, |a, b| Ok(join(a, b)))?;
    let mut out = Fails::new();
    for ((s, cusip, name), (first, last, rows)) in all {
        out.entry(s.as_str().into()).or_default().push(Fail { cusip: cusip.as_str().into(), name: name.as_str().into(), first, last, rows });
    }
    out.values_mut().for_each(|v| v.sort_by(|a, b| (a.first, a.last, &a.cusip, &a.name).cmp(&(b.first, b.last, &b.cusip, &b.name))));
    Ok(out)
}

/// A paper's row on one day.
#[derive(Clone, Debug)]
pub struct Quote {
    pub day: Day,
    pub cusip: Arc<str>,
    pub symbol: Ticker,
    pub price: Option<f64>,
    pub file: Arc<str>,
}

fn issuer(cusip: &str) -> String {
    cusip.chars().take(6).collect()
}

/// The rows of every paper that was ever filed under one of `symbols` or `cusips`, and of its issuer's other papers from then on; `files` and
/// result in order of time.
pub fn rows_of(files: &[PathBuf], symbols: &HashSet<Ticker>, cusips: &HashSet<String>) -> Res<Vec<Quote>> {
    let new = |f: &PathBuf| {
        let mut out = HashSet::new();
        lines(f, |l| {
            if symbols.contains(l.symbol) {
                out.insert(issuer(l.cusip));
            }
        })?;
        Ok::<_, String>(out)
    };
    let found: Vec<HashSet<String>> = files.par_iter().map(new).collect::<Res<_>>()?;
    // issuer -> first file from which on it counts
    let mut from: HashMap<String, usize> = cusips.iter().map(|c| (issuer(c), 0)).collect();
    for (k, some) in found.into_iter().enumerate() {
        some.into_iter().for_each(|i| {
            from.entry(i).or_insert(k);
        });
    }
    let read = |(k, f): (usize, &PathBuf)| {
        let name: Arc<str> = f.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default().into();
        let mut out = Vec::new();
        lines(f, |l| {
            if from.get(&issuer(l.cusip)).is_some_and(|x| *x <= k) {
                out.push(Quote { day: l.day, cusip: l.cusip.into(), symbol: l.symbol.into(), price: l.price, file: name.clone() });
            }
        })?;
        Ok::<_, String>(out)
    };
    let mut out: Vec<Quote> = files.par_iter().enumerate().map(read).collect::<Res<Vec<_>>>()?.into_iter().flatten().collect();
    out.sort_by_key(|q| q.day);
    Ok(out)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Measured,
    /// somebody has to read it
    Odd,
    Unchanged,
    Late,
    None,
    /// read, and not to be used
    Refused,
}

impl State {
    pub fn name(self) -> &'static str {
        match self {
            State::Measured => "measured",
            State::Odd => "odd",
            State::Unchanged => "unchanged",
            State::Late => "late",
            State::None => "none",
            State::Refused => "refused",
        }
    }
}

/// A listing that ended.
#[derive(Clone, Debug)]
pub struct End {
    pub sid: Sid,
    /// ticker of its last bar
    pub symbol: Ticker,
    pub last: Day,
    pub close: f64,
    pub cusips: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct Price {
    pub quote: Quote,
    /// the paper followed
    pub cusip: Arc<str>,
    /// new shares for one between the last close and this price
    pub ratio: f64,
    /// against the last close
    pub ret: f64,
}

/// The rows by ticker, paper and issuer, and the splits by ticker (day, new shares for one).
pub struct Book {
    rows: Vec<Quote>,
    by_symbol: HashMap<Ticker, Vec<usize>>,
    by_cusip: HashMap<Arc<str>, Vec<usize>>,
    by_issuer: HashMap<String, Vec<usize>>,
    splits: HashMap<Ticker, Vec<(Day, f64)>>,
}

/// Is the price the last close? The files round to the cent, some rows cut there.
fn same(price: f64, close: f64) -> bool {
    (price - close).abs() < 0.00999
}

fn median(mut x: Vec<f64>) -> Option<f64> {
    x.sort_by(f64::total_cmp);
    let n = x.len();
    match n {
        0 => None,
        _ if n % 2 == 1 => Some(x[n / 2]),
        _ => Some((x[n / 2 - 1] + x[n / 2]) / 2.0),
    }
}

impl Book {
    pub fn new(rows: Vec<Quote>, splits: HashMap<Ticker, Vec<(Day, f64)>>) -> Book {
        let (mut by_symbol, mut by_cusip, mut by_issuer): (HashMap<_, Vec<_>>, HashMap<_, Vec<_>>, HashMap<_, Vec<_>>) = Default::default();
        for (i, q) in rows.iter().enumerate() {
            by_symbol.entry(q.symbol.clone()).or_default().push(i);
            by_cusip.entry(q.cusip.clone()).or_default().push(i);
            by_issuer.entry(issuer(&q.cusip)).or_default().push(i);
        }
        Book { rows, by_symbol, by_cusip, by_issuer, splits }
    }

    fn of<'a, K: std::hash::Hash + Eq + std::borrow::Borrow<Q>, Q: std::hash::Hash + Eq + ?Sized>(&'a self, m: &'a HashMap<K, Vec<usize>>, k: &Q) -> impl Iterator<Item = &'a Quote> {
        m.get(k).into_iter().flatten().map(|i| &self.rows[*i])
    }

    fn paper(&self, e: &End, after: Day) -> Option<Arc<str>> {
        let near: Vec<&Quote> = self.of(&self.by_symbol, &*e.symbol).filter(|q| q.day.0 >= e.last.0 - 90 && q.day.0 <= e.last.0 + 5).collect();
        if let Some(q) = near.iter().rev().find(|q| q.day < after).or(near.first()) {
            return Some(q.cusip.clone());
        }
        let mut own = e.cusips.iter().filter(|c| self.of(&self.by_cusip, c.as_str()).any(|q| q.day >= after));
        match (own.next(), own.next()) {
            (Some(c), None) => Some(c.as_str().into()),
            _ => None,
        }
    }

    /// The new shares for one of the splits after `from` and before `to`, one a day.
    fn ratio(&self, tickers: [&Ticker; 2], from: Day, to: Day) -> f64 {
        let mut by: BTreeMap<Day, f64> = BTreeMap::new();
        for t in tickers {
            for (d, r) in self.splits.get(t).into_iter().flatten().filter(|(d, _)| *d > from && *d < to) {
                by.entry(*d).or_insert(*r);
            }
        }
        by.values().product()
    }

    /// The first price over the counter. `sessions`: the days on which stocks traded; `said`: what somebody decided who read the case.
    pub fn first_price(&self, e: &End, sessions: &[Day], said: Option<&str>) -> Res<(State, Option<Price>)> {
        let i = sessions.partition_point(|d| *d <= e.last);
        let after = sessions.get(i + 1).copied().unwrap_or(Day(e.last.0 + 2));
        let until = Day(e.last.0 + MAX_DAYS);
        let Some(cusip) = self.paper(e, after) else { return Ok((State::None, None)) };
        let priced: Vec<(&Quote, f64)> = self.of(&self.by_cusip, &*cusip).filter(|q| q.day >= after).filter_map(|q| Some((q, q.price?))).collect();
        let near: Vec<(&Quote, f64)> = priced.iter().filter(|x| x.0.day <= until).copied().collect();
        let other: Vec<&Quote> = self.of(&self.by_issuer, issuer(&cusip).as_str())
            .filter(|q| q.cusip != cusip && q.symbol == e.symbol && q.day >= after && q.day <= until).collect();
        let (mut at, mut state) = if let Some(first) = near.first() {
            match near.iter().find(|x| !same(x.1, e.close)) {
                Some(x) => (*x, State::Measured),
                None => (*first, State::Unchanged),
            }
        } else {
            let first = if other.is_empty() { priced.first().copied() } else { other.iter().find_map(|q| Some((*q, q.price?))) };
            let state = if !other.is_empty() { State::Odd } else if first.is_some() { State::Late } else { State::None };
            match first {
                Some(x) => (x, state),
                None => return Ok((state, None)),
            }
        };
        if let Some(d) = said.filter(|s| !matches!(*s, "yes" | "no")) {
            let d = Day::parse(d).map_err(|x| format!("{}: {x}", e.sid))?;
            if let Some(x) = near.iter().find(|x| x.0.day == d) {
                (at, state) = (*x, State::Measured);
            }
        }
        let (q, price) = at;
        let ratio = self.ratio([&e.symbol, &q.symbol], e.last, q.day);
        let ret = price * ratio / e.close - 1.0;
        if state == State::Measured {
            let later = median(near.iter().filter(|x| x.0.day > q.day).map(|x| x.1).collect());
            let against = later.is_some_and(|l| {
                let on_the_way = e.close.min(l) <= price && price <= e.close.max(l);
                !on_the_way && !(l / price > 1.0 / CONTRADICT && l / price < CONTRADICT)
            });
            if !other.is_empty() || against || !(BOUND.0..=BOUND.1).contains(&ret) {
                state = State::Odd;
            }
        }
        if said.is_some() && matches!(state, State::Odd | State::Measured) {
            state = if said == Some("no") { State::Refused } else { State::Measured };
        }
        Ok((state, Some(Price { quote: q.clone(), cusip, ratio, ret })))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(s: &str) -> Day {
        Day::parse(s).unwrap()
    }
    fn q(d: &str, cusip: &str, symbol: &str, price: f64) -> Quote {
        Quote { day: day(d), cusip: cusip.into(), symbol: symbol.into(), price: Some(price), file: "x.zip".into() }
    }
    /// Sessions on weekdays of March 2020; the stock's last bar is Friday the 6th at 2.00.
    fn ask(rows: Vec<Quote>, splits: &[(&str, &str, f64)], said: Option<&str>) -> (State, Option<Price>) {
        let sessions: Vec<Day> = (day("2020-03-02").0..=day("2020-03-31").0).filter(|d| !matches!((d + 4).rem_euclid(7), 0 | 6)).map(Day).collect();
        let mut by: HashMap<Ticker, Vec<(Day, f64)>> = HashMap::new();
        splits.iter().for_each(|(s, d, r)| by.entry((*s).into()).or_default().push((day(d), *r)));
        let e = End { sid: "ABC".into(), symbol: "ABC".into(), last: day("2020-03-06"), close: 2.0, cusips: vec!["111111101".into()] };
        Book::new(rows, by).first_price(&e, &sessions, said).unwrap()
    }

    #[test]
    fn the_paper_is_followed_under_its_new_ticker() {
        let r = vec![q("2020-03-06", "111111101", "ABC", 2.1), q("2020-03-09", "111111101", "ABCQ", 9.0), q("2020-03-10", "111111101", "ABCQ", 1.0)];
        let (s, p) = ask(r, &[], None);
        assert_eq!(s, State::Measured);
        let p = p.unwrap();
        assert_eq!((&*p.quote.symbol, p.ret), ("ABCQ", -0.5)); // the row of the first session after it still has the exchange's price
    }

    #[test]
    fn a_price_that_repeats_the_last_close_is_no_trade() {
        assert_eq!(ask(vec![q("2020-03-10", "111111101", "ABCQ", 2.0)], &[], None).0, State::Unchanged);
        let (s, p) = ask(vec![q("2020-03-10", "111111101", "ABCQ", 2.0), q("2020-03-12", "111111101", "ABCQ", 1.5)], &[], None);
        assert_eq!((s, p.unwrap().quote.day), (State::Measured, day("2020-03-12")));
    }

    #[test]
    fn a_split_in_between_scales_the_price() {
        let (s, p) = ask(vec![q("2020-03-16", "111111101", "ABCQ", 15.0)], &[("ABC", "2020-03-12", 0.1), ("ABCQ", "2020-03-12", 0.1)], None);
        let p = p.unwrap();
        assert_eq!(s, State::Measured);
        assert!((p.ratio - 0.1).abs() < 1e-12 && (p.ret + 0.25).abs() < 1e-12);
    }

    #[test]
    fn what_looks_wrong_waits_for_a_reader() {
        let far = || vec![q("2020-03-10", "111111101", "ABCQ", 20.0)];
        assert_eq!(ask(far(), &[], None).0, State::Odd);
        assert_eq!(ask(far(), &[], Some("yes")).0, State::Measured);
        assert_eq!(ask(far(), &[], Some("no")).0, State::Refused);
        let new_paper = vec![q("2020-03-06", "111111101", "ABC", 2.0), q("2020-03-10", "111111101", "ABC", 1.9), q("2020-03-11", "111111200", "ABC", 19.0)];
        assert_eq!(ask(new_paper, &[], None).0, State::Odd);
    }

    #[test]
    fn a_price_after_a_month_is_late() {
        assert_eq!(ask(vec![q("2020-04-20", "111111101", "ABCQ", 1.0)], &[], None).0, State::Late);
        assert_eq!(ask(vec![], &[], None).0, State::None);
    }
}
