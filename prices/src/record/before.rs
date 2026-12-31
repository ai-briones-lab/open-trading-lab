//! What the scanner knows of each stock before 4:00 of a day (`tl_engine::scan::Before`), from files that the night before has left.
//!
//! - Yesterday's close and a usual day's shares: raw daily bars before the day, of this year and the last; the mean of up to 50 days that traded, `FEWEST` at least.
//! - Which paper has the ticker, and what it is: the listings of the history (`history build`). For a past day these are today's: tickers are then today's tickers.
//! - Splits near the day, announced ones too: under the ticker listed and under the one its bars are filed under today.
use crate::actions::{Action, Kind};
use crate::columns::Table;
use crate::store::{batches, read_batch, Bar};
use crate::tickers::TickerHistory;
use crate::{Res, Sid, Ticker};
use rayon::prelude::*;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use tl_engine::calendar::{Day, NyClock, Session, OPEN};
use tl_engine::scan::{Before, Rule, Unfit};
use tl_engine::units::Price;

const USUAL: usize = 50;
const FEWEST: usize = 20;
/// Days since the last daily bar, and since the last regular minute.
const SILENT: i32 = 10;
const LAST_MINUTE: i32 = 5;
/// Changes of ticker that are followed.
const RENAMED: usize = 6;
const NEAR_SPLIT: i32 = 8;
/// How far yesterday's close may be from that of the minute bars.
const OTHER: f64 = 0.05;

/// The listings and splits, for any number of days.
pub struct Reference {
    listings: HashMap<Ticker, Vec<Listed>>,
    splits: HashMap<Ticker, Vec<Day>>,
}

#[derive(Clone, Debug)]
struct Listed {
    first: Day,
    last: Day,
    /// Has not ended.
    goes_on: bool,
    /// A common share or an ADR; the history has no other papers it calls that.
    share: bool,
}

impl Reference {
    /// `history`: the name of the daily history, `stocks`.
    pub fn read(data: &Path, history: &str) -> Res<Reference> {
        let actions = crate::actions::load(&data.join("corporate_actions"))?;
        Ok(Reference { listings: listings(data, history)?, splits: splits(&actions, &TickerHistory::new(&actions, Vec::new())) })
    }

    fn listed(&self, t: &str, day: Day) -> Option<&Listed> {
        self.listings.get(t)?.iter().find(|l| l.first <= day && (day <= l.last || l.goes_on))
    }

    /// `None`: no stock that the scanner could find, whatever happens on the day; it closed above `highest`.
    fn of(&self, t: &Ticker, day: Day, daily: &Daily, highest: f64) -> Option<Before> {
        let close = Price::new(daily.close).filter(|_| daily.close <= highest)?;
        let listed = self.listed(t, day);
        let split = self.splits.get(t).is_some_and(|v| v.iter().any(|d| (d.0 - day.0).abs() <= NEAR_SPLIT));
        let unfit = match listed {
            Some(l) if !l.share => Some(Unfit::NotCommon),
            Some(l) if l.first < day => split.then_some(Unfit::Split),
            Some(_) | None => Some(Unfit::OwnerUnclear),
        };
        Some(Before { close, usual: daily.usual, unfit })
    }
}

/// The papers that the history files.
struct Papers {
    /// A share or not.
    by_sid: HashMap<Sid, bool>,
    by_ticker: HashMap<Ticker, Vec<(Day, Day, bool)>>,
}

impl Papers {
    fn read(path: &Path) -> Res<Papers> {
        let t = Table::read(path, &["sid", "symbol", "first_date", "last_date", "type"])?;
        let (sid, symbol, first, last, kind) = (t.text("sid")?, t.text("symbol")?, t.day("first_date")?, t.day("last_date")?, t.text("type")?);
        let mut out = Papers { by_sid: HashMap::new(), by_ticker: HashMap::new() };
        for i in 0..sid.len() {
            let (Some(sid), Some(symbol), Some(first), Some(last)) = (&sid[i], &symbol[i], first[i], last[i]) else { return Err(format!("{}: row {i} has a gap", path.display())) };
            let share = kind[i].as_deref() == Some("share");
            out.by_sid.insert(sid.clone(), share);
            out.by_ticker.entry(symbol.clone()).or_default().push((first, last, share));
        }
        Ok(out)
    }

    /// A share or not. The history joins or cuts some periods of a ticker that the other table does not, and calls them otherwise (SMRT there, SMRT@2016 and SMRT@2021
    /// here): then the paper that has the ticker last in that time says what it is. `None`: not filed.
    fn kind(&self, sid: &Sid, ticker: &Ticker, first: Day, last: Day) -> Option<bool> {
        let there = || self.by_ticker.get(ticker)?.iter().filter(|p| p.0 <= last && p.1 >= first).max_by_key(|p| p.1).map(|p| p.2);
        self.by_sid.get(sid).copied().or_else(there)
    }
}

