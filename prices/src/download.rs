//! Raw bars from Alpaca: a page at a time, merged into the files by year (daily) or by ticker and month of New York (minutes).
use crate::alpaca::{GetError, Host, Source};
use crate::columns::Table;
use crate::files::{About, Store};
use crate::{Res, Ticker};
use arrow_array::{ArrayRef, Float64Array, Int64Array, RecordBatch, StringArray, TimestampNanosecondArray};
use arrow_schema::{DataType, Field, Schema, TimeUnit};
use serde::Deserialize;
use serde_json::json;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tl_engine::calendar::{Day, NyClock};

pub const SECOND: i64 = 1_000_000_000;

/// A UTC time, nanoseconds since 1970.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Utc(pub i64);

impl Utc {
    pub fn now() -> Utc {
        Utc(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos() as i64))
    }
    /// Midnight in New York at the start of a day. On the day of a clock change it still has the hour of the day before.
    pub fn midnight(d: Day) -> Utc {
        Utc(Day(d.0 - 1).at(1440))
    }
    /// `2026-12-28T14:30:00Z`, also with a fraction of a second or `+00:00`.
    pub fn parse(s: &str) -> Res<Utc> {
        let wrong = || format!("not a UTC time: {s:?}");
        let rest = s.strip_suffix('Z').or(s.strip_suffix("+00:00")).ok_or_else(wrong)?;
        let (day, time) = rest.split_once('T').ok_or_else(wrong)?;
        let (time, part) = time.split_once('.').unwrap_or((time, "0"));
        let x: Vec<i64> = time.split(':').map(|x| x.parse().map_err(|_| wrong())).collect::<Res<_>>()?;
        let nanos: i64 = format!("{:0<9}", part.get(..part.len().min(9)).ok_or_else(wrong)?).parse().map_err(|_| wrong())?;
        match x[..] {
            [h @ 0..=23, m @ 0..=59, s @ 0..=59] => Ok(Utc((Day::parse(day)?.0 as i64 * 86_400 + h * 3600 + m * 60 + s) * SECOND + nanos)),
            _ => Err(wrong()),
        }
    }
    /// To the second, as requests want it.
    pub fn text(self) -> String {
        let s = self.0.div_euclid(SECOND);
        let t = s.rem_euclid(86_400);
        format!("{}T{:02}:{:02}:{:02}Z", Day(s.div_euclid(86_400) as i32), t / 3600, t / 60 % 60, t % 60)
    }
    /// To the microsecond, as the files and the state have it.
    pub fn exact(self) -> String {
        format!("{}.{:06}+00:00", self.text().trim_end_matches('Z'), self.0.rem_euclid(SECOND) / 1000)
    }
    pub fn minus(self, seconds: i64) -> Utc {
        Utc(self.0 - seconds * SECOND)
    }
    pub fn new_york(self) -> Day {
        NyClock::default().split(self.0).0
    }
    pub fn date(self) -> Day {
        Day(self.0.div_euclid(86_400 * SECOND) as i32)
    }
}

/// A bar as the source sends it.
#[derive(Clone, Debug, PartialEq)]
pub struct RawBar {
    pub time: Utc,
    pub open: f64,
    pub high: f64,
    pub low: f64,
    pub close: f64,
    pub volume: f64,
    pub trades: i64,
    pub vwap: f64,
}

#[derive(Deserialize)]
struct Sent<'a> {
    t: &'a str,
    o: f64,
    h: f64,
    l: f64,
    c: f64,
    v: f64,
    n: i64,
    vw: f64,
}

#[derive(Deserialize)]
struct Page<'a> {
    #[serde(borrow)]
    bars: Option<HashMap<String, Vec<Sent<'a>>>>,
    next_page_token: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Frame {
    Day,
    Minute,
}

impl Frame {
    fn name(self) -> &'static str {
        match self {
            Frame::Day => "1Day",
            Frame::Minute => "1Min",
        }
    }
}

