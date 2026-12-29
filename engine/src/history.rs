//! What the daily history knows of single stocks: under which ticker each day traded, splits, dividends, and how a stock ended.
//!
//! Read from the files that `tl-prices` (`history build`) writes beside each other: `<stem>.parquet` (one row a stock and day), `<stem>_events.parquet`
//! (what was applied to its prices) and `<stem>_listings.parquet` (how a stock ended and what its owners got). Streams the days; holds only the stocks
//! asked for. Splits and dividends are checked against the history's own prices: a stock whose events do not explain its scale is an error.
use crate::calendar::Day;
use crate::replay::{col, f64s, open_reader, strs, times_ns, Res};
use arrow_array::types::Int16Type;
use arrow_array::{DictionaryArray, Float32Array};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// How far the scale of the history may lie from the product of the events: its prices are stored with 7 digits, and penny prices are rounded.
const SCALE_NOISE: f64 = 2e-4;
/// A new ticker that a second list names is the history's own when both are at most so many days apart.
const SAME_CHANGE: i32 = 6;

#[derive(Clone, Debug, PartialEq)]
pub struct StockDay {
    pub day: Day,
    pub ticker: Arc<str>,
    pub close: f64,
    /// Adjusted price over traded price.
    pub(crate) scale: f64,
}

