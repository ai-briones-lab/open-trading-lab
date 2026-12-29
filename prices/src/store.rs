//! The raw daily bars of the whole market, held by column; everything else refers to a bar by its row number.
//!
//! Alpaca fills the gaps of a symbol's history with bars of no volume: they are left out.
use crate::columns::{numbers, scan, texts, Table};
use crate::hand::Stretch;
use crate::{Res, Sid, Ticker};
use arrow_array::cast::AsArray;
use arrow_array::types::TimestampNanosecondType;
use rayon::prelude::*;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use tl_engine::calendar::{Day, NyClock};

/// Row number of a bar.
pub type Row = u32;

#[derive(Default)]
pub struct Bars {
    pub names: Vec<Ticker>,
    pub day: Vec<Day>,
    /// index into `names`
    pub ticker: Vec<u32>,
    pub open: Vec<f64>,
    pub high: Vec<f64>,
    pub low: Vec<f64>,
    pub close: Vec<f64>,
    pub volume: Vec<f64>,
    /// rows of each ticker, in order of the days; not those of as-of stretches
    pub of: BTreeMap<Ticker, std::ops::Range<Row>>,
    /// place of a ticker in the order of the files
    pub order: HashMap<Ticker, usize>,
}

/// One bar as read, before it is stored.
#[derive(Clone, Copy)]
pub struct Bar {
    pub day: Day,
    pub open: f64,
    pub high: f64,
    pub low: f64,
    pub close: f64,
    pub volume: f64,
}

impl Bars {
    pub fn name(&self, r: Row) -> &Ticker {
        &self.names[self.ticker[r as usize] as usize]
    }
    pub fn rows(&self, t: &str) -> std::ops::Range<Row> {
        self.of.get(t).cloned().unwrap_or(0..0)
    }
    fn push(&mut self, name: u32, b: Bar) {
        self.day.push(b.day);
        self.ticker.push(name);
        self.open.push(b.open);
        self.high.push(b.high);
        self.low.push(b.low);
        self.close.push(b.close);
        self.volume.push(b.volume);
    }
    fn reserve(&mut self, n: usize) {
        self.day.reserve_exact(n);
        self.ticker.reserve_exact(n);
        for x in [&mut self.open, &mut self.high, &mut self.low, &mut self.close, &mut self.volume] {
            x.reserve_exact(n);
        }
    }
    /// Adds a ticker's bars; they must be in order, one a day.
    pub fn add(&mut self, t: &Ticker, bars: &[Bar]) -> Res<()> {
        if let Some(w) = bars.windows(2).find(|w| w[0].day >= w[1].day) {
            return Err(format!("{t}: two bars of {}, or out of order", w[1].day));
        }
        let from = self.day.len() as Row;
        self.names.push(t.clone());
        let name = self.names.len() as u32 - 1;
        bars.iter().for_each(|b| self.push(name, *b));
        self.order.insert(t.clone(), self.order.len());
        match self.of.insert(t.clone(), from..self.day.len() as Row) {
            None => Ok(()),
            Some(_) => Err(format!("{t} is in two sets of files")),
        }
    }
    /// First row of `t` on or after a day.
    pub fn from(&self, t: &str, day: Day) -> Option<Row> {
        let r = self.rows(t);
        let i = r.start + self.day[r.start as usize..r.end as usize].partition_point(|d| *d < day) as Row;
        (i < r.end).then_some(i)
    }
    /// Every day on which anything traded.
    pub fn sessions(&self) -> Vec<Day> {
        let mut seen = HashSet::new();
        let mut out: Vec<Day> = self.day.iter().filter(|d| seen.insert(**d)).copied().collect();
        out.sort();
        out
    }
}

/// `universe.txt` and `universe-extNN.txt`: the tickers asked for, one a line, `#` starts a comment.
fn asked(folder: &Path) -> Res<HashSet<String>> {
    let mut out = HashSet::new();
    for f in list(folder)? {
        let n = f.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if n.starts_with("universe") && n.ends_with(".txt") {
            let text = std::fs::read_to_string(&f).map_err(|x| format!("{}: {x}", f.display()))?;
            out.extend(text.lines().map(|l| l.split('#').next().unwrap_or("").trim().to_string()).filter(|l| !l.is_empty()));
        }
    }
    Ok(out)
}

fn list(folder: &Path) -> Res<Vec<PathBuf>> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(folder).map_err(|x| format!("{}: {x}", folder.display()))?.filter_map(|x| Some(x.ok()?.path())).collect();
    v.sort();
    Ok(v)
}

/// The files of each batch of tickers over the years, by name (`part-0007.parquet`).
pub(crate) fn batches(folder: &Path) -> Res<BTreeMap<String, Vec<PathBuf>>> {
    let mut out: BTreeMap<String, Vec<PathBuf>> = BTreeMap::new();
    for year in list(folder)?.into_iter().filter(|f| f.is_dir()) {
        for f in list(&year)? {
            let n = f.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            if n.ends_with(".parquet") && !n.starts_with('.') {
                out.entry(n).or_default().push(f);
            }
        }
    }
    Ok(out)
}