/// Bars of `[from, to)`.
#[derive(Clone, Copy, Debug)]
pub struct Window {
    pub from: Utc,
    pub to: Utc,
}

type Bars = HashMap<String, Vec<RawBar>>;

/// Runs `each` on every page of bars. A list of tickers that the source refuses is halved until the refused one is left, which is skipped.
pub fn pages(source: &dyn Source, tickers: &[Ticker], frame: Frame, w: Window, each: &mut dyn FnMut(Bars) -> Res<()>) -> Res<()> {
    let (list, from, to) = (tickers.join(","), w.from.text(), w.to.minus(1).text());
    let mut token: Option<String> = None;
    loop {
        let mut q = vec![("symbols", list.as_str()), ("timeframe", frame.name()), ("start", &from), ("end", &to), ("adjustment", "raw"), ("feed", "sip"), ("limit", "10000"), ("sort", "asc")];
        q.extend(token.as_deref().map(|t| ("page_token", t)));
        let text = match source.get(Host::Data, "/v2/stocks/bars", &q) {
            Ok(x) => x,
            Err(GetError::Refused(x)) if token.is_none() => {
                if let [one] = tickers {
                    eprintln!("{one} skipped: {x}");
                    return Ok(());
                }
                let (a, b) = tickers.split_at(tickers.len() / 2);
                pages(source, a, frame, w, each)?;
                return pages(source, b, frame, w, each);
            }
            Err(x) => return Err(x.text()),
        };
        let p: Page = serde_json::from_str(&text).map_err(|x| format!("a page of bars cannot be read: {x}"))?;
        let bar = |b: Sent| Ok(RawBar { time: Utc::parse(b.t)?, open: b.o, high: b.h, low: b.l, close: b.c, volume: b.v, trades: b.n, vwap: b.vw });
        let of = |(s, v): (String, Vec<Sent>)| Ok((s, v.into_iter().map(bar).collect::<Res<Vec<_>>>()?));
        each(p.bars.unwrap_or_default().into_iter().map(of).collect::<Res<_>>()?)?;
        token = p.next_page_token.filter(|t| !t.is_empty());
        if token.is_none() {
            return Ok(());
        }
    }
}

/// Runs `f` on every item with a few threads; the results in the order of the items.
pub fn each<T: Sync, R: Send>(workers: usize, items: &[T], f: impl Fn(&T) -> Res<R> + Sync) -> Vec<Res<R>> {
    let (next, out) = (AtomicUsize::new(0), Mutex::new(Vec::new()));
    std::thread::scope(|s| {
        for _ in 0..workers.min(items.len()) {
            s.spawn(|| {
                while let Some((i, x)) = { let i = next.fetch_add(1, Ordering::Relaxed); items.get(i).map(|x| (i, x)) } {
                    let r = f(x);
                    out.lock().unwrap_or_else(|x| x.into_inner()).push((i, r));
                }
            });
        }
    });
    let mut out = out.into_inner().unwrap_or_else(|x| x.into_inner());
    out.sort_by_key(|x| x.0);
    out.into_iter().map(|x| x.1).collect()
}

fn columns(named: Option<Vec<&str>>, bars: &[&RawBar]) -> Res<RecordBatch> {
    let number = |f: fn(&RawBar) -> f64| Arc::new(Float64Array::from_iter_values(bars.iter().map(|b| f(b)))) as ArrayRef;
    let mut f = vec![Field::new("timestamp", DataType::Timestamp(TimeUnit::Nanosecond, Some("UTC".into())), true)];
    f.extend(["open", "high", "low", "close", "volume"].map(|n| Field::new(n, DataType::Float64, true)));
    f.extend([Field::new("trade_count", DataType::Int64, true), Field::new("vwap", DataType::Float64, true)]);
    let mut c: Vec<ArrayRef> = vec![
        Arc::new(TimestampNanosecondArray::from_iter_values(bars.iter().map(|b| b.time.0)).with_timezone("UTC")), number(|b| b.open), number(|b| b.high), number(|b| b.low),
        number(|b| b.close), number(|b| b.volume), Arc::new(Int64Array::from_iter_values(bars.iter().map(|b| b.trades))), number(|b| b.vwap),
    ];
    if let Some(names) = named {
        f.insert(0, Field::new("symbol", DataType::Utf8, true));
        c.insert(0, Arc::new(StringArray::from_iter_values(names)));
    }
    RecordBatch::try_new(Arc::new(Schema::new(f)), c).map_err(|x| x.to_string())
}