impl StockDay {
    /// `scale`: adjusted price over traded price.
    pub fn new(day: Day, ticker: &str, close: f64, scale: f64) -> StockDay {
        StockDay { day, ticker: ticker.into(), close, scale }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Change {
    /// Dollars for each share there was before.
    Dividend(f64),
    /// Shares that one share became.
    Split(f64),
    NewTicker,
}

/// Before the first trade of this day.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Changed {
    pub day: Day,
    pub what: Change,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Stock {
    /// Days with trades, in order.
    pub days: Vec<StockDay>,
    /// In the order they take effect.
    pub changes: Vec<Changed>,
    pub ended: Option<End>,
}

/// A stock trades no more.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct End {
    /// Paid on the first trading day from here on.
    pub known: Day,
    pub a_share: f64,
}

impl Stock {
    /// Index of the first day at or after `day`.
    pub fn from(&self, day: Day) -> usize {
        self.days.partition_point(|d| d.day < day)
    }
}

pub struct HistoryFiles {
    /// `.../stocks.parquet`
    pub daily: PathBuf,
    /// New tickers that the history does not show: columns `sid`, `day`.
    pub tickers: Option<PathBuf>,
}

impl HistoryFiles {
    fn beside(&self, part: &str) -> PathBuf {
        let stem = self.daily.file_stem().unwrap_or_default().to_string_lossy();
        self.daily.with_file_name(format!("{stem}_{part}.parquet"))
    }
}

/// The stocks `sids`, days before `until` only: what became known later is not read, an ending neither.
pub fn load(files: &HistoryFiles, sids: &BTreeSet<String>, until: Day) -> Res<BTreeMap<String, Stock>> {
    let mut out = read_days(&files.daily, sids, until)?;
    if let Some(s) = sids.iter().find(|s| !out.contains_key(*s)) {
        return Err(format!("{}: no day of {s} before {until}", files.daily.display()));
    }
    let mut events = read_events(&files.beside("events"), sids, until)?;
    let ends = read_ends(&files.beside("listings"), sids, until)?;
    let mut tickers = match &files.tickers {
        Some(p) => read_tickers(p, sids, until)?,
        None => BTreeMap::new(),
    };
    for (sid, s) in &mut out {
        s.changes = changes(&s.days, &events.remove(sid).unwrap_or_default(), &tickers.remove(sid).unwrap_or_default()).map_err(|e| format!("{sid}: {e}"))?;
        // known on the trading day after its last one
        s.ended = s.days.last().and_then(|d| Some(End { known: Day(d.day.0 + 1), a_share: d.close * (1.0 + ends.get(sid)?) }));
    }
    Ok(out)
}

/// Tickers without a history of their own, such as funds: traded on all `days` under one name, with the dividends and splits that Alpaca announced
/// (`<folder>/<YEAR>.parquet`). Not for stocks: that list has wrong and missing splits, which only the history corrects.
pub fn announced(folder: &Path, tickers: &[String], days: &[Day]) -> Res<Vec<(String, Stock)>> {
    let one = |t: &String| {
        let name: Arc<str> = t.as_str().into();
        (t.clone(), Stock { days: days.iter().map(|&day| StockDay { day, ticker: name.clone(), close: f64::NAN, scale: 1.0 }).collect(), ..Stock::default() })
    };
    let mut out: Vec<(String, Stock)> = tickers.iter().map(one).collect();
    let (Some(first), Some(last)) = (days.first(), days.last()) else { return Ok(out) };
    let (last_year, month, _) = last.ymd();
    // the files go by the day of payment: a dividend of December is often in the next year's, which may be missing before December
    for year in first.ymd().0..=last_year + 1 {
        let path = folder.join(format!("{year}.parquet"));
        let Some((reader, _)) = open_reader(&path, &["type", "symbol", "ex_date", "rate", "new_rate", "old_rate"], 65_536)? else {
            if year > last_year && month < 12 {
                continue;
            }
            return Err(format!("{}: not there", path.display()));
        };
        for b in reader {
            let b = b.map_err(|e| format!("{}: {e}", path.display()))?;
            let [kind, symbol, date] = ["type", "symbol", "ex_date"].map(|c| strs(col(&b, c)));
            let [rate, new, old] = ["rate", "new_rate", "old_rate"].map(|c| f64s(col(&b, c)));
            for i in 0..b.num_rows() {
                let Some((_, s)) = out.iter_mut().find(|x| x.0 == symbol[i]) else { continue };
                let what = match kind[i] {
                    "cash_dividends" => Change::Dividend(rate[i]),
                    "forward_splits" | "reverse_splits" => Change::Split(new[i] / old[i]),
                    k => return Err(format!("{}: {} has {k}, which is not handled", path.display(), symbol[i])),
                };
                let day = Day::parse(date[i]).map_err(|e| format!("{}: {}: {e}", path.display(), symbol[i]))?;
                if (*first..=*last).contains(&day) {
                    s.changes.push(Changed { day, what });
                }
            }
        }
    }
    // a dividend is in dollars for each share there was before a split of the same day
    out.iter_mut().for_each(|(_, s)| s.changes.sort_by_key(|c| (c.day, matches!(c.what, Change::Split(_)))));
    Ok(out)
}

fn read_all(path: &Path, columns: &[&str], mut each: impl FnMut(&arrow_array::RecordBatch) -> Res<()>) -> Res<()> {
    let (reader, _) = open_reader(path, columns, 65_536)?.ok_or_else(|| format!("{}: not there", path.display()))?;
    for b in reader {
        let b = b.map_err(|e| format!("{}: {e}", path.display()))?;
        if let Some(c) = columns.iter().find(|c| col(&b, c).null_count() > 0 && **c != "exit_ret") {
            return Err(format!("{}: {c} has gaps", path.display()));
        }
        each(&b).map_err(|e| format!("{}: {e}", path.display()))?;
    }
    Ok(())
}

fn day_of(ns: i64) -> Day {
    Day(ns.div_euclid(86_400_000_000_000) as i32)
}

fn read_days(path: &Path, sids: &BTreeSet<String>, until: Day) -> Res<BTreeMap<String, Stock>> {
    let mut out: BTreeMap<String, Stock> = BTreeMap::new();
    let mut tickers: BTreeSet<Arc<str>> = BTreeSet::new();
    read_all(path, &["date", "sid", "symbol", "close", "adj_close"], |b| {
        let words = |c| col(b, c).as_any().downcast_ref::<DictionaryArray<Int16Type>>().ok_or_else(|| format!("{c} is not a dictionary"));
        let price = |c| col(b, c).as_any().downcast_ref::<Float32Array>().ok_or_else(|| format!("{c} is not a 4-byte number"));
        let (sid, sym, close, adj) = (words("sid")?, words("symbol")?, price("close")?, price("adj_close")?);
        let (sid_of, sym_of) = (strs(sid.values().as_ref()), strs(sym.values().as_ref()));
        let wanted: Vec<bool> = sid_of.iter().map(|s| sids.contains(*s)).collect();
        for (i, ts) in times_ns(col(b, "date")).into_iter().enumerate() {
            let s = sid.keys().value(i) as usize;
            if !wanted[s] || day_of(ts) >= until {
                continue;
            }
            let name = sym_of[sym.keys().value(i) as usize];
            let ticker = tickers.get(name).cloned().unwrap_or_else(|| {
                let t: Arc<str> = name.into();
                tickers.insert(t.clone());
                t
            });
            let (c, a) = (close.value(i) as f64, adj.value(i) as f64);
            if !(c > 0.0 && a > 0.0) {
                return Err(format!("{name} {}: close {c}, adjusted {a}", day_of(ts)));
            }
            // f32 to its shortest decimal form: 4.39 stands for 4.39, not 4.389999866
            let close = close.value(i).to_string().parse().map_err(|e| format!("{e}"))?;
            out.entry(sid_of[s].to_string()).or_default().days.push(StockDay { day: day_of(ts), ticker, close, scale: a / c });
        }
        Ok(())
    })?;
    for (sid, s) in &mut out {
        s.days.sort_by_key(|d| d.day);
        if let Some(w) = s.days.windows(2).find(|w| w[0].day == w[1].day) {
            return Err(format!("{}: {sid} has two rows on {}", path.display(), w[0].day));
        }
    }
    Ok(out)
}

/// As the history lists it.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Applied {
    Split(f64),
    Cash(f64),
    /// All earlier prices are multiplied by this: a payment given as what its owners got, whatever it was paid in.
    Factor(f64),
}

