//! The trades of all backtests in one shape: `/api/sources` and `/api/explore`.
//!
//! Backtests lie in `derived/trades`, a file each (`<id>.parquet`, and `<id>.json` for its name), and are held in memory: about 40 bytes
//! a trade. A filter gives the
//! statistics, the months, the curve and a page of trades together: they always belong to each other.
use crate::files::{changed, listed, numbers, open, stem, texts, times};
use crate::http::{round, Ask, Fail};
use crate::runs::Run;
use crate::server::Lab;
use crate::times::{midnight, Unix};
use arrow_array::types::Float64Type;
use arrow_array::{cast::AsArray, RecordBatch};
use axum::extract::State;
use axum::Json;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime};
use tl_engine::calendar::Day;

/// From here on the days are kept for tests that are run once: a backtest that holds them is cut, and says so.
const KEPT_BACK: &str = "2026-01-01";
const LOOK: Duration = Duration::from_secs(60);
const CURVE: usize = 400;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Side {
    Long,
    Short,
}

/// One backtest.
#[derive(Clone, Debug, Serialize)]
pub struct Source {
    pub id: String,
    pub title: String,
    pub study: String,
    /// Of a study that is over: left out unless asked for.
    pub old: bool,
    pub note: String,
    pub trades: usize,
    pub first: Option<String>,
    pub last: Option<String>,
}

#[derive(Clone, Copy, Debug)]
struct One {
    symbol: u32,
    /// The name of its bars in the run it comes from; the ticker where there is none.
    sid: u32,
    side: Side,
    how: u16,
    t_in: Unix,
    /// None: still open.
    t_out: Option<Unix>,
    px_in: f32,
    px_out: f32,
    /// Gain as a share of the money put in, at 0, 1 and 2 times the assumed costs.
    gain: [f32; 3],
    /// Dollars gained, where the trade was of a real size; else no number.
    usd: f32,
}

/// The trades of a source.
pub struct Set {
    source: Source,
    words: Vec<String>,
    trades: Vec<One>,
}

#[derive(Default)]
struct Words {
    list: Vec<String>,
    of: HashMap<String, u32>,
}

impl Words {
    fn id(&mut self, w: &str) -> u32 {
        if let Some(&i) = self.of.get(w) {
            return i;
        }
        let i = self.list.len() as u32;
        self.list.push(w.to_string());
        self.of.insert(w.to_string(), i);
        i
    }
}

#[derive(Deserialize)]
struct Label {
    title: String,
    study: String,
    old: bool,
    note: String,
}

fn floats(b: &RecordBatch, name: &str) -> Result<Vec<f32>, String> {
    let c = b.column_by_name(name).and_then(|c| c.as_primitive_opt::<Float64Type>()).ok_or_else(|| format!("no numbers in {name}"))?;
    Ok(c.iter().map(|v| v.map_or(f32::NAN, |v| v as f32)).collect())
}

fn span(trades: &[One]) -> (Option<String>, Option<String>) {
    let day = |t: Option<Unix>| t.map(|t| t.new_york().0.to_string());
    (day(trades.iter().map(|t| t.t_in).min()), day(trades.iter().map(|t| t.t_in).max()))
}

/// A trade as a file tells it.
pub struct Raw {
    pub symbol: String,
    pub sid: Option<String>,
    pub side: Side,
    pub how: String,
    pub t_in: Unix,
    pub t_out: Option<Unix>,
    pub px_in: Option<f64>,
    pub px_out: Option<f64>,
    pub gain: [f32; 3],
    pub usd: Option<f64>,
}

impl Source {
    pub fn backtest(id: String, title: String, study: String, old: bool, note: String) -> Source {
        Source { id, title, study, old, note, trades: 0, first: None, last: None }
    }
}