/// The bars of a file, with their tickers in a daily one.
fn read(store: &Store, path: &str) -> Res<Vec<(Ticker, RawBar)>> {
    let Some(p) = store.find(path) else { return Ok(Vec::new()) };
    let t = Table::read_all(&p)?;
    let time = t.time("timestamp")?;
    let names = if t.has("symbol") { t.text("symbol")? } else { vec![Some("".into()); time.len()] };
    let x: Vec<_> = ["open", "high", "low", "close", "volume", "trade_count", "vwap"].iter().map(|c| t.number(c)).collect::<Res<_>>()?;
    let row = |i: usize| {
        let gap = || format!("{path}: row {i} has a gap");
        let v = |k: usize| x[k][i].ok_or_else(gap);
        let b = RawBar { time: Utc(time[i].ok_or_else(gap)?), open: v(0)?, high: v(1)?, low: v(2)?, close: v(3)?, volume: v(4)?, trades: v(5)? as i64, vwap: v(6)? };
        Ok((names[i].clone().ok_or_else(gap)?, b))
    };
    (0..time.len()).map(row).collect()
}

pub fn minute_path(ticker: &str, month: &str) -> String {
    format!("bars/1Min/raw/{ticker}/{month}.parquet")
}

/// First and last instant of a month of New York.
fn month_window(first: Day) -> Window {
    let next = Day(first.0 + 31);
    let (y, m, _) = next.ymd();
    Window { from: Utc::midnight(first), to: Utc::midnight(Day::civil(y, m, 1)) }
}

/// The first days of the months of New York that a window touches.
fn months(w: Window) -> Vec<Day> {
    let (y, m, _) = w.from.new_york().ymd();
    let mut out = vec![Day::civil(y, m, 1)];
    loop {
        let next = month_window(out[out.len() - 1]).to;
        if next >= w.to {
            return out;
        }
        out.push(next.new_york());
    }
}

/// The minute bars of some tickers in one window, on their way into the files.
struct Minutes<'a> {
    store: &'a Store,
    w: Window,
    now: Utc,
    /// bars of months not finished yet, by ticker
    open: BTreeMap<String, Vec<RawBar>>,
    done: HashSet<String>,
    written: HashSet<(String, Day)>,
    bars: usize,
    clock: NyClock,
}

