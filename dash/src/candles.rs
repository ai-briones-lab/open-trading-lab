//! Candles of a stock for the chart: any width, a window at a time, in the shares of one moment.
//!
//! Minute bars lie in a file per stock and month and are read from the end backwards until the window is full. Daily bars lie in
//! files that hold many stocks each, every stock in one piece: at the start it is noted once where each piece lies
//! (`Places`), so that ten years of a stock are eleven short reads. A nightly update changes the current year: only files that
//! changed are read again.
//!
//! Prices are shown in the shares of one moment (`Splits`): of today, or of the day of a trade, so that the price paid stands
//! on the candle it was paid at. Splits come from the listed corporate actions, unchecked: a wrong one shows as a step.
use crate::files::{changed, listed, numbers, open, stem, texts, times, Rows};
use crate::http::round;
use crate::times::Unix;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime};
use tl_engine::calendar::{Day, CLOSE, OPEN};

const PRICES: [&str; 6] = ["timestamp", "open", "high", "low", "close", "volume"];
/// How often a request looks whether files changed.
const LOOK: Duration = Duration::from_secs(60);
/// Every stock there was, with its name: written with the daily history (`history build`).
const STOCKS: &str = "derived/daily/stocks_securities.parquet";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub enum Width {
    #[serde(rename = "1Min")]
    M1,
    #[serde(rename = "5Min")]
    M5,
    #[serde(rename = "15Min")]
    M15,
    #[serde(rename = "1H")]
    H1,
    #[serde(rename = "1D")]
    Day,
    #[serde(rename = "1W")]
    Week,
    #[serde(rename = "1M")]
    Month,
}

