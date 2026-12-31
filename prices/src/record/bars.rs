//! The minutes of every stock, asked for once a minute as they end, stored, and handed on: what this gives is what the scanner and the engine see.
//!
//! It goes by the time it is given, which lies behind the clock by the delay of the data (16 minutes on the free plan, none with live prices).
//! - Every answer reaches back `BACK` minutes, for bars that came late. Only what is new or different is stored. A new minute is handed on, a late
//!   one apart from the others; one that was corrected is not handed on again, since its volume would count twice.
//! - A stock that joins the list during the day is asked for from 4:00 on. It never leaves the list before the day ends: its flags change to and fro.
//! - After a stop the next call goes on where the stored minutes end, half an hour at a time.
//!
//! `<DAY>/bars/<HHMMSS>.parquet`, named after the last minute asked for; when an hour is over its files become one, `h<HH>.parquet`.
use crate::alpaca::Source;
use crate::columns::Table;
use crate::download::{pages, Frame, RawBar, Utc, Window, SECOND};
use crate::files::Store;
use crate::{Res, Ticker};
use arrow_array::{ArrayRef, Float64Array, Int64Array, RecordBatch, TimestampNanosecondArray};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;
use tl_engine::calendar::{Day, EARLY, LATE};
use tl_engine::types::{Bar, SymId, MINUTE};

const BACK: i64 = 2;
const AT_ONCE: i64 = 30;
/// Stocks in one request.
const CHUNK: usize = 3000;

/// A stock's minute.
#[derive(Clone, Debug, PartialEq)]
pub struct Minute {
    pub ticker: Ticker,
    pub bar: RawBar,
}

impl Minute {
    pub fn bar(&self, sym: SymId) -> Bar {
        let b = &self.bar;
        Bar { ts: b.time.0 + MINUTE - 1, sym, open: b.open, low: b.low, high: b.high, close: b.close, vwap: b.vwap, volume: b.volume }
    }
}

/// What one call has brought.
#[derive(Debug, Default, PartialEq)]
pub struct Fresh {
    /// By minute, then by stock.
    pub minutes: Vec<Minute>,
    /// Of minutes that were handed on before, or of a stock new on the list.
    pub late: Vec<Minute>,
    /// Minutes that were handed on and now read differently.
    pub corrected: usize,
}

/// One day.
pub struct Market {
    day: Day,
    list: BTreeSet<Ticker>,
    /// On the list, and not yet asked for since 4:00.
    joined: BTreeSet<Ticker>,
    /// Every minute that began before is stored.
    until: Utc,
    /// What is known of the last `BACK` minutes.
    recent: HashMap<(Ticker, Utc), RawBar>,
}

fn folder(day: Day) -> String {
    format!("{day}/bars")
}

/// `HHMMSS` in New York of a full minute.
fn name(day: Day, at: Utc) -> String {
    let minute = (at.0 - day.at(0)) / MINUTE;
    format!("{:02}{:02}00", minute / 60, minute % 60)
}

impl Market {
    /// Goes on where the stored day ends.
    pub fn open(store: &Store, day: Day) -> Res<Market> {
        let mut m = Market { day, list: BTreeSet::new(), joined: BTreeSet::new(), until: Utc(day.at(EARLY)), recent: HashMap::new() };
        for (x, _) in rows(store, day)? {
            m.until = m.until.max(Utc(x.bar.time.0 + MINUTE));
            m.list.insert(x.ticker.clone());
            m.recent.insert((x.ticker, x.bar.time), x.bar);
        }
        m.forget();
        Ok(m)
    }

    pub fn until(&self) -> Utc {
        self.until
    }

    /// The stocks to ask for; those not asked for yet are caught up with at the next call.
    pub fn watch(&mut self, tickers: impl IntoIterator<Item = Ticker>) {
        for t in tickers {
            if self.list.insert(t.clone()) && self.until > Utc(self.day.at(EARLY)) {
                self.joined.insert(t);
            }
        }
    }

    fn forget(&mut self) {
        let from = self.until.0 - BACK * MINUTE;
        self.recent.retain(|(_, t), _| t.0 >= from);
    }