impl Minutes<'_> {
    /// The source sends a ticker whole before the next: one that a page no longer has is finished.
    fn page(&mut self, page: Bars) -> Res<()> {
        let over: Vec<String> = self.open.keys().filter(|t| !page.contains_key(*t)).cloned().collect();
        over.into_iter().try_for_each(|t| self.finish(&t))?;
        for (t, bars) in page {
            if self.done.contains(&t) {
                return Err(format!("{t} came back after another ticker"));
            }
            let have = self.open.entry(t.clone()).or_default();
            have.extend(bars);
            if have.windows(2).any(|x| x[0].time > x[1].time) {
                return Err(format!("{t}: bars out of order"));
            }
            // whole months do not wait for the rest of the ticker's history
            let Some(last) = have.last().map(|b| b.time) else { continue };
            let (y, m, _) = self.clock.split(last.0).0.ymd();
            let from = Utc::midnight(Day::civil(y, m, 1));
            let keep = have.partition_point(|b| b.time < from);
            let whole: Vec<RawBar> = have.drain(..keep).collect();
            self.write(&t, whole)?;
        }
        Ok(())
    }

    fn finish(&mut self, t: &str) -> Res<()> {
        let bars = self.open.remove(t).unwrap_or_default();
        self.done.insert(t.into());
        self.write(t, bars)
    }

    fn write(&mut self, t: &str, bars: Vec<RawBar>) -> Res<()> {
        let mut rest = &bars[..];
        while let Some(b) = rest.first() {
            let (y, m, _) = self.clock.split(b.time.0).0.ymd();
            let first = Day::civil(y, m, 1);
            let w = month_window(first);
            let (now, later) = rest.split_at(rest.partition_point(|b| b.time < w.to));
            rest = later;
            self.month(t, first, w, now)?;
        }
        Ok(())
    }

    /// Bars that the file holds from before the window stay; a finished month is left alone.
    fn month(&mut self, t: &str, first: Day, w: Window, bars: &[RawBar]) -> Res<()> {
        let path = minute_path(t, &first.month());
        if self.store.complete(&path)? {
            return Ok(());
        }
        let old = if w.from < self.w.from { read(self.store, &path)? } else { Vec::new() };
        let mut all: Vec<&RawBar> = old.iter().map(|x| &x.1).filter(|b| b.time < self.w.from).chain(bars).collect();
        all.dedup_by_key(|b| b.time);
        let about = json!({
            "symbol": t, "month": first.month(), "timeframe": "1Min", "adjustment": "raw", "feed": "sip", "fetched_at": self.now.exact(), "through": self.w.to.exact(),
            "complete": w.to <= self.w.to, "rows": all.len(), "source": "market",
        });
        self.store.write_table(&path, &columns(None, &all)?, about.as_object())?;
        self.written.insert((t.into(), first));
        self.bars += bars.len();
        Ok(())
    }

    /// Marks the files of months that ended without a further bar as complete.
    fn close_months(&self, tickers: &[Ticker]) -> Res<()> {
        for first in months(self.w).into_iter().filter(|m| month_window(*m).to <= self.w.to) {
            for t in tickers.iter().filter(|t| !self.written.contains(&(t.to_string(), first))) {
                let path = minute_path(t, &first.month());
                let Some(mut about) = self.store.about(&path)?.filter(|a| a.get("complete") != Some(&json!(true))) else { continue };
                about.insert("complete".into(), json!(true));
                about.insert("through".into(), json!(self.w.to.exact()));
                let old = read(self.store, &path)?;
                self.store.write_table(&path, &columns(None, &old.iter().map(|x| &x.1).collect::<Vec<_>>())?, Some(&about))?;
            }
        }
        Ok(())
    }
}

/// Raw minute bars of a window, merged into the month files. Every earlier download must have asked for the same tickers up to the start of the
/// window: a month that ended is marked complete. Returns the number of bars, and an error for each list of tickers that failed.
pub fn minutes(source: &dyn Source, store: &Store, tickers: &[Ticker], w: Window, batch: usize, workers: usize) -> (usize, Vec<String>) {
    let now = Utc::now();
    let run = |some: &&[Ticker]| {
        let mut ask = Vec::new();
        for t in *some {
            let mut open = false;
            for m in months(w) {
                open = open || !store.complete(&minute_path(t, &m.month()))?;
            }
            if open {
                ask.push(t.clone());
            }
        }
        if ask.is_empty() {
            return Ok(0);
        }
        let mut m = Minutes { store, w, now, open: BTreeMap::new(), done: HashSet::new(), written: HashSet::new(), bars: 0, clock: NyClock::default() };
        pages(source, &ask, Frame::Minute, w, &mut |p| m.page(p))?;
        let rest: Vec<String> = m.open.keys().cloned().collect();
        rest.iter().try_for_each(|t| m.finish(t))?;
        m.close_months(&ask)?;
        Ok(m.bars)
    };
    let lists: Vec<&[Ticker]> = tickers.chunks(batch).collect();
    let (mut n, mut failed) = (0, Vec::new());
    for r in each(workers, &lists, run) {
        match r {
            Ok(k) => n += k,
            Err(x) => failed.push(x),
        }
    }
    (n, failed)
}