impl Set {
    /// Trades of the days kept back are left out, and the note says so.
    pub fn new(source: Source, rows: Vec<Raw>) -> Result<Set, String> {
        let last = midnight(Day::parse(KEPT_BACK)?);
        let (all, mut words) = (rows.len(), Words::default());
        let float = |x: Option<f64>| x.map_or(f32::NAN, |x| x as f32);
        let mut trades = Vec::with_capacity(all);
        for r in rows.into_iter().filter(|r| r.t_in < last && r.t_out.is_none_or(|t| t < last)) {
            let how = u16::try_from(words.id(&r.how)).map_err(|_| "too many reasons")?;
            let symbol = words.id(&r.symbol);
            let sid = r.sid.map_or(symbol, |s| words.id(&s));
            trades.push(One { symbol, sid, side: r.side, how, t_in: r.t_in, t_out: r.t_out, px_in: float(r.px_in), px_out: float(r.px_out), gain: r.gain, usd: float(r.usd) });
        }
        let (first, latest) = span(&trades);
        let cut = all - trades.len();
        let note = if cut > 0 { format!("{} {cut} trades from {KEPT_BACK} on are left out.", source.note) } else { source.note };
        Ok(Set { source: Source { note, trades: trades.len(), first, last: latest, ..source }, words: words.list, trades })
    }
}

/// A backtest from its two files.
fn load(file: &Path) -> Result<Set, String> {
    let label = std::fs::read_to_string(file.with_extension("json")).map_err(|e| format!("its label: {e}"))?;
    let label: Label = serde_json::from_str(&label).map_err(|e| format!("its label: {e}"))?;
    let mut rows = Vec::new();
    for b in open(file, &["symbol", "side", "t_in", "t_out", "px_in", "px_out", "r0", "r1", "r2", "how"], None)? {
        let b = b.map_err(|e| e.to_string())?;
        let (symbol, side, how) = (texts(&b, "symbol")?, texts(&b, "side")?, texts(&b, "how")?);
        let (t_in, t_out) = (times(&b, "t_in")?, times(&b, "t_out")?);
        let (px_in, px_out, r0, r1, r2) = (numbers(&b, "px_in")?, numbers(&b, "px_out")?, floats(&b, "r0")?, floats(&b, "r1")?, floats(&b, "r2")?);
        for i in 0..b.num_rows() {
            let side = match side[i].as_deref() {
                Some("long") => Side::Long,
                Some("short") => Side::Short,
                other => return Err(format!("side {other:?}")),
            };
            rows.push(Raw {
                symbol: symbol[i].clone().ok_or("a trade without a stock")?, sid: None, side, how: how[i].clone().unwrap_or_default(), t_in: t_in[i].ok_or("a trade without a time")?,
                t_out: t_out[i], px_in: px_in[i], px_out: px_out[i], gain: [r0[i], r1[i], r2[i]], usd: None,
            });
        }
    }
    Set::new(Source::backtest(stem(file).to_string(), label.title, label.study, label.old, label.note), rows)
}

/// A file, when it was written, and its backtests.
type Held = (PathBuf, SystemTime, Vec<Arc<Set>>);

/// The backtests held.
pub struct Backtests {
    folder: PathBuf,
    /// The engine's runs, and which of them are shown.
    runs: (PathBuf, Vec<Run>, PathBuf),
    held: RwLock<Vec<Held>>,
    looked: Mutex<Option<Instant>>,
}

impl Backtests {
    pub fn open(data: &Path, runs: Vec<Run>) -> Backtests {
        let b = Backtests { folder: data.join("derived/trades"), runs: (data.join("derived/engine_runs"), runs, data.to_path_buf()), held: RwLock::default(), looked: Mutex::new(None) };
        b.sets();
        b
    }

    /// The bars a backtest was run on, where they are its own.
    pub fn bars(&self, source: &str) -> Option<PathBuf> {
        self.runs.1.iter().find_map(|r| r.bars(source)).map(|b| self.runs.2.join(b))
    }

