//! The tests a history has to pass before it replaces the one in use.
//!
//! A split listed before the shares trade after it waits by itself: for `LATE` days after the listed day a missing price step is only
//! reported (`waiting`), then somebody has to look. Nothing is adjusted meanwhile, and a price that did step would fail as unexplained.
use crate::build::{Built, Kept};
use crate::columns::{scan, Table};
use crate::fold::{twins, Print};
use crate::match_actions::{EventKind, Looked, Verdict};
use crate::{Res, Sid};
use rayon::prelude::*;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use tl_engine::calendar::Day;

/// Days a listed split may stay without a step of the price.
pub const LATE: i32 = 15;
const RATIOS: [f64; 27] = [
    2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0, 12.0, 14.0, 15.0, 16.0, 18.0, 20.0, 25.0, 30.0, 35.0, 40.0, 45.0, 50.0, 60.0, 70.0, 75.0, 80.0, 90.0, 100.0,
];
const SHOWN: usize = 8;

#[derive(Clone, Debug)]
pub struct Test {
    pub name: &'static str,
    /// what breaks the rule
    pub bad: Vec<String>,
}

impl Test {
    pub fn ok(&self) -> bool {
        self.bad.is_empty()
    }
    pub fn detail(&self) -> String {
        self.bad.iter().take(SHOWN).cloned().collect::<Vec<_>>().join("; ")
    }
}

/// Is a step of the price near that of a split 1:2 to 1:100 or of a forward one, or beyond 1:100?
fn near_ratio(step: f64) -> bool {
    let x = step.ln().abs();
    x.is_finite() && (RATIOS.iter().any(|r| (x - r.ln()).abs() < 0.15) || x > 100f64.ln())
}

/// May the price still lack this split on the last day of the data?
fn waits(l: &Looked, end: Day) -> bool {
    l.verdict == Verdict::NoStep && (0..=LATE).contains(&(end.0 - l.ex.0))
}

/// The listed splits without a step of the price that are given time.
pub fn waiting(b: &Built) -> Vec<String> {
    let end = b.finals.iter().map(|f| f.last).max().unwrap_or(Day(0));
    b.found.looked.iter().filter(|(_, l)| l.review.is_some() && waits(l, end)).map(|(s, l)| format!("{s} {}", l.ex)).collect()
}

/// Different bars of each day: (day, close, volume) once, so that dropping a copy of a stock is no loss.
pub fn bars_per_day(file: &Path) -> Res<BTreeMap<Day, usize>> {
    let mut all: Vec<(Day, u32, u64)> = Vec::new();
    scan(file, &["date", "close", "volume"], |b| {
        let t = Table::of(file, b.clone());
        let (day, close, volume) = (t.day("date")?, t.number("close")?, t.number("volume")?);
        for ((d, c), v) in day.into_iter().zip(close).zip(volume) {
            let missing = || "a row without day, close or volume".to_string();
            all.push((d.ok_or_else(missing)?, (c.ok_or_else(missing)? as f32).to_bits(), v.ok_or_else(missing)?.to_bits()));
        }
        Ok(())
    })?;
    all.par_sort_unstable();
    all.dedup();
    Ok(all.chunk_by(|a, b| a.0 == b.0).map(|g| (g[0].0, g.len())).collect())
}

/// The days on which the new history has lost at least 0.5% of the bars the old one had.
fn lost(old: &BTreeMap<Day, usize>, new: &BTreeMap<Day, usize>) -> Vec<String> {
    let of = |d: &Day| new.get(d).copied().unwrap_or(0);
    old.iter().filter(|(d, n)| (of(d) as f64) < 0.995 * **n as f64).map(|(d, n)| format!("{d}: {n} to {}", of(d))).collect()
}

/// The days with 7% fewer stocks than the median of the 21 sessions up to them.
fn thin(per_day: &BTreeMap<Day, usize>) -> Vec<String> {
    let x: Vec<(&Day, &usize)> = per_day.iter().collect();
    let median = |i: usize| {
        let mut w: Vec<usize> = x[i.saturating_sub(20)..=i].iter().map(|p| *p.1).collect();
        w.sort();
        (w[(w.len() - 1) / 2] + w[w.len() / 2]) as f64 / 2.0
    };
    (4..x.len()).filter(|i| (*x[*i].1 as f64) < 0.93 * median(*i)).map(|i| format!("{}: {}", x[i].0, x[i].1)).collect()
}

