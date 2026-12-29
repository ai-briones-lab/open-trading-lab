//! Many stocks over many days from files of minute bars, for runs that hold for days.
//!
//! For each stock the days it is watched are known before the run. A trading day is read at its first event: minute bars under the ticker of that
//! day, the stored quotes of its windows (`quotes_at/path/<YEAR>/<DAY>.parquet`), halts, and what happened to the stock before the open. Held in memory: one day's
//! events, and the bars of the watched stocks for one month. Bars from 4:00 to 20:00 New York; the last minute of regular trading comes before `Phase::Close`,
//! which is 13:00 on days that end early.
//!
//! A stock that ended pays on the first trading day on which it was known (`history::End`).
//! What is not there is counted (`Gaps`), never guessed. A file that cannot be read stops the run with its path.
//! Days from `replay::HOLDOUT_FROM` on are the holdout: only a delayed book may run there, from its own first day (`Permit`).
//! What a strategy has to know on that day it learns on the `WARM_UP` days before, on which its orders are refused.
use crate::calendar::{Day, NyClock, Session, EARLY, LATE, OPEN};
use crate::feed::Feed;
use crate::history::{Change, End, Stock};
use crate::minute_days::read_minutes;
use crate::replay::{col, f64s, open_reader, refuse_holdout, strs, times_ns, Halts, Res};
use crate::types::*;
use rayon::prelude::*;
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::Arc;

/// A stock and the days it matters to the run, both ends included. Its place in the list is its `SymId`.
pub struct Watched {
    pub sid: String,
    pub stock: Stock,
    /// In order, not overlapping.
    pub spans: Vec<(Day, Day)>,
}

impl Watched {
    fn on(&self, day: Day) -> bool {
        let i = self.spans.partition_point(|s| s.1 < day);
        self.spans.get(i).is_some_and(|s| s.0 <= day)
    }
}

pub struct Sources {
    /// `<bars>/<TICKER>/<YYYY-MM>.parquet`
    pub bars: PathBuf,
    /// `<quotes>/<YYYY>/<YYYY-MM-DD>.parquet`
    pub quotes: Option<PathBuf>,
    pub halts: Option<Halts>,
}

/// Which days a run may read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Permit {
    /// Before the holdout.
    Backtest,
    /// A delayed book: the days since its own first one.
    Since(Day),
    /// The same, and at most `WARM_UP` trading days before it. Orders are refused until then if the run has the names of `BarFeed::names`.
    WarmUp(Day),
}

/// Trading days that a strategy may see before the first day of its delayed book.
pub const WARM_UP: usize = 30;

impl Permit {
    fn check(self, first: Day, last: Day, sessions: &[Session]) -> Res<()> {
        match self {
            Permit::Backtest => refuse_holdout(&last.to_string()),
            Permit::Since(own) if own <= first => Ok(()),
            Permit::Since(own) => Err(format!("{first} is before {own}, the first day of the book")),
            Permit::WarmUp(own) => {
                let before = sessions.iter().filter(|s| (first..own).contains(&s.day)).count();
                if before > WARM_UP || last < own {
                    return Err(format!("{first} to {last}: a warm-up is at most {WARM_UP} trading days before {own}, the first day of the book, and goes on to it"));
                }
                Ok(())
            }
        }
    }

    /// One day of ticks. A warm-up has none: it goes on to the book's first day.
    pub(crate) fn check_day(self, day: Day) -> Res<()> {
        self.check(day, day, &[])
    }

    /// The first moment at which orders are taken.
    fn orders_from(self) -> Ts {
        match self {
            Permit::Backtest | Permit::Since(_) => Ts::MIN,
            Permit::WarmUp(own) => own.at(EARLY),
        }
    }
}

/// Watched days on which something was missing.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Gaps {
    /// The daily history has a price for the day, the minute bars have none.
    pub no_bars: Vec<(String, Day)>,
    /// No file of quotes for the day.
    pub no_quotes: Vec<Day>,
}

pub struct BarFeed {
    orders_from: Ts,
    from: Sources,
    stocks: Vec<Watched>,
    sessions: std::iter::Peekable<std::vec::IntoIter<Session>>,
    month: String,
    /// Bars of the month that is read, by day.
    bars: HashMap<Day, Vec<Event>>,
    today: std::vec::IntoIter<Event>,
    /// What happens to stocks before the open: by day, in the order it takes effect.
    before_open: BTreeMap<Day, Vec<Event>>,
    gaps: Gaps,
}