    /// Looks for new and changed files at most once a minute.
    fn sets(&self) -> Vec<Arc<Set>> {
        if let Ok(mut looked) = self.looked.try_lock() {
            if looked.is_none_or(|t| t.elapsed() >= LOOK) {
                let held = self.held.read().map_or_else(|e| e.into_inner().clone(), |h| h.clone());
                let files = listed(&self.folder).into_iter().map(|f| (f, None));
                let runs = self.runs.1.iter().map(|r| (r.file(&self.runs.0), Some(r)));
                let now: Vec<_> = files.chain(runs).filter_map(|(f, r)| changed(&f).map(|t| (f, r, t))).collect();
                let new = now.into_par_iter().filter_map(|(f, run, t)| {
                    if let Some(h) = held.iter().find(|h| h.0 == f && h.1 == t) {
                        return Some(h.clone());
                    }
                    match run.map_or_else(|| load(&f).map(|s| vec![s]), |r| r.load(&f, &self.runs.2)) {
                        Ok(s) => Some((f, t, s.into_iter().map(Arc::new).collect())),
                        Err(e) => {
                            eprintln!("backtest left out: {}: {e}", f.display());
                            None
                        }
                    }
                }).collect();
                if let Ok(mut h) = self.held.write() {
                    *h = new;
                }
                *looked = Some(Instant::now());
            }
        }
        self.held.read().map_or_else(|e| e.into_inner().clone(), |h| h.clone()).into_iter().flat_map(|h| h.2).collect()
    }
}

async fn all(lab: &Arc<Lab>) -> Result<Vec<Arc<Set>>, Fail> {
    let lab = lab.clone();
    tokio::task::spawn_blocking(move || lab.backtests.sets()).await.map_err(|e| Fail::Broken(e.to_string()))
}

pub async fn sources(State(lab): State<Arc<Lab>>) -> Result<Json<Vec<Source>>, Fail> {
    Ok(Json(all(&lab).await?.iter().map(|s| s.source.clone()).collect()))
}

#[derive(Clone, Copy, Debug, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
enum Sort {
    #[default]
    Bought,
    Sold,
    Gain,
    Dollars,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Outcome {
    Won,
    Lost,
    Open,
}

/// The filter of the page.
#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct Asked {
    /// One source; then `old` does not matter.
    source: Option<String>,
    old: Option<u8>,
    symbol: Option<String>,
    side: Option<Side>,
    outcome: Option<Outcome>,
    /// New York days of the purchase, both included.
    from: Option<String>,
    to: Option<String>,
    /// Gain in percent.
    least: Option<f64>,
    most: Option<f64>,
    /// 0, 1 or 2 times the assumed costs.
    cost: Option<usize>,
    #[serde(default)]
    sort: Sort,
    up: Option<u8>,
    offset: Option<usize>,
    limit: Option<usize>,
}

#[derive(Serialize, Debug, PartialEq, Default)]
pub struct Stats {
    /// Closed trades: only these count below.
    trades: usize,
    open: usize,
    won: Option<f64>,
    mean: Option<f64>,
    median: Option<f64>,
    /// The mean without the best 1% of the trades: does it hang on a few?
    without_best: Option<f64>,
    /// Of the monthly means against zero; beyond 2 it is hardly chance.
    t: Option<f64>,
    /// Dollars, of the trades that had a real size.
    usd: Option<f64>,
}

#[derive(Serialize, Debug, PartialEq)]
pub struct Month {
    month: String,
    trades: usize,
    mean: Option<f64>,
}

#[derive(Serialize)]
pub struct Shown {
    source: String,
    symbol: String,
    /// Under this name its bars are asked for, with the source.
    sid: String,
    side: Side,
    t_in: Unix,
    t_out: Option<Unix>,
    px_in: Option<f64>,
    px_out: Option<f64>,
    gain: Option<f64>,
    usd: Option<f64>,
    how: String,
}

#[derive(Serialize)]
pub struct Explored {
    total: usize,
    stats: Stats,
    months: Vec<Month>,
    /// Sum of the gains, by day of sale: each trade with the same money.
    curve: Vec<(Unix, Option<f64>)>,
    trades: Vec<Shown>,
    /// Each source by itself, when none was chosen: together, variants of one idea say nothing.
    sources: Vec<Part>,
}

#[derive(Serialize)]
pub struct Part {
    id: String,
    stats: Stats,
}

/// A trade by its set and its place in it.
type At = (u32, u32);

