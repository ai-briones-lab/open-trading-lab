//! Replay of held days from files: `<data>/ticks/full/{trades,quotes}/<SYM>/<date>.parquet` for the names of a day,
//! halts from `<data>/external/halts/nyse_history.parquet`, names and `t_active` from
//! `<data>/events/ticks_full_list.parquet`.
//!
//! The feed merges all files of a day in the order of `Event::key`; rows of equal key keep their order in the file.
//! Files are read in batches, never whole. A file whose times go backwards stops the run with its path.
//! Days from 2026-01-01 on are the holdout and are refused.
use crate::feed::{classify, quote_size_unit, Feed};
use crate::types::*;
use arrow_array::{Array, Float64Array, Int64Array, LargeStringArray, RecordBatch, StringArray};
use arrow_array::{TimestampMicrosecondArray, TimestampNanosecondArray};
use parquet::arrow::arrow_reader::{ParquetRecordBatchReader, ParquetRecordBatchReaderBuilder};
use parquet::arrow::ProjectionMask;
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::fs::File;
use std::path::{Path, PathBuf};

/// The halts file gives times cut to the second. An event stamped with the start of its second would be known up to a
/// second before it happened, so halts and resumes take effect at the end of it.
const HALT_STAMP: Ts = SEC;

/// First day of the holdout: never read.
pub const HOLDOUT_FROM: &str = "2026-01-01";
const BATCH_ROWS: usize = 8192;

pub type Res<T> = Result<T, String>;

pub(crate) fn refuse_holdout(date: &str) -> Res<()> {
    if date >= HOLDOUT_FROM {
        return Err(format!("{date} is in the holdout (from {HOLDOUT_FROM}): never replayed"));
    }
    Ok(())
}

// ---- calendar: New York time without a time zone library

/// Days since 1970-01-01 of a civil date (proleptic Gregorian).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn parse_date(date: &str) -> Res<(i64, i64, i64)> {
    let p: Vec<i64> = date.split('-').filter_map(|x| x.parse().ok()).collect();
    match p[..] {
        [y, m, d] if date.len() == 10 => Ok((y, m, d)),
        _ => Err(format!("not a date YYYY-MM-DD: {date:?}")),
    }
}

/// Day of month of the `n`-th Sunday (1-based) of a month.
fn nth_sunday(y: i64, m: i64, n: i64) -> i64 {
    let first = days_from_civil(y, m, 1);
    let weekday = (first + 4).rem_euclid(7); // 1970-01-01 was a Thursday; 0 = Sunday
    1 + (7 - weekday) % 7 + 7 * (n - 1)
}

/// Hours New York is behind UTC on that date at 04:00 to 20:00 local (rules since 2007: daylight saving from the
/// second Sunday of March to the first Sunday of November; markets are closed on both Sundays).
pub fn ny_offset_hours(date: &str) -> Res<i64> {
    let (y, m, d) = parse_date(date)?;
    let after_start = (m, d) >= (3, nth_sunday(y, 3, 2));
    let before_end = (m, d) < (11, nth_sunday(y, 11, 1));
    Ok(if after_start && before_end { 4 } else { 5 })
}

/// UTC nanoseconds of `minute` minutes after midnight New York on `date`.
pub fn ny_minute(date: &str, minute: i64) -> Res<Ts> {
    let (y, m, d) = parse_date(date)?;
    let midnight_utc = days_from_civil(y, m, d) * 86_400 * SEC;
    Ok(midnight_utc + minute * 60 * SEC + ny_offset_hours(date)? * 3600 * SEC)
}

/// The replayed window of a day: 04:00 to 20:00 New York.
pub fn day_window(date: &str) -> Res<(Ts, Ts)> {
    Ok((ny_minute(date, 4 * 60)?, ny_minute(date, 20 * 60)?))
}

// ---- reading parquet columns

pub(crate) fn col<'a>(b: &'a RecordBatch, name: &str) -> &'a dyn Array {
    b.column_by_name(name).unwrap_or_else(|| panic!("column {name} missing")).as_ref()
}