/// A list of tickers whose daily bars share files: `part` or `extNN`, cut into files of `size` tickers.
#[derive(Clone, Debug, PartialEq)]
pub struct Set {
    pub prefix: String,
    pub tickers: Vec<Ticker>,
    pub size: usize,
    pub created: Option<Day>,
}

pub const DAILY: &str = "bars/1Day/raw";

/// The tickers of a list, one a line; `#` starts a comment.
pub fn ticker_list(text: &str) -> Vec<Ticker> {
    text.lines().map(|l| l.split('#').next().unwrap_or("").trim()).filter(|l| !l.is_empty()).map(Ticker::from).collect()
}

/// Every list of the daily bars, in the order in which they were made. A list is never changed once it is there: its order names its files.
pub fn sets(store: &Store) -> Res<Vec<Set>> {
    let mut out = Vec::new();
    let number = |n: &str| n.strip_prefix("universe-ext")?.strip_suffix(".txt")?.parse::<u32>().ok();
    let mut names: Vec<(u32, String)> = store.names(DAILY)?.into_iter().filter_map(|n| Some((if n == "universe.txt" { 0 } else { number(&n)? }, n))).collect();
    names.sort();
    for (_, n) in names {
        let text = store.text(&format!("{DAILY}/{n}"))?.unwrap_or_default();
        let head = text.lines().next().unwrap_or("");
        let said = |k: &str| head.split_whitespace().find_map(|w| w.strip_prefix(k)).map(String::from);
        let size = said("batch_size=").map_or(Ok(200), |x| x.parse().map_err(|_| format!("{n}: batch_size={x}")))?;
        let created = said("created=").map(|x| Day::parse(&x)).transpose()?;
        let prefix = if n == "universe.txt" { "part".into() } else { n.trim_start_matches("universe-").trim_end_matches(".txt").to_string() };
        out.push(Set { prefix, tickers: ticker_list(&text), size, created });
    }
    Ok(out)
}

fn year_start(y: i32) -> Utc {
    Utc(Day::civil(y, 1, 1).0 as i64 * 86_400 * SECOND)
}

struct Place<'a> {
    prefix: &'a str,
    batch: usize,
}

/// Writes one file of daily bars, one a ticker and day, with what it says about itself.
fn write_daily(store: &Store, path: &str, mut all: Vec<(Ticker, RawBar)>, mut about: About, at: &Place, year: i32, to: Utc, now: Utc) -> Res<()> {
    all.sort_by(|a, b| (&a.0, a.1.time).cmp(&(&b.0, b.1.time)));
    all.dedup_by(|b, a| a.0 == b.0 && a.1.time == b.1.time);
    let table = columns(Some(all.iter().map(|x| &*x.0).collect()), &all.iter().map(|x| &x.1).collect::<Vec<_>>())?;
    let new = json!({
        "year": year, "set": at.prefix, "batch": at.batch, "adjustment": "raw", "feed": "sip", "fetched_at": now.exact(), "through": to.exact(),
        "complete": year_start(year + 1) <= to, "rows": all.len(),
    });
    new.as_object().into_iter().flatten().for_each(|(k, v)| {
        about.insert(k.clone(), v.clone());
    });
    store.write_table(path, &table, Some(&about))
}