impl BarFeed {
    /// The trading days of `sessions` from `first` to `last`.
    pub fn open(from: Sources, stocks: Vec<Watched>, sessions: &[Session], first: Day, last: Day, may: Permit) -> Res<BarFeed> {
        may.check(first, last, sessions)?;
        let all = &sessions[..sessions.partition_point(|s| s.day <= last)];
        let mut before_open: BTreeMap<Day, Vec<Event>> = BTreeMap::new();
        for (sym, w) in stocks.iter().enumerate() {
            if let Some(d) = w.stock.days.iter().find(|d| d.day <= last && all.binary_search_by_key(&d.day, |s| s.day).is_err()) {
                return Err(format!("{}: a price on {}, which is no trading day", w.sid, d.day));
            }
            for (day, e) in happenings(w, sym as SymId, all) {
                before_open.entry(day).or_default().push(e);
            }
        }
        let days: Vec<Session> = all.iter().copied().filter(|s| s.day >= first).collect();
        Ok(BarFeed {
            orders_from: may.orders_from(),
            from,
            stocks,
            sessions: days.into_iter().peekable(),
            month: String::new(),
            bars: HashMap::new(),
            today: Vec::new().into_iter(),
            before_open,
            gaps: Gaps::default(),
        })
    }

    /// The stocks as names of the run, by `SymId`. They refuse orders on the days before the book of `Permit::WarmUp`.
    pub fn names(&self) -> Vec<Name> {
        self.stocks.iter().map(|w| Name { symbol: w.sid.clone(), t_active: self.orders_from }).collect()
    }

    /// Complete once the feed has run dry.
    pub fn gaps(&self) -> &Gaps {
        &self.gaps
    }

    fn read_day(&mut self, s: Session) -> Res<Vec<Event>> {
        let day = s.day;
        if day.month() != self.month {
            self.month = day.month();
            self.bars = self.read_month()?;
        }
        let mut out = self.bars.remove(&day).unwrap_or_default();
        for (minute, phase) in [(EARLY, Phase::Day), (OPEN, Phase::Open), (s.close, Phase::Close)] {
            out.push(Event::Phase { ts: day.at(minute), phase });
        }
        out.extend(self.before_open.remove(&day).unwrap_or_default());
        let tickers = self.tickers_on(day);
        if let Some(h) = &self.from.halts {
            for (ticker, &sym) in &tickers {
                // the history's name for a ticker that another company has today is TICKER@YEAR
                let plain = ticker.split('@').next().unwrap_or(ticker);
                for (a, b) in h.intervals(plain, day.at(EARLY), day.at(LATE))? {
                    out.push(Event::Halt { ts: a, sym });
                    if b < day.at(LATE) {
                        out.push(Event::Resume { ts: b, sym });
                    }
                }
            }
        }
        if let Some(root) = &self.from.quotes {
            let path = root.join(day.month()[..4].to_string()).join(format!("{day}.parquet"));
            if !tickers.is_empty() && !quotes(&path, day, &tickers, &mut out)? {
                self.gaps.no_quotes.push(day);
            }
        }
        out.sort_by_key(Event::key);
        Ok(out)
    }

    /// Watched stocks that trade on the day, by their ticker of the day.
    fn tickers_on(&self, day: Day) -> HashMap<Arc<str>, SymId> {
        let on = |w: &Watched| {
            let d = w.stock.days.get(w.stock.from(day)).filter(|d| d.day == day && w.on(day))?;
            Some(d.ticker.clone())
        };
        self.stocks.iter().enumerate().filter_map(|(i, w)| Some((on(w)?, i as SymId))).collect()
    }

    fn read_month(&mut self) -> Res<HashMap<Day, Vec<Event>>> {
        let read: Vec<StockMonth> =
            self.stocks.par_iter().enumerate().map(|(i, w)| stock_month(&self.from.bars, w, i as SymId, &self.month)).collect::<Res<_>>()?;
        let mut out: HashMap<Day, Vec<Event>> = HashMap::new();
        for (w, m) in self.stocks.iter().zip(read) {
            for (day, bars) in m {
                if bars.is_empty() {
                    self.gaps.no_bars.push((w.sid.clone(), day));
                }
                out.entry(day).or_default().extend(bars);
            }
        }
        Ok(out)
    }
}