fn read_events(path: &Path, sids: &BTreeSet<String>, until: Day) -> Res<BTreeMap<String, Vec<(Day, Applied)>>> {
    let mut out: BTreeMap<String, Vec<(Day, Applied)>> = BTreeMap::new();
    read_all(path, &["ex_date", "kind", "value", "sid"], |b| {
        let (sid, kind, value) = (strs(col(b, "sid")), strs(col(b, "kind")), f64s(col(b, "value")));
        for (i, ts) in times_ns(col(b, "ex_date")).into_iter().enumerate() {
            if sids.contains(sid[i]) && day_of(ts) < until {
                let v = value[i];
                let e = match kind[i] {
                    "split" => Applied::Split(v),
                    "cash" => Applied::Cash(v),
                    "factor" => Applied::Factor(v),
                    k => return Err(format!("{}: unknown kind of event {k}", sid[i])),
                };
                out.entry(sid[i].to_string()).or_default().push((day_of(ts), e));
            }
        }
        Ok(())
    })?;
    out.values_mut().for_each(|v| v.sort_by_key(|e| e.0));
    Ok(out)
}

/// The return after the last close of the stocks that ended before `until`.
fn read_ends(path: &Path, sids: &BTreeSet<String>, until: Day) -> Res<BTreeMap<String, f64>> {
    let mut out = BTreeMap::new();
    read_all(path, &["sid", "last_date", "ending", "exit_ret"], |b| {
        let (sid, ending, ret, last) = (strs(col(b, "sid")), strs(col(b, "ending")), f64s(col(b, "exit_ret")), times_ns(col(b, "last_date")));
        for i in (0..b.num_rows()).filter(|&i| sids.contains(sid[i]) && ending[i] != "listed" && day_of(last[i]) < until) {
            if !(ret[i].is_finite() && ret[i] >= -1.0) || col(b, "exit_ret").is_null(i) {
                return Err(format!("{} ended ({}) without a known worth", sid[i], ending[i]));
            }
            out.insert(sid[i].to_string(), ret[i]);
        }
        Ok(())
    })?;
    Ok(out)
}