/// The last day under a ticker that the history does not file, and the next ticker.
struct Change {
    from: Ticker,
    last: Day,
    to: Ticker,
}

/// The history files a stock under its last ticker only: what it is there, a share or not, it is under its earlier ones.
fn follow(changes: &[Change], listings: &mut HashMap<Ticker, Vec<Listed>>) {
    let next = |t: &Ticker, last: Day| changes.iter().find(|c| c.from == *t && c.last == last);
    let ends: Vec<bool> = changes.iter().map(|c| {
        let (mut now, mut share) = (c, false);
        for _ in 0..RENAMED {
            // the earliest that goes on after the change
            let Some(after) = listings.get(&now.to).and_then(|v| v.iter().filter(|l| l.last > now.last).min_by_key(|l| l.last)) else { break };
            share = after.share;
            let Some(n) = next(&now.to, after.last) else { break };
            now = n;
        }
        share
    }).collect();
    for (c, share) in changes.iter().zip(ends) {
        if let Some(l) = listings.get_mut(&c.from).and_then(|v| v.iter_mut().find(|l| l.last == c.last)) {
            l.share |= share;
        }
    }
}

fn listings(data: &Path, history: &str) -> Res<HashMap<Ticker, Vec<Listed>>> {
    let folder = data.join("derived/daily");
    // `listings` holds the papers of the history, `securities` every ticker that ever had bars
    let papers = Papers::read(&folder.join(format!("{history}_listings.parquet")))?;
    let file = folder.join(format!("{history}_securities.parquet"));
    let t = Table::read(&file, &["sid", "symbol", "first_date", "last_date", "ending", "successor"])?;
    let (sid, symbol, first, last, ending) = (t.text("sid")?, t.text("symbol")?, t.day("first_date")?, t.day("last_date")?, t.text("ending")?);
    let mut out: HashMap<Ticker, Vec<Listed>> = HashMap::new();
    let successor = t.text("successor")?;
    for i in 0..sid.len() {
        let (Some(sid), Some(symbol), Some(first), Some(last)) = (&sid[i], &symbol[i], first[i], last[i]) else {
            return Err(format!("{}: row {i} has a gap", file.display()));
        };
        let goes_on = ending[i].as_deref() == Some("listed");
        out.entry(symbol.clone()).or_default().push(Listed { first, last, goes_on, share: papers.kind(sid, symbol, first, last) == Some(true) });
    }
    let kind = |i: usize| papers.kind(sid[i].as_ref()?, symbol[i].as_ref()?, first[i]?, last[i]?);
    let renamed = (0..sid.len()).filter(|&i| ending[i].as_deref() == Some("renamed") && kind(i).is_none());
    let changes: Vec<Change> = renamed.filter_map(|i| Some(Change { from: symbol[i].clone()?, last: last[i]?, to: successor[i].clone()? })).collect();
    follow(&changes, &mut out);
    // where two overlap, the one that began last has the ticker
    out.values_mut().for_each(|v| v.sort_by_key(|l| std::cmp::Reverse(l.first)));
    if out.is_empty() {
        return Err(format!("{} is empty", file.display()));
    }
    Ok(out)
}

fn splits(actions: &[Action], history: &TickerHistory) -> HashMap<Ticker, Vec<Day>> {
    let mut out: HashMap<Ticker, Vec<Day>> = HashMap::new();
    for a in actions.iter().filter(|a| a.kind.splits() || a.kind == Kind::UnitSplit) {
        let (Some(t), Some(ex)) = (&a.symbol, a.ex) else { continue };
        for t in HashSet::from([t.clone(), history.now(t, ex)]) {
            out.entry(t).or_default().push(ex);
        }
    }
    out
}

/// A stock's daily bars before a day.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Daily {
    pub close: f64,
    pub usual: f64,
}

/// `None`: too few days, or none lately. `bars` in order of the days.
fn daily(bars: &[Bar], day: Day) -> Option<Daily> {
    let from = Day::civil(day.ymd().0 - 1, 1, 1);
    let v = &bars[bars.partition_point(|b| b.day < from)..bars.partition_point(|b| b.day < day)];
    let last = v.last().filter(|b| day.0 - b.day.0 <= SILENT)?;
    let days = &v[v.len().saturating_sub(USUAL)..];
    (days.len() >= FEWEST).then(|| Daily { close: last.close, usual: days.iter().map(|b| b.volume).sum::<f64>() / days.len() as f64 })
}