impl Feed for BarFeed {
    fn next(&mut self) -> Option<Event> {
        loop {
            if let Some(e) = self.today.next() {
                return Some(e);
            }
            let s = self.sessions.next()?;
            // a run cut short by a bad file must not pass for a whole one
            self.today = self.read_day(s).unwrap_or_else(|e| panic!("{}: {e}", s.day)).into_iter();
        }
    }
}

/// Splits, dividends, new tickers and the end, on the watched days.
pub(crate) fn happenings(w: &Watched, sym: SymId, sessions: &[Session]) -> Vec<(Day, Event)> {
    let event = |day: Day, what: Change| {
        let ts = day.at(EARLY);
        match what {
            Change::Dividend(a_share) => Event::Dividend { ts, sym, a_share },
            Change::Split(ratio) => Event::Split { ts, sym, ratio },
            Change::NewTicker => Event::Split { ts, sym, ratio: 1.0 },
        }
    };
    let mut out: Vec<(Day, Event)> = w.stock.changes.iter().map(|c| (c.day, event(c.day, c.what))).collect();
    if let Some(End { known, a_share }) = w.stock.ended {
        if let Some(s) = sessions.get(sessions.partition_point(|s| s.day < known)) {
            out.push((s.day, Event::Gone { ts: s.day.at(EARLY), sym, a_share }));
        }
    }
    out.retain(|(day, _)| w.on(*day));
    out
}

type StockMonth = Vec<(Day, Vec<Event>)>;

/// The bars of one stock for its watched days of a month, a (perhaps empty) list for each day on which it had a price.
fn stock_month(root: &std::path::Path, w: &Watched, sym: SymId, month: &str) -> Res<StockMonth> {
    let first = Day::parse(&format!("{month}-01"))?;
    let days = &w.stock.days[w.stock.from(first)..w.stock.from(Day(first.0 + 31))];
    let days: Vec<_> = days.iter().filter(|d| w.on(d.day) && d.day.month() == month).collect();
    let mut out: StockMonth = days.iter().map(|d| (d.day, Vec::new())).collect();
    let mut read: Vec<&Arc<str>> = Vec::new();
    for d in &days {
        if read.contains(&&d.ticker) {
            continue;
        }
        read.push(&d.ticker);
        let path = root.join(&*d.ticker).join(format!("{month}.parquet"));
        if !path.exists() {
            continue; // its days stay empty and are counted
        }
        let (mut clock, mut before, mut in_order) = (NyClock::default(), Ts::MIN, true);
        read_minutes(&path, ["open", "low", "high", "close", "vwap", "volume"], |ts, [open, low, high, close, vwap, volume]| {
            in_order &= ts > before;
            before = ts;
            let (day, minute) = clock.split(ts);
            if !(EARLY..LATE).contains(&minute) {
                return;
            }
            let Ok(i) = days.binary_search_by_key(&day, |x| x.day) else { return };
            if days[i].ticker == d.ticker {
                let vwap = if vwap > 0.0 { vwap } else { close };
                out[i].1.push(Event::Bar(Bar { ts: ts + MINUTE - 1, sym, open, low, high, close, vwap, volume }));
            }
        })?;
        if !in_order {
            return Err(format!("{}: minutes not in order", path.display()));
        }
    }
    Ok(out)
}

/// The stored quotes of a day for these tickers. `false`: there is no file.
fn quotes(path: &std::path::Path, day: Day, tickers: &HashMap<Arc<str>, SymId>, out: &mut Vec<Event>) -> Res<bool> {
    let Some((reader, _)) = open_reader(path, &["symbol", "t", "bp", "ap", "bs", "as_"], 65_536)? else { return Ok(false) };
    let hours = day.at(EARLY)..day.at(LATE);
    for b in reader {
        let b = b.map_err(|e| format!("{}: {e}", path.display()))?;
        let (symbol, t) = (strs(col(&b, "symbol")), times_ns(col(&b, "t")));
        let [bid, ask, bid_size, ask_size] = ["bp", "ap", "bs", "as_"].map(|c| f64s(col(&b, c)));
        for i in 0..t.len() {
            let Some(&sym) = tickers.get(symbol[i]).filter(|_| hours.contains(&t[i])) else { continue };
            let (bid, ask, bid_size, ask_size) = (bid[i], ask[i], bid_size[i] as u32, ask_size[i] as u32);
            out.push(Event::Quote(Quote { ts: t[i], sym, bid, ask, bid_size, ask_size }));
        }
    }
    Ok(true)
}