/// Time column in ns, whatever the unit stored.
pub(crate) fn times_ns(a: &dyn Array) -> Vec<Ts> {
    if let Some(x) = a.as_any().downcast_ref::<TimestampNanosecondArray>() {
        x.values().to_vec()
    } else if let Some(x) = a.as_any().downcast_ref::<TimestampMicrosecondArray>() {
        x.values().iter().map(|v| v * 1000).collect()
    } else {
        panic!("time column of type {:?}", a.data_type())
    }
}

pub(crate) fn f64s(a: &dyn Array) -> &[f64] {
    a.as_any().downcast_ref::<Float64Array>().expect("float column").values()
}

pub(crate) fn i64s(a: &dyn Array) -> &[i64] {
    a.as_any().downcast_ref::<Int64Array>().expect("int column").values()
}

/// Strings of a column, `""` for null.
pub(crate) fn strs(a: &dyn Array) -> Vec<&str> {
    if let Some(x) = a.as_any().downcast_ref::<LargeStringArray>() {
        (0..x.len()).map(|i| if x.is_null(i) { "" } else { x.value(i) }).collect()
    } else if let Some(x) = a.as_any().downcast_ref::<StringArray>() {
        (0..x.len()).map(|i| if x.is_null(i) { "" } else { x.value(i) }).collect()
    } else {
        panic!("string column of type {:?}", a.data_type())
    }
}

pub(crate) fn open_reader(path: &Path, columns: &[&str], batch: usize) -> Res<Option<(ParquetRecordBatchReader, usize)>> {
    let f = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    let b = ParquetRecordBatchReaderBuilder::try_new(f).map_err(|e| format!("{}: {e}", path.display()))?;
    let rows = b.metadata().file_metadata().num_rows() as usize;
    let schema = b.parquet_schema();
    let mut idx = Vec::new();
    for c in columns {
        let i = (0..schema.num_columns())
            .find(|&i| schema.column(i).name() == *c)
            .ok_or_else(|| format!("{}: no column {c}", path.display()))?;
        idx.push(i);
    }
    let mask = ProjectionMask::leaves(schema, idx);
    let r = b.with_projection(mask).with_batch_size(batch).build().map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(Some((r, rows)))
}

// ---- one file as a stream of events

enum Kind {
    Quotes { unit: u32 },
    Trades,
}

/// Rows of one file, a batch at a time, from the first row at or after `start` to the last before `end`.
struct Stream {
    path: PathBuf,
    sym: SymId,
    kind: Kind,
    reader: ParquetRecordBatchReader,
    rows: Vec<Event>,
    pos: usize,
    last_ts: Ts,
    start: Ts,
    end: Ts,
    done: bool,
    /// Rows outside the window, and prints with a zero price or size (made `Special`).
    before_start: u64,
    bad_prints: u64,
    class_cache: HashMap<String, TradeClass>,
}

impl Stream {
    /// The next event of the file, if any before `end`.
    fn peek(&mut self) -> Option<&Event> {
        while self.pos == self.rows.len() && !self.done {
            self.load();
        }
        self.rows.get(self.pos)
    }