/// The scanner's rules, from their file.
pub fn rules(path: &Path) -> Res<Vec<Rule>> {
    let text = std::fs::read_to_string(path).map_err(|x| format!("{}: {x}", path.display()))?;
    Rule::list(&text).map_err(|x| format!("{}: {x}", path.display()))
}

/// The highest close of yesterday from which any of the rules can find a stock.
pub fn highest(rules: &[Rule]) -> f64 {
    rules.iter().map(Rule::highest).fold(0.0, f64::max) + 1e-6
}

/// For each of `days` what is known of every stock the scanner could find on it. The close of the minute bars is not looked at (`compare_closes`).
/// `highest`: no higher close of yesterday matters (`Rule::highest`).
pub fn read(data: &Path, reference: &Reference, days: &[Day], highest: f64) -> Res<Vec<BTreeMap<Ticker, Before>>> {
    let (Some(first), Some(last)) = (days.iter().min(), days.iter().max()) else { return Ok(Vec::new()) };
    let years = first.ymd().0 - 1..=last.ymd().0;
    let of_year = |f: &Path| f.parent().and_then(|p| p.file_name()?.to_str()?.strip_prefix("year=")?.parse().ok()).is_some_and(|y: i32| years.contains(&y));
    let groups: Vec<Vec<_>> = batches(&data.join("bars/1Day/raw"))?.into_values().map(|v| v.into_iter().filter(|f| of_year(f)).collect()).collect();
    let one = |files: &Vec<_>| -> Res<Vec<(usize, Ticker, Before)>> {
        let mut out = Vec::new();
        for (t, bars) in read_batch(files)? {
            let known = |&day: &Day| reference.of(&t, day, &daily(&bars, day)?, highest);
            out.extend(days.iter().enumerate().filter_map(|(i, d)| Some((i, t.clone(), known(d)?))));
        }
        Ok(out)
    };
    let mut out = vec![BTreeMap::new(); days.len()];
    for (i, t, b) in groups.par_iter().map(one).collect::<Res<Vec<_>>>()?.into_iter().flatten() {
        out[i].insert(t, b);
    }
    Ok(out)
}