impl Width {
    /// The start of the candle a time belongs to. Hours begin at half past, as the session does.
    fn start(self, t: Unix) -> Unix {
        let down = |n: i64| Unix(t.0.div_euclid(n) * n);
        match self {
            Width::M1 => down(60),
            Width::M5 => down(300),
            Width::M15 => down(900),
            Width::H1 => Unix((t.0 - 1800).div_euclid(3600) * 3600 + 1800),
            Width::Day => crate::times::midnight(t.new_york().0),
            Width::Week => {
                let day = t.new_york().0;
                crate::times::midnight(Day(day.0 - (day.0 + 3).rem_euclid(7)))
            }
            Width::Month => {
                let (y, m, _) = t.new_york().0.ymd();
                crate::times::midnight(Day::civil(y, m, 1))
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Candle {
    pub t: Unix,
    pub open: f64,
    pub high: f64,
    pub low: f64,
    pub close: f64,
    pub volume: f64,
}

impl Candle {
    fn add(&mut self, c: &Candle) {
        self.high = self.high.max(c.high);
        self.low = self.low.min(c.low);
        self.close = c.close;
        self.volume += c.volume;
    }
}

/// `v` in order of time.
fn widen(v: &[Candle], width: Width) -> Vec<Candle> {
    let mut out: Vec<Candle> = Vec::new();
    for c in v {
        let t = width.start(c.t);
        match out.last_mut() {
            Some(last) if last.t == t => last.add(c),
            Some(_) | None => out.push(Candle { t, ..*c }),
        }
    }
    out
}

fn read(file: &Path, rows: Option<Rows>) -> Result<Vec<Candle>, String> {
    let mut v = Vec::new();
    for b in open(file, &PRICES, rows)? {
        let b = b.map_err(|e| format!("{}: {e}", file.display()))?;
        let wrong = |e: String| format!("{}: {e}", file.display());
        let t = times(&b, "timestamp").map_err(wrong)?;
        let n: Vec<Vec<Option<f64>>> = PRICES[1..].iter().map(|c| numbers(&b, c)).collect::<Result<_, _>>().map_err(wrong)?;
        for (i, t) in t.iter().enumerate() {
            if let (Some(t), Some(open), Some(high), Some(low), Some(close)) = (*t, n[0][i], n[1][i], n[2][i], n[3][i]) {
                v.push(Candle { t, open, high, low, close, volume: n[4][i].unwrap_or(0.0) });
            }
        }
    }
    v.sort_by_key(|c| c.t);
    v.dedup_by_key(|c| c.t);
    Ok(v)
}

/// Where the daily bars of each stock lie.
#[derive(Default)]
struct Places {
    seen: HashMap<PathBuf, SystemTime>,
    of: HashMap<String, Vec<(Arc<PathBuf>, Rows)>>,
}

/// Which stocks a file holds, each in one piece.
fn pieces(file: &Path) -> Result<Vec<(String, Rows)>, String> {
    let mut out: Vec<(String, Rows)> = Vec::new();
    let mut at = 0;
    for b in open(file, &["symbol"], None)? {
        let b = b.map_err(|e| format!("{}: {e}", file.display()))?;
        for s in texts(&b, "symbol")?.into_iter().flatten() {
            match out.last_mut() {
                Some((last, r)) if *last == s => r.count += 1,
                Some(_) | None => out.push((s, Rows { from: at, count: 1 })),
            }
            at += 1;
        }
    }
    Ok(out)
}

impl Places {
    /// Looks at the folders and reads the files that are new or changed. Returns nothing when none is.
    fn renewed(&self, root: &Path) -> Option<Places> {
        let years = std::fs::read_dir(root).ok()?.filter_map(|e| e.ok()).map(|e| e.path()).filter(|p| p.is_dir());
        let now: HashMap<PathBuf, SystemTime> = years.flat_map(|y| listed(&y)).filter_map(|f| changed(&f).map(|t| (f, t))).collect();
        if now == self.seen {
            return None;
        }
        let new: Vec<&PathBuf> = now.iter().filter(|(f, t)| self.seen.get(*f) != Some(t)).map(|(f, _)| f).collect();
        let read: Vec<_> = new.par_iter().filter_map(|f| match pieces(f) {
            Ok(p) => Some((Arc::new(f.to_path_buf()), p)),
            Err(e) => {
                eprintln!("daily bars left out: {e}");
                None
            }
        }).collect();
        let kept = |f: &PathBuf| now.contains_key(f) && !new.contains(&f);
        let mut of: HashMap<String, Vec<(Arc<PathBuf>, Rows)>> = HashMap::with_capacity(self.of.len());
        for (s, v) in &self.of {
            let v: Vec<_> = v.iter().filter(|(f, _)| kept(f)).cloned().collect();
            if !v.is_empty() {
                of.insert(s.clone(), v);
            }
        }
        for (f, p) in read {
            for (s, r) in p {
                of.entry(s).or_default().push((f.clone(), r));
            }
        }
        Some(Places { seen: now, of })
    }
}

/// One day on which a share became `ratio` shares.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Split {
    pub t: Unix,
    pub ratio: f64,
}

/// What a price of time `t` is multiplied by to be one of the shares of `asof`. `splits` in order of time.
fn factor(splits: &[Split], t: Unix, asof: Unix) -> f64 {
    let between = |a: Unix, b: Unix| splits.iter().filter(|s| a < s.t && s.t <= b).map(|s| s.ratio).product::<f64>();
    if t <= asof { 1.0 / between(t, asof) } else { between(asof, t) }
}

fn read_splits(file: &Path) -> Result<Vec<(String, Split)>, String> {
    let mut out = Vec::new();
    for b in open(file, &["type", "symbol", "ex_date", "old_rate", "new_rate", "rate"], None)? {
        let b = b.map_err(|e| format!("{}: {e}", file.display()))?;
        let (kind, symbol, ex) = (texts(&b, "type")?, texts(&b, "symbol")?, texts(&b, "ex_date")?);
        let rate = |n: &str| numbers(&b, n).unwrap_or_else(|_| vec![None; b.num_rows()]); // a year without such actions lacks the column
        let (old, new, each) = (rate("old_rate"), rate("new_rate"), rate("rate"));
        for i in 0..b.num_rows() {
            let ratio = match kind[i].as_deref() {
                Some("forward_splits" | "reverse_splits") => new[i].zip(old[i]).map(|(n, o)| n / o),
                Some("stock_dividends") => each[i],
                _ => None, // dividends, mergers, names: nothing that changes the number of shares held
            };
            let day = ex[i].as_deref().and_then(|d| Day::parse(d).ok());
            if let (Some(s), Some(day), Some(ratio)) = (&symbol[i], day, ratio.filter(|r| r.is_finite() && *r > 0.0)) {
                out.push((s.clone(), Split { t: crate::times::midnight(day), ratio }));
            }
        }
    }
    Ok(out)
}

type SplitsOf = HashMap<String, Vec<Split>>;

/// Everything the charts read.
pub struct Charts {
    data: PathBuf,
    places: RwLock<Arc<Places>>,
    splits: RwLock<Arc<SplitsOf>>,
    looked: Mutex<Option<Instant>>,
    names: RwLock<Names>,
}

/// The stocks to search, with the time of the file they were read from.
#[derive(Default)]
struct Names {
    of: Option<SystemTime>,
    stocks: Arc<Vec<Stock>>,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Stock {
    pub symbol: String,
    pub name: Option<String>,
    pub first: Option<String>,
    pub last: Option<String>,
}

/// Which candles: the first `n` from a time on, or the last `n` before one (or of all).
#[derive(Clone, Copy, Debug)]
pub enum Window {
    From(Unix),
    Until(Unix),
}

pub struct Asked<'a> {
    pub symbol: &'a str,
    /// The minute bars a backtest was run on, a folder a stock (`TICKER@YEAR` for the earlier owner of a ticker); else the stored ones.
    pub bars: Option<&'a Path>,
    pub width: Width,
    pub window: Window,
    pub n: usize,
    /// Trading before 9:30 and after 16:00 too.
    pub extended: bool,
    pub asof: Unix,
}

/// Columns, not rows: a third of the size.
#[derive(Serialize, Default, Debug, PartialEq)]
pub struct Answer {
    pub t: Vec<Unix>,
    pub o: Vec<Option<f64>>,
    pub h: Vec<Option<f64>>,
    pub l: Vec<Option<f64>>,
    pub c: Vec<Option<f64>>,
    pub v: Vec<Option<f64>>,
    pub splits: Vec<Split>,
    /// Nothing lies further in the direction asked.
    pub end: bool,
}

impl Charts {
    /// Takes a second or two: notes where the daily bars lie.
    pub fn open(data: PathBuf) -> Charts {
        let c = Charts { data, places: RwLock::default(), splits: RwLock::default(), looked: Mutex::new(None), names: RwLock::default() };
        c.look();
        c.stocks();
        c
    }

    /// At most once a minute, and by one request only: the others go on with what is known.
    fn look(&self) {
        let Ok(mut looked) = self.looked.try_lock() else { return };
        if looked.is_some_and(|t| t.elapsed() < LOOK) {
            return;
        }
        let known = self.places();
        if let Some(p) = known.renewed(&self.data.join("bars/1Day/raw")) {
            if let Ok(mut w) = self.places.write() {
                *w = Arc::new(p);
            }
            let mut of: SplitsOf = HashMap::new();
            for f in listed(&self.data.join("corporate_actions")) {
                match read_splits(&f) {
                    Ok(v) => v.into_iter().for_each(|(s, x)| of.entry(s).or_default().push(x)),
                    Err(e) => eprintln!("splits left out: {e}"),
                }
            }
            for v in of.values_mut() {
                v.sort_by_key(|s| s.t);
                v.dedup_by(|a, b| a.t == b.t); // the same split listed under two names of its share class
            }
            if let Ok(mut w) = self.splits.write() {
                *w = Arc::new(of);
            }
        }
        *looked = Some(Instant::now());
    }

    fn places(&self) -> Arc<Places> {
        self.places.read().map_or_else(|e| e.into_inner().clone(), |p| p.clone())
    }

    fn splits(&self, symbol: &str) -> Vec<Split> {
        self.splits.read().map_or_else(|e| e.into_inner().clone(), |p| p.clone()).get(symbol).cloned().unwrap_or_default()
    }

    /// Reads the files of the window. `symbol` has been checked to be one (`market::is_symbol`).
    pub fn candles(&self, a: &Asked) -> Result<Answer, String> {
        self.look();
        let (mut v, end) = match a.width {
            Width::Day | Width::Week | Width::Month if a.bars.is_none() => self.daily(a)?,
            Width::Day | Width::Week | Width::Month | Width::M1 | Width::M5 | Width::M15 | Width::H1 => self.minutes(a)?,
        };
        let splits = self.splits(ticker(a.symbol));
        for c in &mut v {
            let f = factor(&splits, c.t, a.asof);
            (c.open, c.high, c.low, c.close, c.volume) = (c.open * f, c.high * f, c.low * f, c.close * f, c.volume / f);
        }
        let v = widen(&v, a.width);
        let (v, cut) = match a.window {
            Window::From(_) => (&v[..v.len().min(a.n)], v.len() > a.n),
            Window::Until(_) => (&v[v.len().saturating_sub(a.n)..], v.len() > a.n),
        };
        let col = |f: fn(&Candle) -> f64, digits| v.iter().map(|c| round(f(c), digits)).collect();
        Ok(Answer {
            t: v.iter().map(|c| c.t).collect(),
            o: col(|c| c.open, 6), h: col(|c| c.high, 6), l: col(|c| c.low, 6), c: col(|c| c.close, 6), v: col(|c| c.volume, 0),
            splits, end: end && !cut,
        })
    }

    /// All days in the window's direction: at most some 2,800 bars.
    fn daily(&self, a: &Asked) -> Result<(Vec<Candle>, bool), String> {
        let places = self.places();
        let of = places.of.get(a.symbol).map_or(&[][..], Vec::as_slice);
        let mut v: Vec<Candle> = of.par_iter().map(|(f, r)| read(f, Some(*r))).collect::<Result<Vec<_>, _>>()?.concat();
        v.sort_by_key(|c| c.t);
        v.dedup_by_key(|c| c.t);
        v.retain(|c| inside(a.window, a.width, c.t));
        Ok((v, true))
    }

    /// Files are read in the window's direction until it is full. Whole months, so that no candle is cut.
    fn minutes(&self, a: &Asked) -> Result<(Vec<Candle>, bool), String> {
        let mut files = listed(&a.bars.map_or_else(|| self.data.join("bars/1Min/raw"), Path::to_path_buf).join(a.symbol));
        let edge = match a.window {
            Window::From(t) | Window::Until(t) => t.new_york().0,
        };
        let name = |f: &PathBuf| stem(f).get(..7).unwrap_or("").to_string();
        match a.window {
            Window::From(_) => files.retain(|f| name(f) >= edge.month()),
            Window::Until(_) => {
                files.retain(|f| name(f) <= edge.month());
                files.reverse();
            }
        }
        let (mut parts, mut found, mut left) = (Vec::new(), 0, files.len());
        for f in files {
            if found > a.n {
                break;
            }
            let mut v = read(&f, None)?;
            v.retain(|c| inside(a.window, a.width, c.t) && (a.extended || regular(c.t)));
            found += widen(&v, a.width).len();
            parts.push(v);
            left -= 1;
        }
        let mut v = parts.concat();
        v.sort_by_key(|c| c.t);
        v.dedup_by_key(|c| c.t);
        Ok((v, left == 0))
    }

    /// The stocks of the history that is rebuilt every night; read again when its file changed. While it cannot be read, those known before stay.
    fn stocks(&self) -> Arc<Vec<Stock>> {
        let file = self.data.join(STOCKS);
        let (now, known) = (changed(&file), self.names.read().unwrap_or_else(|e| e.into_inner()));
        if now.is_some() && now == known.of {
            return known.stocks.clone();
        }
        let before = known.stocks.clone();
        drop(known);
        match names(&file) {
            Ok(v) => {
                let stocks = Arc::new(v);
                *self.names.write().unwrap_or_else(|e| e.into_inner()) = Names { of: now, stocks: stocks.clone() };
                stocks
            }
            Err(e) => {
                eprintln!("names of stocks not read, {} known before: {e}", before.len());
                before
            }
        }
    }

    /// Tickers that begin with what was typed, the exact one first, then names that contain it.
    pub fn search(&self, typed: &str, n: usize) -> Vec<Stock> {
        let (t, low) = (typed.trim().to_uppercase(), typed.trim().to_lowercase());
        if t.is_empty() {
            return Vec::new();
        }
        let stocks = self.stocks();
        let rank = |s: &Stock| match () {
            () if s.symbol == t => Some(0),
            () if s.symbol.starts_with(&t) => Some(1),
            () if s.name.as_ref().is_some_and(|x| x.to_lowercase().contains(&low)) => Some(2),
            () => None,
        };
        let mut v: Vec<(i32, usize, &Stock)> = stocks.iter().filter_map(|s| Some((rank(s)?, s.symbol.len(), s))).collect();
        v.sort_by(|a, b| (a.0, a.1, &a.2.symbol).cmp(&(b.0, b.1, &b.2.symbol)));
        v.into_iter().take(n).map(|x| x.2.clone()).collect()
    }
}

/// `TICKER@YEAR` is the earlier owner of a ticker.
fn ticker(symbol: &str) -> &str {
    symbol.split('@').next().unwrap_or(symbol)
}

fn inside(w: Window, width: Width, t: Unix) -> bool {
    match w {
        // the candle a page has already is not sent again, nor one cut in two
        Window::From(a) => width.start(t) >= a,
        Window::Until(b) => width.start(t) < b,
    }
}

fn regular(t: Unix) -> bool {
    (OPEN..CLOSE).contains(&t.new_york().1)
}

/// One entry a ticker: the company that had it last.
fn names(file: &Path) -> Result<Vec<Stock>, String> {
    let mut of: HashMap<String, Stock> = HashMap::new();
    for b in open(file, &["symbol", "names", "first_date", "last_date"], None)? {
        let b = b.map_err(|e| e.to_string())?;
        let day = |n: &str| -> Vec<Option<String>> {
            let c = b.column_by_name(n).and_then(|c| arrow_array::cast::as_primitive_array::<arrow_array::types::Date32Type>(c).iter().collect::<Vec<_>>().into());
            c.map_or(vec![None; b.num_rows()], |v| v.into_iter().map(|d| d.map(|d| Day(d).to_string())).collect())
        };
        let (symbol, name, first, last) = (texts(&b, "symbol")?, texts(&b, "names")?, day("first_date"), day("last_date"));
        for (i, s) in symbol.into_iter().enumerate() {
            let Some(s) = s else { continue };
            let x = Stock { symbol: s.clone(), name: name[i].clone(), first: first[i].clone(), last: last[i].clone() };
            let old = of.get(&s).is_some_and(|o| o.last >= x.last);
            if !old {
                of.insert(s, x);
            }
        }
    }
    let mut v: Vec<Stock> = of.into_values().collect();
    v.sort_by(|a, b| a.symbol.cmp(&b.symbol));
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(s: &str) -> Unix {
        Unix::parse(s).unwrap()
    }
    fn c(t: &str, p: [f64; 4], volume: f64) -> Candle {
        Candle { t: at(t), open: p[0], high: p[1], low: p[2], close: p[3], volume }
    }

    #[test]
    fn hours_begin_at_half_past() {
        let v = [c("2026-12-28T14:29:00Z", [1.0; 4], 5.0), c("2026-12-28T14:30:00Z", [2.0, 4.0, 1.5, 3.0], 10.0), c("2026-12-28T15:29:00Z", [3.0, 3.5, 1.0, 2.0], 20.0)];
        let w = widen(&v, Width::H1);
        assert_eq!(w, [c("2026-12-28T13:30:00Z", [1.0; 4], 5.0), c("2026-12-28T14:30:00Z", [2.0, 4.0, 1.0, 2.0], 30.0)]);
    }

    #[test]
    fn a_week_begins_on_monday_in_new_york() {
        for d in ["2026-12-21T05:00:00Z", "2026-12-24T05:00:00Z", "2026-12-27T05:00:00Z"] {
            assert_eq!(Width::Week.start(at(d)), at("2026-12-21T05:00:00Z"));
        }
        assert_eq!(Width::Week.start(at("2026-12-28T05:00:00Z")), at("2026-12-28T05:00:00Z"));
    }

    /// 1 for 10 on the 15th: 0.50 before it is 5.00 in the shares after it, and 6.00 after it is 0.60 in those before.
    #[test]
    fn prices_in_the_shares_of_the_day_of_a_trade_or_of_today() {
        let s = [Split { t: at("2026-06-15T04:00:00Z"), ratio: 0.1 }];
        let (before, after) = (at("2026-06-12T14:00:00Z"), at("2026-06-15T13:30:00Z"));
        assert!((0.5 * factor(&s, before, after) - 5.0).abs() < 1e-9);
        assert!((6.0 * factor(&s, after, before) - 0.6).abs() < 1e-9);
        assert_eq!(factor(&s, after, after), 1.0);
        assert_eq!(factor(&s, before, before), 1.0);
    }

    fn write_stocks(file: &Path, rows: &[(&str, &str, i32)]) {
        use arrow_array::{ArrayRef, Date32Array, RecordBatch, StringArray};
        let days = || Arc::new(Date32Array::from_iter_values(rows.iter().map(|r| r.2))) as ArrayRef;
        let symbols = Arc::new(StringArray::from_iter_values(rows.iter().map(|r| r.0))) as ArrayRef;
        let names = Arc::new(StringArray::from_iter_values(rows.iter().map(|r| r.1))) as ArrayRef;
        let b = RecordBatch::try_from_iter([("symbol", symbols), ("names", names), ("first_date", days()), ("last_date", days())]).unwrap();
        let mut w = parquet::arrow::ArrowWriter::try_new(std::fs::File::create(file).unwrap(), b.schema(), None).unwrap();
        w.write(&b).unwrap();
        w.close().unwrap();
    }

    #[test]
    fn a_stock_that_came_in_the_night_is_found_without_a_restart() {
        let data = std::env::temp_dir().join(format!("tl-dash-names-{}", std::process::id()));
        let (old, file) = (data.join("reference/securities.parquet"), data.join(STOCKS));
        for f in [&old, &file] {
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        }
        write_stocks(&old, &[("OLDX", "Old Table Inc", 20_000)]);
        write_stocks(&file, &[("AAA", "Alpha Inc", 20_000)]);
        let c = Charts::open(data.clone());
        let found = |typed: &str| c.search(typed, 20).into_iter().map(|s| s.symbol).collect::<Vec<_>>();
        assert_eq!((found("alpha"), found("OLDX"), found("NEWX")), (vec!["AAA".to_string()], vec![], vec![]));

        write_stocks(&file, &[("AAA", "Alpha Inc", 20_001), ("NEWX", "New Listing Corp", 20_001)]);
        std::fs::File::options().write(true).open(&file).unwrap().set_modified(SystemTime::now() + Duration::from_secs(5)).unwrap();
        assert_eq!((found("NEWX"), found("listing")), (vec!["NEWX".to_string()], vec!["NEWX".to_string()]));

        std::fs::write(&file, "half written").unwrap();
        assert_eq!(found("NEWX"), ["NEWX"]);
        std::fs::remove_dir_all(&data).unwrap();
    }
}