    fn load(&mut self) {
        self.rows.clear();
        self.pos = 0;
        let Some(b) = self.reader.next() else {
            self.done = true;
            return;
        };
        let b = b.unwrap_or_else(|e| panic!("{}: {e}", self.path.display()));
        let ts = times_ns(col(&b, "t"));
        for (i, &t) in ts.iter().enumerate() {
            assert!(t >= self.last_ts, "{}: time goes backwards at row batch offset {i}: {t} after {}", self.path.display(), self.last_ts);
            self.last_ts = t;
            if t >= self.end {
                self.done = true;
                break;
            }
            if t < self.start {
                self.before_start += 1;
            }
        }
        let first = ts.partition_point(|&t| t < self.start);
        let last = ts.partition_point(|&t| t < self.end);
        if first >= last {
            return;
        }
        let sym = self.sym;
        match self.kind {
            Kind::Quotes { unit } => {
                let (bp, ap) = (f64s(col(&b, "bp")), f64s(col(&b, "ap")));
                let (bs, az) = (i64s(col(&b, "bs")), i64s(col(&b, "as")));
                let size = |s: i64| (s.max(0) as u64 * unit as u64).min(u32::MAX as u64) as u32;
                for i in first..last {
                    self.rows.push(Event::Quote(Quote {
                        ts: ts[i],
                        sym,
                        bid: bp[i],
                        ask: ap[i],
                        bid_size: size(bs[i]),
                        ask_size: size(az[i]),
                    }));
                }
            }
            Kind::Trades => {
                let (p, s) = (f64s(col(&b, "p")), i64s(col(&b, "s")));
                let (c, x) = (strs(col(&b, "c")), strs(col(&b, "x")));
                for i in first..last {
                    let mut class = match self.class_cache.get(c[i]) {
                        Some(k) => *k,
                        None => {
                            let k = classify(c[i]);
                            self.class_cache.insert(c[i].to_string(), k);
                            k
                        }
                    };
                    if p[i] <= 0.0 || s[i] <= 0 {
                        self.bad_prints += 1;
                        if class == TradeClass::Regular {
                            class = TradeClass::Special;
                        }
                    }
                    self.rows.push(Event::Trade(Trade {
                        ts: ts[i],
                        sym,
                        price: p[i],
                        size: s[i].clamp(0, u32::MAX as i64) as u32,
                        off_exchange: x[i] == "D",
                        class,
                    }));
                }
            }
        }
    }
}

// ---- names and halts

/// The names of each held day, sorted by symbol, from the list. Holdout days are refused.
pub fn load_days(data: &Path) -> Res<Vec<(String, Vec<Name>)>> {
    let path = data.join("events/ticks_full_list.parquet");
    let (r, _) = open_reader(&path, &["symbol", "date", "t_active"], 1 << 16)?.ok_or(format!("{} missing", path.display()))?;
    let mut by_day: std::collections::BTreeMap<String, Vec<Name>> = Default::default();
    for b in r {
        let b = b.map_err(|e| e.to_string())?;
        let sym = strs(col(&b, "symbol"));
        let date = times_ns(col(&b, "date"));
        let t_active = i64s(col(&b, "t_active"));
        for i in 0..b.num_rows() {
            let d = civil_from_ns(date[i]);
            refuse_holdout(&d)?;
            let name = Name { symbol: sym[i].to_string(), t_active: ny_minute(&d, t_active[i])? };
            by_day.entry(d).or_default().push(name);
        }
    }
    let mut out: Vec<(String, Vec<Name>)> = by_day.into_iter().collect();
    for (d, names) in &mut out {
        names.sort_by(|a, b| a.symbol.cmp(&b.symbol));
        for w in names.windows(2) {
            if w[0].symbol == w[1].symbol {
                return Err(format!("{d}: {} listed twice", w[0].symbol));
            }
        }
    }
    Ok(out)
}

/// `YYYY-MM-DD` of a UTC timestamp (the list stores dates as midnight).
pub(crate) fn civil_from_ns(ns: Ts) -> String {
    let z = ns.div_euclid(86_400 * SEC) + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + (m <= 2) as i64;
    format!("{y:04}-{m:02}-{d:02}")
}

/// Halts of all names: (symbol, halt, resume if known), times as they take effect (`HALT_STAMP`).
pub struct Halts(HashMap<String, Vec<(Ts, Option<Ts>)>>);

impl Halts {
    /// No halts at all: a run that ignores them, for comparison.
    pub fn none() -> Halts {
        Halts(HashMap::new())
    }