    /// The next step towards the last minute that is over at `now`: the stocks that joined, or a window of minutes. `None` when there is nothing left to ask for; the hours
    /// that are over become one file then. A step counts once all of it came and is stored: a failure leaves the day as it was.
    pub fn step(&mut self, source: &dyn Source, store: &Store, now: Utc, fetched: Utc) -> Res<Option<Fresh>> {
        let start = Utc(self.day.at(EARLY));
        let end = Utc(now.0.div_euclid(MINUTE) * MINUTE).min(Utc(self.day.at(LATE)));
        if !self.joined.is_empty() {
            let new: Vec<Ticker> = self.joined.iter().cloned().collect();
            let late = ask(source, &new, Window { from: start, to: self.until })?;
            let name = (0..).map(|n| format!("{}-joined{n}", name(self.day, self.until))).find(|n| store.find(&self.path(n)).is_none()).ok_or("no name left")?;
            self.keep(store, &name, &late, fetched)?;
            self.joined.clear();
            return Ok(Some(Fresh { late, ..Fresh::default() }));
        }
        if self.list.is_empty() || end <= self.until {
            self.merge(store)?;
            return Ok(None);
        }
        let list: Vec<Ticker> = self.list.iter().cloned().collect();
        let w = Window { from: Utc(self.until.0 - BACK * MINUTE).max(start), to: Utc(self.until.0 + AT_ONCE * MINUTE).min(end) };
        let known = |x: &Minute| self.recent.get(&(x.ticker.clone(), x.bar.time));
        let mut new = ask(source, &list, w)?;
        new.retain(|x| known(x) != Some(&x.bar));
        let (corrected, first): (Vec<_>, Vec<_>) = new.iter().cloned().partition(|x| known(x).is_some());
        let (late, minutes) = first.into_iter().partition(|x| x.bar.time < self.until);
        self.keep(store, &name(self.day, w.to), &new, fetched)?;
        self.until = w.to;
        self.forget();
        Ok(Some(Fresh { minutes, late, corrected: corrected.len() }))
    }

    fn path(&self, name: &str) -> String {
        format!("{}/{name}.parquet", folder(self.day))
    }

    fn keep(&mut self, store: &Store, name: &str, rows: &[Minute], fetched: Utc) -> Res<()> {
        if !rows.is_empty() {
            store.write_table(&self.path(name), &table(&rows.iter().map(|m| (m, fetched)).collect::<Vec<_>>())?, None)?;
        }
        self.recent.extend(rows.iter().map(|x| ((x.ticker.clone(), x.bar.time), x.bar.clone())));
        Ok(())
    }

    /// One file of each hour that is over, sorted by stock and time. It is written before its parts go, so a stop in between leaves rows twice, never none.
    pub fn merge(&self, store: &Store) -> Res<()> {
        let mut hours: BTreeMap<i64, Vec<String>> = BTreeMap::new();
        for f in store.names(&folder(self.day))? {
            if let Some(minute) = f.get(..4).and_then(|x| Some(x[..2].parse::<i64>().ok()? * 60 + x[2..].parse::<i64>().ok()?)) {
                // named after the end of what it holds
                hours.entry((minute - 1) / 60).or_default().push(f);
            }
        }
        let over = (self.until.0 - self.day.at(0)) / MINUTE / 60;
        for (hour, parts) in hours.into_iter().filter(|h| h.0 < over) {
            let whole = format!("{}/h{hour:02}.parquet", folder(self.day));
            let mut rows = Vec::new();
            for path in parts.iter().map(|f| format!("{}/{f}", folder(self.day))).chain(store.find(&whole).map(|_| whole.clone())) {
                rows.extend(read(store, &path)?);
            }
            rows.sort_by(|a, b| (&a.0.ticker, a.0.bar.time, a.1).cmp(&(&b.0.ticker, b.0.bar.time, b.1)));
            rows.dedup();
            store.write_table(&whole, &table(&rows.iter().map(|(m, t)| (m, *t)).collect::<Vec<_>>())?, None)?;
            for f in parts {
                let p = store.out.join(folder(self.day)).join(f);
                std::fs::remove_file(&p).map_err(|x| format!("{}: {x}", p.display()))?;
            }
        }
        Ok(())
    }
}