/// The traded bars of one batch of tickers, all years.
pub(crate) fn read_batch(files: &[PathBuf]) -> Res<BTreeMap<Ticker, Vec<Bar>>> {
    let mut out: BTreeMap<Ticker, Vec<Bar>> = BTreeMap::new();
    let mut clock = NyClock::default();
    for f in files {
        scan(f, &["symbol", "timestamp", "open", "high", "low", "close", "volume"], |b| {
            let col = |n: &str| b.column_by_name(n).ok_or_else(|| format!("no column {n}"));
            let names = texts(col("symbol")?)?;
            let ts = col("timestamp")?.as_primitive_opt::<TimestampNanosecondType>().ok_or("timestamp is not in nanoseconds")?;
            let x: Vec<_> = ["open", "high", "low", "close", "volume"].iter().map(|n| numbers(col(n)?)).collect::<Res<_>>()?;
            let mut last: Option<(Ticker, Vec<Bar>)> = None;
            for i in 0..names.len() {
                if x[4][i].is_none_or(|v| v <= 0.0) {
                    continue;
                }
                let n = names[i].as_ref().ok_or("a bar without a symbol")?;
                let v = |k: usize| x[k][i].ok_or_else(|| format!("{n}: a bar without a price"));
                let bar = Bar { day: clock.split(ts.value(i)).0, open: v(0)?, high: v(1)?, low: v(2)?, close: v(3)?, volume: v(4)? };
                match &mut last {
                    Some((t, bars)) if t == n => bars.push(bar),
                    _ => {
                        if let Some((t, bars)) = last.replace((n.clone(), vec![bar])) {
                            out.entry(t).or_default().extend(bars);
                        }
                    }
                }
            }
            if let Some((t, bars)) = last {
                out.entry(t).or_default().extend(bars);
            }
            Ok(())
        })?;
    }
    Ok(out)
}

/// The bars of `root`, then of `more` for the tickers that `root` was never asked for. `only`: these tickers (tests, samples).
pub fn load(root: &Path, more: &[PathBuf], only: Option<&HashSet<Ticker>>) -> Res<Bars> {
    let own = asked(root)?;
    let mut out = Bars::default();
    for (k, folder) in std::iter::once(root).chain(more.iter().map(PathBuf::as_path)).enumerate() {
        let groups: Vec<Vec<PathBuf>> = batches(folder)?.into_values().collect();
        if only.is_none() {
            out.reserve(groups.par_iter().flatten().map(|f| rows_of(f)).sum::<Res<usize>>()?);
        }
        for some in groups.chunks(rayon::current_num_threads().max(1)) {
            let read: Vec<_> = some.par_iter().map(|g| read_batch(g)).collect::<Res<_>>()?;
            for (t, bars) in read.into_iter().flatten() {
                if (k == 0 || !own.contains(&*t)) && only.is_none_or(|o| o.contains(&t)) {
                    out.add(&t, &bars)?;
                }
            }
        }
    }
    Ok(out)
}

fn rows_of(file: &Path) -> Res<usize> {
    let e = |x: String| format!("{}: {x}", file.display());
    let f = std::fs::File::open(file).map_err(|x| e(x.to_string()))?;
    let b = parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder::try_new(f).map_err(|x| e(x.to_string()))?;
    Ok(b.metadata().file_metadata().num_rows() as usize)
}

/// The traded bars of a stretch, from `FOLDER/TICKER_ASOF.parquet`.
pub fn read_stretch(folder: &Path, s: &Stretch) -> Res<Vec<Bar>> {
    let path = folder.join(format!("{}_{}.parquet", s.ticker, s.asof));
    let t = Table::read(&path, &["t", "o", "h", "l", "c", "v"])?;
    // a daily bar is stamped with midnight in New York: 04:00 or 05:00 UTC of the same date
    let day = |x: Option<std::sync::Arc<str>>| match x.as_deref().and_then(|x| x.split_once('T')) {
        Some((d, "04:00:00Z" | "05:00:00Z")) => Day::parse(d),
        _ => Err(format!("{}: not midnight in New York: {x:?}", path.display())),
    };
    let times: Vec<Day> = t.text("t")?.into_iter().map(day).collect::<Res<_>>()?;
    let x: Vec<_> = ["o", "h", "l", "c", "v"].iter().map(|c| t.number(c)).collect::<Res<_>>()?;
    let mut out = Vec::new();
    for (i, day) in times.into_iter().enumerate() {
        let v = |k: usize| x[k][i].ok_or_else(|| format!("{}: row {i} has a gap", path.display()));
        if day >= s.first && day <= s.last && x[4][i].is_some_and(|v| v > 0.0) {
            out.push(Bar { day, open: v(0)?, high: v(1)?, low: v(2)?, close: v(3)?, volume: v(4)? });
        }
    }
    out.sort_by_key(|b| b.day);
    Ok(out)
}

/// Adds the as-of bars of each listing under the name they are filed under. Returns their rows.
pub fn add_stretches(bars: &mut Bars, read: &[(Stretch, Vec<Bar>)]) -> Vec<(Sid, Row)> {
    let mut out = Vec::new();
    for (s, x) in read {
        bars.names.push(s.filed.clone().unwrap_or_else(|| s.ticker.clone()));
        let name = bars.names.len() as u32 - 1;
        for b in x {
            out.push((s.sid.clone(), bars.day.len() as Row));
            bars.push(name, *b);
        }
    }
    out
}