fn matching(sets: &[Arc<Set>], q: &Asked, cost: usize) -> Result<Vec<At>, String> {
    let from = q.from.as_deref().map(|d| Day::parse(d).map(midnight)).transpose()?;
    let to = q.to.as_deref().map(|d| Day::parse(d).map(|d| midnight(Day(d.0 + 1)))).transpose()?;
    let symbol = q.symbol.as_deref().map(|s| s.trim().to_uppercase()).filter(|s| !s.is_empty());
    let (least, most) = (q.least.map(|x| (x / 100.0) as f32), q.most.map(|x| (x / 100.0) as f32));
    let wanted = |s: &Source| q.source.as_ref().map_or(!s.old || q.old == Some(1), |id| *id == s.id);
    let of = |(i, s): (usize, &Arc<Set>)| -> Vec<At> {
        if !wanted(&s.source) {
            return Vec::new();
        }
        let stock = match &symbol {
            None => None,
            Some(w) => match s.words.iter().position(|x| x == w) {
                Some(p) => Some(p as u32),
                None => return Vec::new(),
            },
        };
        let fits = |t: &One| {
            let g = t.gain[cost];
            stock.is_none_or(|x| x == t.symbol) && q.side.is_none_or(|x| x == t.side) && from.is_none_or(|x| t.t_in >= x) && to.is_none_or(|x| t.t_in < x)
                && least.is_none_or(|x| g >= x) && most.is_none_or(|x| g <= x)
                && match q.outcome {
                    None => true,
                    Some(Outcome::Won) => t.t_out.is_some() && g > 0.0,
                    Some(Outcome::Lost) => t.t_out.is_some() && g <= 0.0,
                    Some(Outcome::Open) => t.t_out.is_none(),
                }
        };
        s.trades.iter().enumerate().filter(|(_, t)| fits(t)).map(|(j, _)| (i as u32, j as u32)).collect()
    };
    Ok(sets.par_iter().enumerate().map(of).collect::<Vec<_>>().concat())
}

fn mean(sum: f64, n: usize) -> Option<f64> {
    if n == 0 { None } else { round(sum / n as f64, 6) }
}

fn months(closed: &[(Unix, f32)]) -> Vec<(String, usize, f64)> {
    let mut by: BTreeMap<i32, (usize, f64)> = BTreeMap::new();
    // the days of a few thousand trades repeat: each is turned into its month once
    let mut known: HashMap<i64, i32> = HashMap::new();
    for (t, g) in closed {
        let month = *known.entry(t.0.div_euclid(3600)).or_insert_with(|| {
            let (y, m, _) = t.new_york().0.ymd();
            y * 12 + m as i32 - 1
        });
        let e = by.entry(month).or_default();
        *e = (e.0 + 1, e.1 + *g as f64);
    }
    by.into_iter().map(|(m, (n, sum))| (format!("{:04}-{:02}", m.div_euclid(12), m.rem_euclid(12) + 1), n, sum / n as f64)).collect()
}

/// `closed`: time of purchase and gain.
fn stats(closed: &[(Unix, f32)], months: &[(String, usize, f64)]) -> Stats {
    let n = closed.len();
    let mut g: Vec<f32> = closed.iter().map(|x| x.1).collect();
    g.par_sort_unstable_by(f32::total_cmp);
    let sum = |v: &[f32]| v.iter().map(|x| *x as f64).sum::<f64>();
    let best = n.div_ceil(100);
    let median = match n {
        0 => None,
        n if n % 2 == 1 => round(g[n / 2] as f64, 6),
        n => round((g[n / 2 - 1] as f64 + g[n / 2] as f64) / 2.0, 6),
    };
    let k = months.len() as f64;
    let t = (months.len() > 2).then(|| {
        let m = months.iter().map(|x| x.2).sum::<f64>() / k;
        let var = months.iter().map(|x| (x.2 - m).powi(2)).sum::<f64>() / (k - 1.0);
        m / (var / k).sqrt()
    });
    Stats {
        trades: n, open: 0, usd: None, median,
        won: mean(g.iter().filter(|x| **x > 0.0).count() as f64, n),
        mean: mean(sum(&g), n),
        without_best: mean(sum(&g[..n - best.min(n)]), n - best.min(n)),
        t: t.and_then(|t| round(t, 2)),
    }
}