/// Raw daily bars of a window, merged into the year files: the bars of these tickers from the first day on are replaced. Tickers in no list are
/// left out. Nothing is written when a request failed.
pub fn daily(source: &dyn Source, store: &Store, tickers: &[Ticker], since: Utc, to: Utc, workers: usize) -> Res<usize> {
    let sets = sets(store)?;
    let mut place: HashMap<&Ticker, (&str, usize)> = HashMap::new();
    for s in &sets {
        for (k, t) in s.tickers.iter().enumerate() {
            place.entry(t).or_insert((&s.prefix, k / s.size));
        }
    }
    let ask: Vec<Ticker> = tickers.iter().filter(|t| place.contains_key(t)).cloned().collect();
    let w = Window { from: Utc::midnight(since.new_york()), to };
    let lists: Vec<&[Ticker]> = ask.chunks(200).collect();
    let fetch = |some: &&[Ticker]| {
        let mut out: Vec<(Ticker, RawBar)> = Vec::new();
        pages(source, some, Frame::Day, w, &mut |p| {
            out.extend(p.into_iter().flat_map(|(t, v)| {
                let t = Ticker::from(t);
                v.into_iter().map(move |b| (t.clone(), b))
            }));
            Ok(())
        })?;
        Ok(out)
    };
    let new: Vec<(Ticker, RawBar)> = each(workers, &lists, fetch).into_iter().collect::<Res<Vec<_>>>()?.into_iter().flatten().collect();
    let n = new.len();
    let mut by: BTreeMap<(&str, usize), (HashSet<&Ticker>, Vec<&(Ticker, RawBar)>)> = BTreeMap::new();
    ask.iter().for_each(|t| {
        by.entry(place[t]).or_default().0.insert(t);
    });
    for x in &new {
        let p = place.get(&x.0).ok_or_else(|| format!("{} was not asked for", x.0))?;
        by.entry(*p).or_default().1.push(x);
    }
    let now = Utc::now();
    for year in w.from.date().ymd().0..=to.minus(1).date().ymd().0 {
        for ((prefix, batch), (asked, bars)) in &by {
            let path = format!("{DAILY}/year={year}/{prefix}-{batch:04}.parquet");
            let add: Vec<(Ticker, RawBar)> = bars.iter().filter(|x| x.1.time.date().ymd().0 == year).map(|x| (*x).clone()).collect();
            let (mut all, about) = (read(store, &path)?, store.about(&path)?.unwrap_or_default());
            let had = all.len();
            all.retain(|(t, b)| !(asked.contains(t) && b.time >= w.from));
            let ended = year_start(year + 1) <= to && about.get("complete") != Some(&json!(true));
            if !add.is_empty() || all.len() < had || ended {
                all.extend(add);
                write_daily(store, &path, all, about, &Place { prefix, batch: *batch }, year, to, now)?;
            }
        }
    }
    Ok(n)
}

/// Fetches every year of a new list of tickers that is not held complete.
pub fn daily_history(source: &dyn Source, store: &Store, set: &Set, first_year: i32, to: Utc, workers: usize) -> Vec<String> {
    let now = Utc::now();
    let jobs: Vec<(i32, usize, &[Ticker])> =
        (first_year..=to.date().ymd().0).flat_map(|y| set.tickers.chunks(set.size).enumerate().map(move |(k, t)| (y, k, t))).collect();
    let run = |(year, k, tickers): &(i32, usize, &[Ticker])| {
        let path = format!("{DAILY}/year={year}/{}-{k:04}.parquet", set.prefix);
        if store.complete(&path)? {
            return Ok(());
        }
        let mut all = Vec::new();
        pages(source, tickers, Frame::Day, Window { from: year_start(*year), to: to.min(year_start(year + 1)) }, &mut |p| {
            all.extend(p.into_iter().flat_map(|(t, v)| v.into_iter().map(move |b| (Ticker::from(t.as_str()), b))));
            Ok(())
        })?;
        let about = json!({"symbols": tickers.len()}).as_object().cloned().unwrap_or_default();
        write_daily(store, &path, all, about, &Place { prefix: &set.prefix, batch: *k }, *year, to, now)
    };
    each(workers, &jobs, run).into_iter().filter_map(Result::err).collect()
}
