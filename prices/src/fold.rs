//! One company, one listing: as-of stretches joined to their listing, renamed listings folded into the one that goes on, and copies of
//! a stock that Alpaca files under two tickers dropped.
use crate::hand::{Renamed, Stretch};
use crate::securities::{Changes, Ending, Listing, Proof};
use crate::store::{Bar, Bars, Row};
use crate::tickers::{TickerHistory, SLACK};
use crate::{Res, Sid, Ticker};
use std::collections::{BTreeMap, HashMap, HashSet};
use tl_engine::calendar::Day;

/// The rows of each listing, in order of the days.
pub type Rows = BTreeMap<Sid, Vec<Row>>;

/// The listings with the stretches: made longer, or added. An ending is looked up anew for one that now ends on another day.
pub fn extend(all: &mut Vec<Listing>, read: &[(Stretch, Vec<Bar>)], changes: &Changes, sessions: &[Day]) -> Res<()> {
    let mut by: BTreeMap<Sid, Vec<&(Stretch, Vec<Bar>)>> = BTreeMap::new();
    read.iter().filter(|x| !x.1.is_empty()).for_each(|x| by.entry(x.0.sid.clone()).or_default().push(x));
    let mut at: HashMap<Sid, usize> = all.iter().enumerate().map(|(i, l)| (l.sid.clone(), i)).collect();
    for (sid, xs) in &by {
        let bars = || xs.iter().flat_map(|x| x.1.iter());
        let (Some(first), Some(last)) = (bars().map(|b| b.day).min(), bars().map(|b| b.day).max()) else { continue };
        let (n, symbol) = (bars().count(), &xs[0].0.ticker);
        let cusips = read.iter().filter(|x| x.0.sid == *sid && !x.0.cusip.is_empty()).map(|x| x.0.cusip.clone());
        let i = *at.entry(sid.clone()).or_insert_with(|| {
            all.push(Listing {
                sid: sid.clone(), symbol: symbol.clone(), first, last: Day(i32::MIN), bars: 0, last_close: f64::NAN, last_volume: f64::NAN, cusips: Default::default(),
                name: None, exchange: None, status: None, ending: Ending::ToOtcOrUnknown, successor: None, proof: Proof::None,
            });
            all.len() - 1
        });
        let l = &mut all[i];
        if l.symbol != *symbol {
            return Err(format!("{sid} is no listing of {symbol}"));
        }
        let longer = last > l.last;
        (l.first, l.last, l.bars) = (l.first.min(first), l.last.max(last), l.bars + n);
        l.cusips.extend(cusips);
        if longer {
            changes.settle(l, sessions);
        }
    }
    for s in read.iter().map(|x| &x.0) {
        let Some(old) = &s.joins else { continue };
        let new = at.get(&s.sid).map(|i| all[*i].symbol.clone());
        let i = at.get(old).ok_or_else(|| format!("{old}: no such listing to join to {}", s.sid))?;
        (all[*i].ending, all[*i].successor, all[*i].proof) = (Ending::Renamed, new, Proof::AsOfBars);
    }
    all.sort_by(|a, b| (&a.symbol, a.first).cmp(&(&b.symbol, b.first)));
    Ok(())
}

/// Changes of ticker entered by hand, as endings of the listings for which nothing else is known.
pub fn renamed_by_hand(all: &mut [Listing], renames: &[Renamed]) {
    for r in renames {
        for l in all.iter_mut().filter(|l| l.symbol == r.old && (l.last.0 - r.last.0).abs() <= SLACK && l.ending == Ending::ToOtcOrUnknown) {
            (l.ending, l.successor, l.proof) = (Ending::Renamed, Some(r.new.clone()), Proof::ByHand);
        }
    }
}

/// Are the bars of two listings on the same days those of two companies?
fn differ(bars: &Bars, a: &[Row], b: &[Row]) -> bool {
    let (mut i, mut j, mut n, mut same) = (0, 0, 0, 0);
    while i < a.len() && j < b.len() {
        let (x, y) = (a[i] as usize, b[j] as usize);
        match bars.day[x].cmp(&bars.day[y]) {
            std::cmp::Ordering::Less => i += 1,
            std::cmp::Ordering::Greater => j += 1,
            std::cmp::Ordering::Equal => {
                (i, j, n) = (i + 1, j + 1, n + 1);
                same += ((bars.close[x] / bars.close[y] - 1.0).abs() < 1e-4) as usize;
            }
        }
    }
    n >= 5 && (same as f64 / n as f64) < 0.5
}