/// By time, then by stock.
fn ask(source: &dyn Source, tickers: &[Ticker], w: Window) -> Res<Vec<Minute>> {
    let mut out = Vec::new();
    for some in tickers.chunks(CHUNK) {
        pages(source, some, Frame::Minute, w, &mut |page| {
            for (t, bars) in page {
                let ticker: Ticker = t.into();
                out.extend(bars.into_iter().map(|bar| Minute { ticker: ticker.clone(), bar }));
            }
            Ok(())
        })?;
    }
    out.retain(|m| (w.from..w.to).contains(&m.bar.time));
    out.sort_by(|a, b| (a.bar.time, &a.ticker).cmp(&(b.bar.time, &b.ticker)));
    Ok(out)
}

/// Everything stored of a day, in the order it came.
fn rows(store: &Store, day: Day) -> Res<Vec<(Minute, Utc)>> {
    let mut out = Vec::new();
    for f in store.names(&folder(day))?.iter().filter(|f| f.ends_with(".parquet")) {
        out.extend(read(store, &format!("{}/{f}", folder(day)))?);
    }
    out.sort_by_key(|x| x.1);
    Ok(out)
}

/// The day's minutes as they first came, by time and stock.
pub fn stored(store: &Store, day: Day) -> Res<Vec<Minute>> {
    let mut first = BTreeMap::new();
    for (m, _) in rows(store, day)? {
        first.entry((m.bar.time, m.ticker.clone())).or_insert(m);
    }
    Ok(first.into_values().collect())
}

fn table(rows: &[(&Minute, Utc)]) -> Res<RecordBatch> {
    let time = |f: fn(&(&Minute, Utc)) -> i64| Arc::new(TimestampNanosecondArray::from_iter_values(rows.iter().map(f)).with_timezone("UTC")) as ArrayRef;
    let number = |f: fn(&RawBar) -> f64| Arc::new(Float64Array::from_iter_values(rows.iter().map(|r| f(&r.0.bar)))) as ArrayRef;
    RecordBatch::try_from_iter_with_nullable([
        ("symbol", crate::columns::text_col(rows.iter().map(|r| Some(&*r.0.ticker))), true), ("timestamp", time(|r| r.0.bar.time.0), true), ("open", number(|b| b.open), true),
        ("high", number(|b| b.high), true), ("low", number(|b| b.low), true), ("close", number(|b| b.close), true), ("volume", number(|b| b.volume), true),
        ("trade_count", Arc::new(Int64Array::from_iter_values(rows.iter().map(|r| r.0.bar.trades))) as ArrayRef, true), ("vwap", number(|b| b.vwap), true),
        ("available_at", time(|r| r.0.bar.time.0 + 60 * SECOND), true), ("fetched_at", time(|r| r.1.0), true),
    ]).map_err(|x| x.to_string())
}

fn read(store: &Store, path: &str) -> Res<Vec<(Minute, Utc)>> {
    let t = Table::read_all(&store.find(path).ok_or_else(|| format!("{path} is gone"))?)?;
    let (ticker, time, fetched) = (t.text("symbol")?, t.instant("timestamp")?, t.instant("fetched_at")?);
    let x: Vec<_> = ["open", "high", "low", "close", "volume", "trade_count", "vwap"].iter().map(|c| t.number(c)).collect::<Res<_>>()?;
    let one = |i: usize| {
        let gap = || format!("{path}: row {i} has a gap");
        let v = |k: usize| x[k][i].ok_or_else(gap);
        let bar = RawBar { time: Utc(time[i].ok_or_else(gap)?), open: v(0)?, high: v(1)?, low: v(2)?, close: v(3)?, volume: v(4)?, trades: v(5)? as i64, vwap: v(6)? };
        Ok((Minute { ticker: ticker[i].clone().ok_or_else(gap)?, bar }, Utc(fetched[i].ok_or_else(gap)?)))
    };
    (0..ticker.len()).map(one).collect()
}