/// By day of sale, at most 400 points.
fn curve(mut sold: Vec<(Unix, f32)>) -> Vec<(Unix, Option<f64>)> {
    sold.par_sort_unstable_by_key(|x| x.0);
    let step = sold.len().div_ceil(CURVE).max(1);
    let (mut sum, mut out) = (0.0, Vec::new());
    for (i, (t, g)) in sold.iter().enumerate() {
        sum += *g as f64;
        if (i + 1) % step == 0 || i + 1 == sold.len() {
            // two sales in one second are one point
            if out.last().is_some_and(|(last, _)| last == t) {
                out.pop();
            }
            out.push((*t, round(sum, 4)));
        }
    }
    out
}

/// The statistics of some trades, and their months.
fn judge(sets: &[Arc<Set>], found: &[At], cost: usize) -> (Stats, Vec<(String, usize, f64)>) {
    let all = || found.iter().map(|at| &sets[at.0 as usize].trades[at.1 as usize]);
    let closed: Vec<(Unix, f32)> = all().filter(|t| t.t_out.is_some() && t.gain[cost].is_finite()).map(|t| (t.t_in, t.gain[cost])).collect();
    let by_month = months(&closed);
    let dollars: Vec<f64> = all().filter(|t| t.t_out.is_some() && t.usd.is_finite()).map(|t| t.usd as f64).collect();
    let usd = if dollars.is_empty() { None } else { round(dollars.iter().sum(), 2) };
    (Stats { open: all().filter(|t| t.t_out.is_none()).count(), usd, ..stats(&closed, &by_month) }, by_month)
}

fn explore_in(sets: &[Arc<Set>], q: &Asked) -> Result<Explored, String> {
    let cost = q.cost.unwrap_or(1);
    if cost > 2 {
        return Err("cost is 0, 1 or 2".into());
    }
    let mut found = matching(sets, q, cost)?;
    let one = |at: &At| &sets[at.0 as usize].trades[at.1 as usize];
    let sold = found.iter().map(one).filter(|t| t.gain[cost].is_finite()).filter_map(|t| Some((t.t_out?, t.gain[cost]))).collect();
    let (stats, by_month) = judge(sets, &found, cost);
    let part = |f: &[At]| Part { id: sets[f[0].0 as usize].source.id.clone(), stats: judge(sets, f, cost).0 };
    let parts: Vec<&[At]> = if q.source.is_none() { found.chunk_by(|a, b| a.0 == b.0).collect() } else { Vec::new() };
    let sources = parts.into_par_iter().map(part).collect();
    // what has no value goes last, up or down; equal ones keep one order, so that pages fit together
    let up = q.up == Some(1);
    let key = |a: &At| -> Option<f64> {
        let t = one(a);
        match q.sort {
            Sort::Bought => Some(t.t_in.0 as f64),
            Sort::Sold => t.t_out.map(|t| t.0 as f64),
            Sort::Gain => Some(t.gain[cost] as f64),
            Sort::Dollars => Some(t.usd as f64),
        }.filter(|x| x.is_finite()).map(|x| if up { x } else { -x })
    };
    let mut keyed: Vec<(f64, At)> = found.drain(..).map(|a| (key(&a).unwrap_or(f64::INFINITY), a)).collect();
    keyed.par_sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
    let page = keyed.iter().skip(q.offset.unwrap_or(0)).take(q.limit.unwrap_or(50).min(500));
    let price = |p: f32| p.is_finite().then(|| p.to_string().parse().ok()).flatten(); // the shortest number that is this price
    let trades = page.map(|(_, a)| {
        let (s, t) = (&sets[a.0 as usize], one(a));
        Shown {
            source: s.source.id.clone(), symbol: s.words[t.symbol as usize].clone(), sid: s.words[t.sid as usize].clone(), side: t.side, t_in: t.t_in, t_out: t.t_out,
            px_in: price(t.px_in), px_out: price(t.px_out), gain: round(t.gain[cost] as f64, 5), usd: round(t.usd as f64, 2), how: s.words[t.how as usize].clone(),
        }
    }).collect();
    let months = by_month.into_iter().map(|(month, trades, m)| Month { month, trades, mean: round(m, 6) }).collect();
    Ok(Explored { total: keyed.len(), stats, months, curve: curve(sold), trades, sources })
}