/// Gives the bars of a renamed listing from before its successor's first bar to the successor and drops the rest: Alpaca has them there
/// too. A listing is not folded into one that has other bars on the same days; a later one of that ticker is taken instead.
pub fn fold_renames(all: &mut [Listing], rows: Rows, bars: &Bars) -> Rows {
    let mut by: HashMap<Ticker, Vec<(Sid, Day, Day)>> = HashMap::new();
    for l in all.iter().filter(|l| rows.contains_key(&l.sid)) {
        by.entry(l.symbol.clone()).or_default().push((l.sid.clone(), l.first, l.last));
    }
    let mut into: HashMap<Sid, (Sid, Day)> = HashMap::new();
    for l in all.iter_mut().filter(|l| l.ending == Ending::Renamed) {
        let Some(own) = rows.get(&l.sid) else { continue };
        let new = l.successor.clone().unwrap_or_else(|| "".into());
        let fits: Vec<_> = by.get(&new).into_iter().flatten().filter(|(s, f, z)| *s != l.sid && *z >= l.last && f.0 <= l.last.0 + 60).collect();
        let Some(one) = fits.first() else {
            l.ending = if new.ends_with('Q') && new.chars().count() >= 5 { Ending::Worthless } else { Ending::ToOtcOrUnknown };
            continue;
        };
        let other = || fits[1..].iter().find(|(s, f, _)| f.0 >= l.last.0 - SLACK && !differ(bars, own, &rows[s]));
        match if differ(bars, own, &rows[&one.0]) { other() } else { Some(one) } {
            Some((s, ..)) => {
                into.insert(l.sid.clone(), (s.clone(), bars.day[rows[s][0] as usize]));
            }
            None => l.ending = Ending::ToOtcOrUnknown,
        }
    }
    let mut out = Rows::new();
    for (sid, mut r) in rows {
        let mut cur = sid;
        for _ in 0..10 {
            let Some((next, cut)) = into.get(&cur) else { break };
            r.truncate(r.partition_point(|i| bars.day[*i as usize] < *cut));
            cur = next.clone();
        }
        if !r.is_empty() {
            out.entry(cur).or_default().extend(r);
        }
    }
    out.values_mut().for_each(|r| r.sort_by_key(|i| bars.day[*i as usize]));
    out
}

/// Two listings with the same bars.
#[derive(Clone, Debug, PartialEq)]
pub struct Twin {
    pub a: Sid,
    pub b: Sid,
    pub first: Day,
    pub last: Day,
    pub n: usize,
}

const TWIN_DAYS: usize = 5;
/// Days with fewer shares do not count: small numbers are equal by chance.
const TWIN_VOLUME: f64 = 5000.0;

/// What `twins` needs of a bar.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Print {
    pub day: Day,
    pub close: f64,
    pub volume: f64,
}

/// Pairs of listings with at least `TWIN_DAYS` equal bars (day, close and volume), equal on nine tenths of the days both traded.
pub fn twins(stocks: &[(Sid, Vec<Print>)]) -> Vec<Twin> {
    use rayon::prelude::*;
    use std::hash::{BuildHasher, BuildHasherDefault, DefaultHasher};
    // one number a bar instead of the bar: a chance hit only adds a pair that is then compared bar by bar
    let hasher = BuildHasherDefault::<DefaultHasher>::default();
    let big = |x: &&Print| x.volume >= TWIN_VOLUME;
    let of = |(i, s): (usize, &(Sid, Vec<Print>))| {
        s.1.iter().filter(big).map(|x| (hasher.hash_one((x.day, x.close.to_bits(), x.volume.to_bits())), i as u32)).collect::<Vec<_>>()
    };
    let mut keys: Vec<(u64, u32)> = stocks.par_iter().enumerate().flat_map_iter(of).collect();
    keys.par_sort_unstable();
    let mut pairs: HashMap<(u32, u32), usize> = HashMap::new();
    for g in keys.chunk_by(|a, b| a.0 == b.0).filter(|g| g.len() > 1) {
        for (i, a) in g.iter().enumerate() {
            g[i + 1..].iter().for_each(|b| *pairs.entry((a.1, b.1)).or_default() += 1);
        }
    }
    let mut out: Vec<Twin> = pairs.into_iter().filter(|(_, n)| *n >= TWIN_DAYS).filter_map(|((a, b), _)| compare(&stocks[a as usize], &stocks[b as usize])).collect();
    out.sort_by(|x, y| (&x.a, &x.b).cmp(&(&y.a, &y.b)));
    out
}