    pub fn load(data: &Path) -> Res<Halts> {
        let path = data.join("external/halts/nyse_history.parquet");
        let (r, _) = open_reader(&path, &["symbol", "halt_ts", "resume_trade_ts"], 1 << 16)?
            .ok_or(format!("{} missing", path.display()))?;
        let mut m: HashMap<String, Vec<(Ts, Option<Ts>)>> = HashMap::new();
        for b in r {
            let b = b.map_err(|e| e.to_string())?;
            let sym = strs(col(&b, "symbol"));
            let halt = times_ns(col(&b, "halt_ts"));
            let resume_col = col(&b, "resume_trade_ts");
            let resume = times_ns(resume_col);
            for i in 0..b.num_rows() {
                let res = if resume_col.is_null(i) { None } else { Some(resume[i]) };
                m.entry(sym[i].to_string()).or_default().push((halt[i] + HALT_STAMP, res.map(|r| r + HALT_STAMP)));
            }
        }
        Ok(Halts(m))
    }

    /// Halt intervals of a name within [start, end), merged where they overlap or touch. A halt without a resume
    /// lasts to the end of the window of its own day.
    pub fn intervals(&self, symbol: &str, start: Ts, end: Ts) -> Res<Vec<(Ts, Ts)>> {
        let mut v: Vec<(Ts, Ts)> = Vec::new();
        for &(h, r) in self.0.get(symbol).map(|v| v.as_slice()).unwrap_or(&[]) {
            let stop = match r {
                Some(r) => r,
                None => day_window(&civil_from_ns(h - 4 * 3600 * SEC))?.1, // New York date of the halt
            };
            let (a, b) = (h.max(start), stop.min(end));
            if a < b {
                v.push((a, b));
            }
        }
        v.sort();
        let mut merged: Vec<(Ts, Ts)> = Vec::new();
        for (a, b) in v {
            match merged.last_mut() {
                Some(last) if a <= last.1 => last.1 = last.1.max(b),
                _ => merged.push((a, b)),
            }
        }
        Ok(merged)
    }
}

// ---- the day

/// What the feed met on a day, beyond the events themselves.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DayIssues {
    /// Files that do not exist, as `trades/SYM` or `quotes/SYM`.
    pub missing: Vec<String>,
    /// Files without rows.
    pub empty: Vec<String>,
    /// Rows stamped before 04:00 New York (none are expected after 20:00 being cut; those are not read).
    pub before_start: u64,
    /// Prints with a zero or negative price or size, passed on as `Special`.
    pub bad_prints: u64,
    /// Halt intervals of the day's names within the window, and names with at least one.
    pub halts: u64,
    pub halted_names: u64,
}

pub struct DayFeed {
    streams: Vec<Stream>,
    halts: Vec<Event>,
    next_halt: usize,
    heap: BinaryHeap<Reverse<((Ts, u8, SymId), usize)>>,
    issues: DayIssues,
}

impl DayFeed {
    /// All files of `names` on `date` between `start` and `end`. `names` must be sorted by symbol.
    pub fn open(data: &Path, date: &str, names: &[Name], halts: Option<&Halts>, start: Ts, end: Ts) -> Res<DayFeed> {
        DayFeed::open_in(&data.join("ticks/full"), date, names, halts, start, end)
    }

    /// As `open`, with the tick files under `ticks` (`<ticks>/{trades,quotes}/<SYM>/<date>.parquet`).
    pub fn open_in(ticks: &Path, date: &str, names: &[Name], halts: Option<&Halts>, start: Ts, end: Ts) -> Res<DayFeed> {
        refuse_holdout(date)?;
        let mut issues = DayIssues::default();
        let mut streams = Vec::new();
        let mut halt_events = Vec::new();
        let unit = quote_size_unit(date);
        for (sym, n) in names.iter().enumerate() {
            let sym = sym as SymId;
            for (dir, cols, kind) in [
                ("quotes", &["bp", "bs", "ap", "as", "t"][..], Kind::Quotes { unit }),
                ("trades", &["c", "p", "s", "t", "x"][..], Kind::Trades),
            ] {
                let path = ticks.join(format!("{dir}/{}/{date}.parquet", n.symbol));
                match open_reader(&path, cols, BATCH_ROWS)? {
                    None => issues.missing.push(format!("{dir}/{}", n.symbol)),
                    Some((_, 0)) => issues.empty.push(format!("{dir}/{}", n.symbol)),
                    Some((reader, _)) => streams.push(Stream {
                        path,
                        sym,
                        kind,
                        reader,
                        rows: Vec::new(),
                        pos: 0,
                        last_ts: Ts::MIN,
                        start,
                        end,
                        done: false,
                        before_start: 0,
                        bad_prints: 0,
                        class_cache: HashMap::new(),
                    }),
                }
            }
            if let Some(h) = halts {
                let iv = h.intervals(&n.symbol, start, end)?;
                issues.halted_names += !iv.is_empty() as u64;
                for (a, b) in iv {
                    issues.halts += 1;
                    halt_events.push(Event::Halt { ts: a, sym });
                    if b < end {
                        halt_events.push(Event::Resume { ts: b, sym });
                    }
                }
            }
        }
        halt_events.sort_by_key(Event::key);
        let mut f = DayFeed { streams, halts: halt_events, next_halt: 0, heap: BinaryHeap::new(), issues };
        for i in 0..f.streams.len() {
            f.push(i);
        }
        f.push(f.streams.len());
        Ok(f)
    }