/// What is wrong within one stock's rows: each finding with the test it breaks.
fn rows(b: &Built, k: &Kept) -> [Option<String>; 4] {
    let x = &b.bars;
    let at = |i: usize| format!("{} {}", k.sid, x.day[k.rows[i] as usize]);
    let n = 0..k.rows.len();
    let prices = |i: usize| [&x.open, &x.high, &x.low, &x.close].map(|p| p[k.rows[i] as usize]);
    let order = n.clone().skip(1).find(|i| x.day[k.rows[*i] as usize] <= x.day[k.rows[*i - 1] as usize]);
    let price = n.clone().find(|i| prices(*i).iter().any(|p| !(*p as f32 > 0.0 && (*p * k.factor[*i]) as f32 > 0.0 && p.is_finite())));
    let volume = n.clone().find(|i| x.volume[k.rows[*i] as usize].partial_cmp(&0.0) != Some(std::cmp::Ordering::Greater));
    let hold = n.clone().find(|i| {
        let [o, h, l, c] = prices(*i);
        h < o.max(c) * (1.0 - 1e-5) || l > o.min(c) * (1.0 + 1e-5)
    });
    [order, price, volume, hold].map(|i| i.map(at))
}

/// The days on which two stocks of the history carry one ticker.
fn shared_tickers(b: &Built) -> Vec<String> {
    let mut x: Vec<(&str, Day)> = b.kept.iter().flat_map(|k| k.rows.iter().map(|r| (&**b.bars.name(*r), b.bars.day[*r as usize]))).collect();
    x.par_sort_unstable();
    x.windows(2).filter(|w| w[0] == w[1]).map(|w| format!("{} {}", w[0].0, w[0].1)).collect()
}

/// Is a listing typed as a share although its ticker or name says otherwise?
fn no_share(symbol: &str, name: &str) -> bool {
    let n = name.to_lowercase();
    let word = |w: &str| n.split(|c: char| !c.is_alphanumeric() && c != '_').any(|x| x == w);
    let says = (word("warrant") || word("warrants") || word("rights")) && !n.contains("common") && !n.contains("ordinary");
    says || [".WS", ".U", ".RT", ".PR"].iter().any(|s| symbol.contains(s))
}

/// Jumps that somebody has looked at: sid, date, note, source. Without the file, none.
fn reviewed(file: &Path) -> Res<(HashSet<(Sid, Day)>, Vec<String>)> {
    if !file.exists() {
        return Ok(Default::default());
    }
    let e = |x: csv::Error| format!("{}: {x}", file.display());
    let mut r = csv::Reader::from_path(file).map_err(e)?;
    let (mut out, mut without) = (HashSet::new(), Vec::new());
    for l in r.deserialize::<HashMap<String, String>>() {
        let l = l.map_err(e)?;
        let of = |c: &str| l.get(c).map(String::as_str).ok_or_else(|| format!("{}: no column {c}", file.display()));
        if !crate::hand::names_source(of("source")?) {
            without.push(format!("{} {}", of("sid")?, of("date")?));
        }
        out.insert((of("sid")?.into(), Day::parse(of("date")?)?));
    }
    Ok((out, without))
}

/// All tests. `file`: the history as written, `before`: the one in use, `jumps`: the list of reviewed jumps, `last`: the last day of the raw bars.
pub fn check(b: &Built, file: &Path, before: Option<&Path>, jumps: &Path, last: Day) -> Res<Vec<Test>> {
    let end = b.finals.iter().map(|f| f.last).max().ok_or("an empty history")?;
    let shares: HashSet<&Sid> = b.finals.iter().filter(|f| f.paper == "share").map(|f| &f.sid).collect();
    let (seen, without) = reviewed(jumps)?;
    let mut out: Vec<Test> = Vec::new();
    let mut add = |name: &'static str, bad: Vec<String>| out.push(Test { name, bad });

    let found: Vec<[Option<String>; 4]> = b.kept.par_iter().map(|k| rows(b, k)).collect();
    let names = ["one row per stock and day, in order", "no price zero, negative or missing", "no day without volume", "high and low hold open and close"];
    for (i, name) in names.into_iter().enumerate() {
        add(name, found.iter().filter_map(|x| x[i].clone()).collect());
    }
    add("one row per ticker and day", shared_tickers(b));
    let ends_raw = |k: &&Kept| k.factor.last().is_none_or(|f| (f - 1.0).abs() > 1e-5);
    add("adjusted price of the last day is the raw one", b.kept.iter().filter(ends_raw).map(|k| k.sid.to_string()).collect());

    let steps = b.found.unexplained.iter().filter(|u| shares.contains(&u.sid) && near_ratio(u.step.open) && !seen.contains(&(u.sid.clone(), u.day)));
    add("no price step like a split without a split behind it", steps.map(|u| format!("{} {} {:.3}", u.sid, u.day, u.step.open)).collect());
    add("every reviewed jump has a source", without);
    let print = |r: &u32| Print { day: b.bars.day[*r as usize], close: b.bars.close[*r as usize], volume: b.bars.volume[*r as usize] };
    let prints: Vec<(Sid, Vec<Print>)> = b.kept.iter().map(|k| (k.sid.clone(), k.rows.iter().map(print).collect())).collect();
    add("no stock twice under two ids", twins(&prints).iter().map(|t| format!("{} {} {}", t.a, t.b, t.n)).collect());

    let by: HashMap<&Sid, &Kept> = b.kept.iter().map(|k| (&k.sid, k)).collect();
    let applied: HashSet<(&Sid, Day)> = b.found.events.iter().filter(|(_, e)| e.kind != EventKind::Cash).map(|(s, e)| (s, e.day)).collect();
    let fits = |l: &Looked| matches!(l.verdict, Verdict::Fits | Verdict::Moved | Verdict::WithPayment);
    let missing = b.found.looked.iter().filter(|(_, l)| fits(l)).filter_map(|(s, l)| Some((s, b.bars.day[by.get(s)?.rows[l.row?] as usize])));
    add("every listed split that fits the price is applied", missing.filter(|x| !applied.contains(x)).map(|(s, d)| format!("{s} {d}")).collect());
    let open = b.found.looked.iter().filter(|(s, l)| shares.contains(s) && !waits(l, end)).filter_map(|(s, l)| Some(format!("{s} {} {}", l.ex, l.review.as_ref()?)));
    add("nothing listed or proven is left without an explanation", open.collect());
    let odd = b.finals.iter().filter(|f| f.paper == "share" && no_share(f.symbol.as_deref().unwrap_or(""), f.name.as_deref().unwrap_or("")));
    add("no warrant, right, unit or preferred share typed as a share", odd.map(|f| f.sid.to_string()).collect());

    add("the last session is there", if end < last { vec![end.to_string()] } else { Vec::new() });
    let mut per_day: BTreeMap<Day, usize> = BTreeMap::new();
    b.kept.iter().flat_map(|k| &k.rows).for_each(|r| *per_day.entry(b.bars.day[*r as usize]).or_default() += 1);
    add("no session with 7% fewer stocks than usual", thin(&per_day));
    if let Some(old) = before {
        add("no session lost 0.5% of its rows since the last build", lost(&bars_per_day(old)?, &bars_per_day(file)?));
    }
    Ok(out)
}