/// Marks the stocks whose close yesterday is not the one of the last regular minute before the day: a wrong print or another company. Without a minute in
/// the last days nothing is said. Reads the minute bars of every fit stock.
pub fn compare_closes(data: &Path, sessions: &[Session], day: Day, stocks: &mut BTreeMap<Ticker, Before>) -> Res<()> {
    let first = Day(day.0 - LAST_MINUTE);
    let months: std::collections::BTreeSet<String> = [first, Day(day.0 - 1)].map(Day::month).into();
    let close_of = |d: Day| sessions.binary_search_by_key(&d, |s| s.day).ok().map(|i| sessions[i].close);
    let last = |t: &Ticker| -> Res<Option<f64>> {
        let mut out: Option<(i64, f64)> = None;
        for m in &months {
            let p = data.join(crate::download::minute_path(t, m));
            if !p.exists() {
                continue;
            }
            let b = Table::read(&p, &["timestamp", "close"])?;
            let mut clock = NyClock::default();
            for (ts, close) in b.time("timestamp")?.into_iter().zip(b.number("close")?) {
                let (Some(ts), Some(close)) = (ts, close) else { continue };
                let (d, minute) = clock.split(ts);
                if (first..day).contains(&d) && minute >= OPEN && close_of(d).is_some_and(|c| minute < c) && out.is_none_or(|o| o.0 < ts) {
                    out = Some((ts, close));
                }
            }
        }
        Ok(out.map(|x| x.1))
    };
    let fit: Vec<(&Ticker, &mut Before)> = stocks.iter_mut().filter(|(_, b)| b.unfit.is_none()).collect();
    fit.into_par_iter().try_for_each(|(t, b)| {
        if last(t)?.is_some_and(|c| (c / b.close.dollars() - 1.0).abs() > OTHER) {
            b.unfit = Some(Unfit::OtherClose);
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bar(day: i32, close: f64, volume: f64) -> Bar {
        Bar { day: Day(day), open: close, high: close, low: close, close, volume }
    }

    #[test]
    fn a_split_listed_under_an_earlier_ticker_counts_for_the_stock_of_today() {
        // Newegg took over Lianluo's listing in 2021; its split of 2020-10-26 is listed as LLIT, the bars are filed as NEGG
        let ex = Day::civil(2020, 10, 26);
        let split = Action { symbol: Some("LLIT".into()), ex: Some(ex), new_rate: Some(1.0), old_rate: Some(8.0), ..Action::empty(Kind::ReverseSplit) };
        let name = Action { old_symbol: Some("LLIT".into()), new_symbol: Some("NEGG".into()), process: Some(Day::civil(2021, 5, 20)), ..Action::empty(Kind::NameChange) };
        let actions = [split, name];
        let s = splits(&actions, &TickerHistory::new(&actions, Vec::new()));
        assert_eq!((s.get("NEGG"), s.get("LLIT")), (Some(&vec![ex]), Some(&vec![ex])));
    }

    #[test]
    fn a_usual_day_is_the_mean_of_the_last_fifty_and_never_of_the_day_itself() {
        let bars: Vec<Bar> = (19_900..20_001).map(|d| bar(d, 3.0, if d < 19_950 { 1e9 } else { 100.0 })).collect();
        assert_eq!(daily(&bars, Day(20_000)), Some(Daily { close: 3.0, usual: 100.0 }));
        assert_eq!(daily(&bars[..19], Day(19_920)), None, "19 days are too few");
        assert!(daily(&bars[..20], Day(19_929)).is_some() && daily(&bars[..20], Day(19_930)).is_none(), "ten days without a trade are the most");
    }

    fn reference(listed: Listed) -> Reference {
        Reference { listings: HashMap::from([("X".into(), vec![listed])]), splits: HashMap::from([("X".into(), vec![Day(20_100)])]) }
    }

    #[test]
    fn what_makes_a_stock_unfit() {
        let l = |first, last, share| Listed { first: Day(first), last: Day(last), goes_on: last == 19_999, share };
        let of = |l: Listed, day| reference(l).of(&"X".into(), Day(day), &Daily { close: 3.0, usual: 1.0 }, 100.0).unwrap().unfit;
        assert_eq!(of(l(19_000, 19_999, true), 20_000), None, "still listed");
        assert_eq!(of(l(19_000, 19_998, true), 20_000), Some(Unfit::OwnerUnclear));
        assert_eq!(of(l(20_000, 20_000, true), 20_000), Some(Unfit::OwnerUnclear), "yesterday's close is not this company's");
        assert_eq!(of(l(19_000, 19_999, false), 20_000), Some(Unfit::NotCommon));
        assert_eq!((of(l(19_000, 19_999, true), 20_091), of(l(19_000, 19_999, true), 20_092), of(l(19_000, 19_999, true), 20_108)), (None, Some(Unfit::Split), Some(Unfit::Split)));
    }

    #[test]
    fn a_stock_that_closed_too_high_is_not_looked_at() {
        let l = Listed { first: Day(19_000), last: Day(19_999), goes_on: true, share: true };
        let of = |close| reference(l.clone()).of(&"X".into(), Day(20_000), &Daily { close, usual: 1.0 }, 100.0);
        assert!(of(100.0).is_some() && of(100.01).is_none());
    }

    #[test]
    fn a_stock_is_the_same_paper_under_its_earlier_tickers_and_when_its_periods_are_cut() {
        // DPW, AULT and GPUS are one company; the history files it as GPUS. FUND was renamed too
        let data = std::env::temp_dir().join(format!("tl-renamed-{}", std::process::id()));
        std::fs::create_dir_all(data.join("derived/daily")).unwrap();
        let words = |x: &[&str]| crate::columns::text_col(x.iter().map(|s| Some(*s)));
        let days = |x: &[i32]| crate::columns::day_col(x.iter().map(|d| Some(Day(*d))));
        let names = ["DPW", "AULT", "GPUS", "FUND", "FUNX", "SMRT", "NOTE"];
        crate::columns::write(&data.join("derived/daily/h_securities.parquet"), vec![
            ("sid", words(&names)), ("symbol", words(&names)), ("first_date", days(&[1, 51, 71, 1, 51, 1, 1])), ("last_date", days(&[50, 70, 100, 50, 100, 100, 100])),
            ("ending", words(&["renamed", "renamed", "listed", "renamed", "listed", "listed", "listed"])), ("successor", words(&["AULT", "GPUS", "", "FUNX", "", "", ""])),
        ]).unwrap();
        crate::columns::write(&data.join("derived/daily/h_listings.parquet"), vec![
            ("sid", words(&["GPUS", "FUNX", "SMRT@1", "SMRT@60"])), ("symbol", words(&["GPUS", "FUNX", "SMRT", "SMRT"])), ("first_date", days(&[71, 51, 1, 60])), ("last_date", days(&[100, 100, 40, 100])),
            ("type", words(&["share", "fund", "share", "share"])),
        ]).unwrap();
        let l = listings(&data, "h").unwrap();
        std::fs::remove_dir_all(&data).unwrap();
        assert_eq!(names.map(|n| l[n][0].share), [true, true, true, false, false, true, false]);
    }
}