fn compare(a: &(Sid, Vec<Print>), b: &(Sid, Vec<Print>)) -> Option<Twin> {
    let big = |s: &(Sid, Vec<Print>)| s.1.iter().filter(|x| x.volume >= TWIN_VOLUME).copied().collect::<Vec<_>>();
    let there: HashMap<Day, Print> = big(b).into_iter().map(|x| (x.day, x)).collect();
    let both: Vec<(Day, bool)> = big(a).into_iter().filter_map(|x| there.get(&x.day).map(|y| (x.day, x == *y))).collect();
    let same: Vec<Day> = both.iter().filter(|x| x.1).map(|x| x.0).collect();
    let (first, last) = (*same.first()?, *same.last()?);
    let common = both.iter().filter(|x| x.0 >= first && x.0 <= last).count();
    let (x, y) = if a.0 < b.0 { (&a.0, &b.0) } else { (&b.0, &a.0) };
    (same.len() >= TWIN_DAYS && same.len() as f64 >= 0.9 * common as f64).then(|| Twin { a: x.clone(), b: y.clone(), first, last, n: same.len() })
}

/// A copy that was joined to the listing that keeps the bars.
#[derive(Clone, Debug)]
pub struct Joined {
    pub copy: Sid,
    pub kept: Sid,
    pub old: Ticker,
    pub new: Ticker,
    pub first: Day,
    pub last: Day,
    pub n: usize,
}

/// Which of two twins keeps the bars: the one whose ticker came later; when that is not known, the one whose price goes on from there,
/// or that trades longer.
fn keeps(bars: &Bars, history: &TickerHistory, t: &Twin, rows: &Rows) -> (bool, Ticker, Ticker) {
    let day = |i: Row| bars.day[i as usize];
    let named = |s: &Sid| rows[s].iter().rev().find(|i| day(**i) <= t.last).map(|i| bars.name(*i).clone()).unwrap_or_else(|| s.clone());
    let (na, nb) = (named(&t.a), named(&t.b));
    // did the stock now filed as `later` carry the ticker `earlier`? Alpaca files all years under the newest one
    let had = |s: &Sid, later: &Ticker, earlier: &Ticker| {
        let own = rows[s].iter().rev().find(|i| bars.name(**i) == later).map_or(t.last, |i| day(*i));
        later != earlier && history.spans(later, t.first, own).iter().skip(1).any(|x| x.ticker == *earlier && x.from <= t.last && t.last.0 <= x.to.0 + SLACK)
    };
    let rank = |s: &Sid| {
        let r = &rows[s];
        let i = r.partition_point(|i| day(*i) <= t.last);
        let jump = if i < r.len() { (bars.open[r[i] as usize] / bars.close[r[i - 1] as usize]).ln().abs() } else { 0.6 };
        (-((jump / 0.2) as i64), day(r[r.len() - 1]), r.len())
    };
    let (x, y) = (had(&t.a, &na, &nb), had(&t.b, &nb, &na));
    ((x && !y) || (x == y && rank(&t.a) >= rank(&t.b)), na, nb)
}

/// One company, one listing: of two with the same bars one keeps them, the other's older bars go to it, copies are dropped.
pub fn fold_twins(rows: &mut Rows, bars: &Bars, history: &TickerHistory) -> Vec<Joined> {
    let mut done = Vec::new();
    for _ in 0..4 {
        // three tickers of one company need another round
        let print = |i: &Row| Print { day: bars.day[*i as usize], close: bars.close[*i as usize], volume: bars.volume[*i as usize] };
        let stocks: Vec<(Sid, Vec<Print>)> = rows.iter().map(|(s, r)| (s.clone(), r.iter().map(print).collect())).collect();
        let mut t = twins(&stocks);
        drop(stocks);
        if t.is_empty() {
            break;
        }
        t.sort_by_key(|x| std::cmp::Reverse(x.n));
        let mut used: HashSet<Sid> = HashSet::new();
        for t in &t {
            if used.contains(&t.a) || used.contains(&t.b) {
                continue;
            }
            used.extend([t.a.clone(), t.b.clone()]);
            let (a_keeps, na, nb) = keeps(bars, history, t, rows);
            let (kept, copy, new, old) = if a_keeps { (&t.a, &t.b, na, nb) } else { (&t.b, &t.a, nb, na) };
            let day = |i: &Row| bars.day[*i as usize];
            let there: HashSet<Day> = rows[kept].iter().map(day).collect();
            let begins = day(&rows[kept][0]);
            let (mut stay, mut moved) = (Vec::new(), Vec::new());
            for i in rows.remove(copy).unwrap_or_default() {
                let (d, both) = (day(&i), there.contains(&day(&i)));
                if d <= t.last && !both && (d >= t.first || begins >= t.first) {
                    moved.push(i);
                } else if !(d <= t.last && both && d >= t.first) {
                    stay.push(i);
                }
            }
            if !stay.is_empty() {
                rows.insert(copy.clone(), stay);
            }
            if let Some(r) = rows.get_mut(kept) {
                r.extend(moved);
                r.sort_by_key(day);
            }
            done.push(Joined { copy: copy.clone(), kept: kept.clone(), old, new, first: t.first, last: t.last, n: t.n });
        }
    }
    done
}