    /// Puts source `i` (a stream, or the halts as the last) in the heap under the key of its next event.
    fn push(&mut self, i: usize) {
        let key = if i == self.streams.len() {
            self.halts.get(self.next_halt).map(Event::key)
        } else {
            self.streams[i].peek().map(Event::key)
        };
        if let Some(k) = key {
            self.heap.push(Reverse((k, i)));
        }
    }

    /// Counts so far; complete once the feed has run dry.
    pub fn issues(&self) -> DayIssues {
        let mut d = self.issues.clone();
        d.before_start = self.streams.iter().map(|s| s.before_start).sum();
        d.bad_prints = self.streams.iter().map(|s| s.bad_prints).sum();
        d
    }
}

impl Feed for DayFeed {
    fn next(&mut self) -> Option<Event> {
        let Reverse((_, i)) = self.heap.pop()?;
        let e = if i == self.streams.len() {
            self.next_halt += 1;
            self.halts[self.next_halt - 1]
        } else {
            let s = &mut self.streams[i];
            s.pos += 1;
            s.rows[s.pos - 1]
        };
        self.push(i);
        Some(e)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_york_time() {
        // 2024: daylight saving from 2024-03-10 to 2024-11-03.
        assert_eq!(ny_offset_hours("2024-03-08").unwrap(), 5);
        assert_eq!(ny_offset_hours("2024-03-11").unwrap(), 4);
        assert_eq!(ny_offset_hours("2024-11-01").unwrap(), 4);
        assert_eq!(ny_offset_hours("2024-11-04").unwrap(), 5);
        assert_eq!(ny_offset_hours("2018-03-12").unwrap(), 4);
        assert_eq!(ny_offset_hours("2018-03-09").unwrap(), 5);
        // 2024-07-01 04:00 New York = 08:00 UTC
        assert_eq!(ny_minute("2024-07-01", 240).unwrap(), 1_719_820_800 * SEC);
        assert_eq!(civil_from_ns(1_719_820_800 * SEC), "2024-07-01");
        assert_eq!(civil_from_ns(0), "1970-01-01");
    }

    #[test]
    fn holdout_is_refused() {
        assert!(refuse_holdout("2026-01-02").is_err());
        assert!(refuse_holdout("2025-12-31").is_ok());
        assert!(DayFeed::open(Path::new("/nonexistent"), "2026-03-02", &[], None, 0, 1).is_err());
    }

    #[test]
    fn halts_merge_and_run_to_the_end_of_their_day() {
        let (s, e) = day_window("2024-07-01").unwrap();
        let mut m = HashMap::new();
        m.insert("X".to_string(), vec![(s + 100, Some(s + 200)), (s + 150, Some(s + 300)), (s + 300, Some(s + 400)), (s + 1000, None)]);
        let h = Halts(m);
        assert_eq!(h.intervals("X", s, e).unwrap(), vec![(s + 100, s + 400), (s + 1000, e)]);
        assert!(h.intervals("Y", s, e).unwrap().is_empty());
    }
}