fn read_tickers(path: &Path, sids: &BTreeSet<String>, until: Day) -> Res<BTreeMap<String, BTreeSet<Day>>> {
    let mut out: BTreeMap<String, BTreeSet<Day>> = BTreeMap::new();
    read_all(path, &["sid", "day"], |b| {
        let sid = strs(col(b, "sid"));
        for (i, ts) in times_ns(col(b, "day")).into_iter().enumerate() {
            if sids.contains(sid[i]) && day_of(ts) < until {
                out.entry(sid[i].to_string()).or_default().insert(day_of(ts));
            }
        }
        Ok(())
    })?;
    Ok(out)
}

/// An event works from the first day with trades at or after its date. One before the first day or after the last touches nobody.
fn changes(days: &[StockDay], events: &[(Day, Applied)], hidden: &BTreeSet<Day>) -> Res<Vec<Changed>> {
    let first_from = |day: Day| days.partition_point(|d| d.day < day);
    let inside = |i: &usize| (1..days.len()).contains(i);
    let mut by_day: BTreeMap<usize, Vec<Applied>> = BTreeMap::new();
    for &(day, e) in events {
        if let Some(i) = Some(first_from(day)).filter(inside) {
            by_day.entry(i).or_default().push(e);
        }
    }
    let shown: Vec<usize> = (1..days.len()).filter(|&i| days[i].ticker != days[i - 1].ticker).collect();
    let near = |i: usize, day: Day| shown.iter().any(|&k| k.abs_diff(i) <= SAME_CHANGE as usize && (days[k].day.0 - day.0).abs() <= SAME_CHANGE);
    let mut named: BTreeSet<usize> = shown.iter().copied().collect();
    named.extend(hidden.iter().map(|&d| (first_from(d), d)).filter(|&(i, d)| inside(&i) && !near(i, d)).map(|(i, _)| i));

    let mut out = Vec::new();
    for i in 1..days.len() {
        let (day, before) = (days[i].day, days[i - 1].close);
        // `rest`: what the old share is still worth after the payments, as a part of its last close
        let (mut rest, mut ratio) = (1.0, 1.0);
        for &e in by_day.get(&i).into_iter().flatten() {
            let part = match e {
                Applied::Split(r) if r > 0.0 => {
                    ratio *= r;
                    1.0
                }
                Applied::Cash(usd) => 1.0 - usd / before,
                Applied::Factor(m) => m,
                Applied::Split(r) => return Err(format!("{day}: a split of {r}")),
            };
            // as the history does: a payment above the whole last close is not believed
            rest *= if part > 0.0 { part } else { 1.0 };
        }
        let scale = days[i - 1].scale / days[i].scale;
        if (scale * ratio / rest - 1.0).abs() > SCALE_NOISE {
            return Err(format!("{day}: its events change the scale by {}, its prices by {scale}", rest / ratio));
        }
        // above 1: a step of the prices that the history took out, and nobody was paid
        if rest < 1.0 {
            out.push(Changed { day, what: Change::Dividend((1.0 - rest) * before) });
        }
        if ratio != 1.0 {
            out.push(Changed { day, what: Change::Split(ratio) });
        } else if named.contains(&i) {
            out.push(Changed { day, what: Change::NewTicker });
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Days 1, 2, ... with (ticker, close, scale).
    fn days(x: &[(&str, f64, f64)]) -> Vec<StockDay> {
        x.iter().enumerate().map(|(i, &(t, close, scale))| StockDay::new(Day(i as i32 + 1), t, close, scale)).collect()
    }
    fn found(d: &[StockDay], events: &[(Day, Applied)], hidden: &[i32]) -> Res<Vec<(i32, Change)>> {
        Ok(changes(d, events, &hidden.iter().map(|&x| Day(x)).collect())?.iter().map(|c| (c.day.0, c.what)).collect())
    }

    #[test]
    fn a_dividend_is_paid_in_dollars_a_share_before_the_split_of_the_same_day() {
        // 10 a share, 1 is paid, then one becomes two at 4.5
        let d = days(&[("A", 10.0, 0.45), ("A", 4.5, 1.0)]);
        let c = found(&d, &[(Day(2), Applied::Split(2.0)), (Day(2), Applied::Cash(1.0))], &[]).unwrap();
        assert!(matches!(c[..], [(2, Change::Dividend(x)), (2, Change::Split(2.0))] if (x - 1.0).abs() < 1e-12), "{c:?}");
    }

    #[test]
    fn an_event_on_a_day_without_trades_works_from_the_next() {
        let mut d = days(&[("A", 1.0, 10.0), ("A", 10.0, 1.0)]);
        d[1].day = Day(5);
        assert_eq!(found(&d, &[(Day(3), Applied::Split(0.1))], &[]).unwrap(), [(5, Change::Split(0.1))]);
        // before the first day, after the last
        assert_eq!(found(&days(&[("A", 1.0, 1.0)]), &[(Day(0), Applied::Split(0.1)), (Day(7), Applied::Split(0.1))], &[]).unwrap(), []);
    }

    #[test]
    fn prices_that_the_events_do_not_explain_are_an_error() {
        let d = days(&[("A", 1.0, 10.0), ("A", 10.0, 1.0)]);
        assert!(found(&d, &[], &[]).is_err() && found(&d, &[(Day(2), Applied::Split(0.2))], &[]).is_err());
        assert!(found(&days(&[("A", 1.0, 1.0), ("A", 1.0, 1.0)]), &[(Day(2), Applied::Cash(0.1))], &[]).is_err());
    }

    #[test]
    fn a_dividend_of_december_is_found_in_the_file_of_the_year_it_was_paid() {
        let dir = std::env::temp_dir().join(format!("tl-announced-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = |year: i32, ex: &str, rate: f64| {
            let one = |x: f64| crate::table::numbers([x].into_iter());
            let word = |x: &str| crate::table::words([x.to_string()].into_iter());
            let cols = vec![("type", word("cash_dividends")), ("symbol", word("F")), ("ex_date", word(ex)), ("rate", one(rate)), ("new_rate", one(f64::NAN)), ("old_rate", one(f64::NAN))];
            crate::table::write(&dir.join(format!("{year}.parquet")), cols).unwrap();
        };
        file(2024, "2024-06-20", 1.0);
        file(2025, "2024-12-20", 2.0);
        let days: Vec<Day> = (Day::civil(2024, 6, 1).0..=Day::civil(2024, 12, 31).0).map(Day).collect();
        let r = announced(&dir, &["F".into()], &days).unwrap();
        let last_year_missing = std::fs::remove_file(dir.join("2025.parquet")).map(|_| announced(&dir, &["F".into()], &days).is_err());
        let to_november = announced(&dir, &["F".into()], &days[..days.len() - 31]).map(|r| r[0].1.changes.len());
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(to_november, Ok(1), "before December nothing is missing");
        assert_eq!(r[0].1.changes, [(6, 1.0), (12, 2.0)].map(|(m, x)| Changed { day: Day::civil(2024, m, 20), what: Change::Dividend(x) }));
        assert!(last_year_missing.unwrap());
    }

    #[test]
    fn a_new_ticker_counts_once() {
        let d = days(&[("A", 1.0, 1.0), ("A", 1.0, 1.0), ("B", 1.0, 1.0), ("B", 1.0, 1.0)]);
        assert_eq!(found(&d, &[], &[2]).unwrap(), [(3, Change::NewTicker)], "the second list has it a day early");
        let same = days(&[("A", 1.0, 1.0), ("A", 1.0, 1.0), ("A", 1.0, 1.0)]);
        assert_eq!(found(&same, &[], &[1, 2, 9]).unwrap(), [(2, Change::NewTicker)], "only the second list has it");
        let split = days(&[("A", 1.0, 10.0), ("B", 10.0, 1.0)]);
        assert_eq!(found(&split, &[(Day(2), Applied::Split(0.1))], &[]).unwrap(), [(2, Change::Split(0.1))]);
    }
}