pub async fn explore(State(lab): State<Arc<Lab>>, Ask(q): Ask<Asked>) -> Result<Json<Explored>, Fail> {
    let sets = all(&lab).await?;
    let work = move || explore_in(&sets, &q);
    tokio::task::spawn_blocking(work).await.map_err(|e| Fail::Broken(e.to_string()))?.map(Json).map_err(Fail::Asked)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(id: &str, old: bool, rows: &[(&str, &str, Option<&str>, f32)]) -> Arc<Set> {
        let mut words = Words::default();
        words.id("");
        let trades: Vec<One> = rows.iter().map(|(s, a, b, g)| One {
            symbol: words.id(s), sid: words.id(s), side: Side::Long, how: 0, t_in: Unix::parse(a).unwrap(), t_out: b.map(|b| Unix::parse(b).unwrap()), px_in: 10.1, px_out: 11.0, gain: [g + 0.01, *g, g - 0.01], usd: f32::NAN,
        }).collect();
        let source = Source { id: id.into(), title: id.into(), study: String::new(), old, note: String::new(), trades: trades.len(), first: None, last: None };
        Arc::new(Set { source, words: words.list, trades })
    }

    fn sets() -> Vec<Arc<Set>> {
        vec![
            set("now", false, &[("AAA", "2025-01-02T15:00:00Z", Some("2025-01-03T15:00:00Z"), 0.10), ("BBB", "2025-02-03T15:00:00Z", Some("2025-02-04T15:00:00Z"), -0.05), ("AAA", "2025-03-03T15:00:00Z", Some("2025-03-04T15:00:00Z"), 0.01)]),
            set("past", true, &[("AAA", "2019-01-02T15:00:00Z", Some("2019-01-03T15:00:00Z"), 0.50)]),
            set("held", false, &[("AAA", "2026-12-28T15:00:00Z", None, 0.30)]),
        ]
    }

    #[test]
    fn an_open_trade_is_listed_but_not_counted_and_old_studies_wait_to_be_asked_for() {
        let e = explore_in(&sets(), &Asked::default()).unwrap();
        assert_eq!((e.total, e.stats.trades, e.stats.open), (4, 3, 1));
        assert_eq!((e.stats.mean, e.stats.median, e.stats.without_best), (Some(0.02), Some(0.01), Some(-0.02)));
        assert_eq!(e.trades.iter().map(|t| t.source.as_str()).collect::<Vec<_>>(), ["held", "now", "now", "now"]);
        assert_eq!(e.trades[0].px_in, Some(10.1));
        assert_eq!(e.curve.last().unwrap().1, Some(0.06));
        assert_eq!(explore_in(&sets(), &Asked { old: Some(1), ..Asked::default() }).unwrap().total, 5);
        assert_eq!(explore_in(&sets(), &Asked { source: Some("past".into()), ..Asked::default() }).unwrap().total, 1);
    }

    #[test]
    fn filters_and_order() {
        let q = Asked { symbol: Some("aaa ".into()), sort: Sort::Gain, up: Some(1), ..Asked::default() };
        let e = explore_in(&sets(), &q).unwrap();
        assert_eq!(e.trades.iter().map(|t| t.gain).collect::<Vec<_>>(), [Some(0.01), Some(0.1), Some(0.3)]);
        let q = Asked { from: Some("2025-02-03".into()), to: Some("2025-02-03".into()), outcome: Some(Outcome::Lost), cost: Some(2), ..Asked::default() };
        let e = explore_in(&sets(), &q).unwrap();
        assert_eq!((e.total, e.trades[0].gain), (1, Some(-0.06)));
        assert!(explore_in(&sets(), &Asked { cost: Some(3), ..Asked::default() }).is_err());
    }

    /// Sorted by day of sale, what is still open comes last in both directions.
    #[test]
    fn what_has_no_value_comes_last() {
        for up in [0, 1] {
            let e = explore_in(&sets(), &Asked { sort: Sort::Sold, up: Some(up), ..Asked::default() }).unwrap();
            assert_eq!(e.trades.last().unwrap().source, "held");
        }
    }
}