/// The result as a file `NAME_check.json`, in the shape its readers know.
pub fn report(b: &Built, tests: &[Test], built_at: &str) -> serde_json::Value {
    let end = b.finals.iter().map(|f| f.last).max().map(|d| d.to_string());
    let tests: Vec<_> = tests.iter().map(|t| serde_json::json!({"test": t.name, "ok": t.ok(), "n": t.bad.len(), "detail": t.detail()})).collect();
    serde_json::json!({
        "ok": tests.iter().all(|t| t["ok"] == true),
        "counts": {
            "built_at": built_at, "data_end": end, "rows": b.kept.iter().map(|k| k.rows.len()).sum::<usize>(), "sids": b.kept.len(), "sp500_fixes": b.sp500_fixes,
            "prints_repaired": b.found.repairs.len(), "events": b.found.events.len(), "actions": b.found.looked.len(), "unexplained": b.found.unexplained.len(),
            "new_sids_cut": b.found.cuts.len(), "copies_joined": b.joined.len(), "waiting": waiting(b),
        },
        "tests": tests,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn looked(ex: Day, verdict: Verdict) -> Looked {
        Looked { ex, candidate: None, source: "reverse_splits".into(), listed_under: None, verdict, row: None, step_open: 1.0, step_close: 1.0, review: Some("no step".into()) }
    }

    #[test]
    fn a_split_the_price_does_not_show_yet_waits_fifteen_days() {
        let ex = Day::parse("2026-12-28").unwrap();
        assert!(waits(&looked(ex, Verdict::NoStep), ex));
        assert!(waits(&looked(ex, Verdict::NoStep), Day(ex.0 + 15)));
        assert!(!waits(&looked(ex, Verdict::NoStep), Day(ex.0 + 16)));
        assert!(!waits(&looked(ex, Verdict::NoRatio), ex)); // a proven exchange of shares does not wait
    }

    #[test]
    fn a_step_near_a_split_ratio_is_seen_both_ways() {
        assert!(near_ratio(0.1) && near_ratio(10.3) && near_ratio(400.0));
        assert!(!near_ratio(1.2) && !near_ratio(f64::NAN));
    }

    #[test]
    fn lost_bars_and_thin_days_are_found() {
        let days = |n: &[usize]| n.iter().enumerate().map(|(i, n)| (Day(i as i32), *n)).collect::<BTreeMap<_, _>>();
        assert_eq!(lost(&days(&[1000, 1000]), &days(&[1000, 994])).len(), 1);
        assert!(lost(&days(&[1000]), &days(&[996, 1000])).is_empty());
        assert_eq!(thin(&days(&[100, 100, 100, 100, 100, 92, 100])).len(), 1);
    }

    #[test]
    fn a_warrant_is_no_share() {
        assert!(no_share("ABC.WS", "") && no_share("ABCW", "ABC Corp. Warrants"));
        assert!(!no_share("ABC", "Wright Medical Common Stock") && !no_share("ABC", "ABC Common Stock and Rights"));
    }
}
