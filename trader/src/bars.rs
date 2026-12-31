//! Live minute bars, made of two sources, as Alpaca's free plan gives them: all US trades (`sip`) only when they are 16 minutes old, and those of one
//! exchange (`iex`, a few percent of the volume) at once. So the last minutes of today come from `iex` and are replaced later. A minute without a trade there has
//! no bar. Their volume is scaled up by the ratio of the two sources over the minutes that both have, today's once there are enough, else those of the
//! session before, so that they weigh about what they should in the average price of the day. With the paid plan everything comes from `sip` at once.
use crate::Res;
use std::collections::BTreeMap;
use std::sync::Arc;
use tl_engine::calendar::{Day, NyClock, Session, CLOSE, EARLY, OPEN};
use tl_engine::types::{Bar, Event, Phase, Ts, MINUTE};
use tl_engine::units::Price;

/// So old have trades of all exchanges to be on the free plan, and a minute more.
const LATE: Ts = 16 * MINUTE;
/// `iex` is asked for again from this long before the other source ends: its last bars change too.
const OVERLAP: Ts = 30 * MINUTE;
/// So many minutes of regular trading must both sources have today before their ratio is believed.
const ENOUGH: u32 = 30;
/// Sessions before today that the strategies see.
pub const SESSIONS_BEFORE: usize = 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Plan {
    /// 16 minutes late, the rest from one exchange.
    Free,
    /// All exchanges at once.
    Paid,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    AllExchanges,
    Iex,
}

/// A minute as it was traded; its key is its beginning.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Traded {
    pub open: f64,
    pub high: f64,
    pub low: f64,
    pub close: f64,
    pub volume: f64,
    pub vwap: f64,
}
pub type Minutes = BTreeMap<Ts, Traded>;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Change {
    /// Dollars a share.
    Dividend(f64),
    /// A share has become so many.
    Split(f64),
}

/// Who has the prices: `alpaca`, or a made-up market in a test.
pub trait Market {
    /// Trading days from one to another, with the minute at which each ends.
    fn sessions(&self, from: Day, to: Day) -> Res<Vec<Session>>;
    /// Minutes that begin in `from..to`, at the prices of their day.
    fn minutes(&self, ticker: &str, from: Ts, to: Ts, source: Source) -> Res<Minutes>;
    /// Dividends and splits that take effect on these days.
    fn changes(&self, ticker: &str, from: Day, to: Day) -> Res<Vec<(Day, Change)>>;
}

/// The bars of one stock: the sessions before today, and today.
struct Stock {
    past: Vec<Event>,
    /// Today's splits and dividends.
    today: Vec<Event>,
    all: Minutes,
    /// Up to here `all` is asked for.
    all_until: Ts,
    iex: Minutes,
    /// Of the session before.
    ratio_before: Option<f64>,
}

pub struct Prices {
    plan: Plan,
    tickers: Vec<String>,
    day: Option<Day>,
    sessions: Arc<[Session]>,
    stocks: BTreeMap<String, Stock>,
    /// With the minute up to which they were asked for.
    events: BTreeMap<String, (Ts, Vec<Event>)>,
}

impl Prices {
    pub fn new(plan: Plan, tickers: Vec<String>) -> Prices {
        Prices { plan, tickers, day: None, sessions: Vec::new().into(), stocks: BTreeMap::new(), events: BTreeMap::new() }
    }

    pub fn sessions(&self) -> &Arc<[Session]> {
        &self.sessions
    }

    /// In order, today's up to the last update.
    pub fn events(&self, ticker: &str) -> &[Event] {
        self.events.get(ticker).map_or(&[], |(_, e)| e)
    }

    /// The minute of the last update that brought its prices.
    pub fn asked(&self, ticker: &str) -> Option<Ts> {
        self.events.get(ticker).map(|(t, _)| *t)
    }

    /// Of the last trade in the bars.
    pub fn last(&self, ticker: &str) -> Option<Price> {
        self.events(ticker).iter().rev().find_map(|e| if let Event::Bar(b) = e { Price::new(b.close) } else { None })
    }

    /// The bars of the minutes that have ended by `now`, a full minute. Stocks that could not be asked for keep what they had, and are named in the errors.
    pub fn update(&mut self, m: &dyn Market, now: Ts) -> Vec<(String, String)> {
        let day = NyClock::default().split(now).0;
        if self.day != Some(day) {
            match sessions_to(m, day) {
                Ok(s) => (self.sessions, self.day) = (s.into(), Some(day)),
                Err(e) => return vec![("trading days".into(), e)],
            }
            self.stocks.clear();
            self.events.clear();
        }
        let Some(today) = self.sessions.last().copied().filter(|s| s.day == day) else { return Vec::new() };
        let mut errors = Vec::new();
        for t in &self.tickers {
            if !self.stocks.contains_key(t) {
                match Stock::begin(m, self.plan, t, &self.sessions, now) {
                    Ok(s) => _ = self.stocks.insert(t.clone(), s),
                    Err(e) => {
                        errors.push((t.clone(), e));
                        continue;
                    }
                }
            }
            let Some(s) = self.stocks.get_mut(t) else { continue };
            match s.update(m, self.plan, t, now) {
                Ok(()) => _ = self.events.insert(t.clone(), (now, s.events(today, now))),
                Err(e) => errors.push((t.clone(), e)),
            }
        }
        errors
    }
}

fn sessions_to(m: &dyn Market, day: Day) -> Res<Vec<Session>> {
    let mut all = m.sessions(Day(day.0 - 2 * SESSIONS_BEFORE as i32), day)?;
    let today = all.last().is_some_and(|s| s.day == day) as usize;
    all.drain(..all.len().saturating_sub(SESSIONS_BEFORE + today));
    Ok(all)
}

impl Stock {
    /// Reads the sessions before today.
    fn begin(m: &dyn Market, plan: Plan, ticker: &str, sessions: &[Session], now: Ts) -> Res<Stock> {
        let Some((today, before)) = sessions.split_last() else { return Err("no trading days".into()) };
        let midnight = |d: Day| d.at(EARLY) - EARLY * MINUTE;
        let (first, last) = before.first().zip(before.last()).ok_or("no trading days before today")?;
        let until = midnight(today.day).min(now - if plan == Plan::Free { LATE } else { 0 });
        let mut past = m.minutes(ticker, midnight(first.day), until, Source::AllExchanges)?;
        let ratio_before = match plan {
            Plan::Free => {
                let iex = m.minutes(ticker, midnight(last.day), until, Source::Iex)?;
                ratio(&past, &iex).0
            }
            Plan::Paid => None,
        };
        let mut clock = NyClock::default();
        past.retain(|&t, _| {
            let (day, _) = clock.split(t);
            before.binary_search_by_key(&day, |s| s.day).is_ok()
        });
        let mut events: Vec<Event> = past.iter().map(|(&t, b)| bar(t, b, 1.0)).collect();
        events.extend(before.iter().flat_map(phases));
        let mut today_s = Vec::new();
        for (day, c) in m.changes(ticker, first.day, today.day)? {
            // what falls on a day without trading takes effect on the next session
            let Some(s) = sessions.get(sessions.partition_point(|s| s.day < day)) else { continue };
            let ts = s.day.at(EARLY);
            let e = match c {
                Change::Dividend(a_share) => Event::Dividend { ts, sym: 0, a_share },
                Change::Split(ratio) => Event::Split { ts, sym: 0, ratio },
            };
            if s.day == today.day { today_s.push(e) } else { events.push(e) }
        }
        events.sort_by_key(Event::key);
        Ok(Stock { past: events, today: today_s, all: Minutes::new(), all_until: midnight(today.day), iex: Minutes::new(), ratio_before })
    }

    fn update(&mut self, m: &dyn Market, plan: Plan, ticker: &str, now: Ts) -> Res<()> {
        let until = now - if plan == Plan::Free { LATE } else { 0 };
        let before = self.all_until;
        if until > self.all_until {
            // on the paid plan the last minutes are asked for again, since trades come in late
            let from = if plan == Plan::Paid { self.all_until - 5 * MINUTE } else { self.all_until };
            let new = m.minutes(ticker, from, until, Source::AllExchanges)?;
            drop(self.all.split_off(&from));
            self.all.extend(new);
            self.all_until = until;
        }
        if plan == Plan::Free {
            let from = if self.iex.is_empty() { before } else { self.all_until - OVERLAP };
            let new = m.minutes(ticker, from, now, Source::Iex)?;
            drop(self.iex.split_off(&from));
            self.iex.extend(new);
        }
        Ok(())
    }

    fn events(&self, today: Session, now: Ts) -> Vec<Event> {
        let (r, minutes) = ratio(&self.all, &self.iex);
        let scale = r.filter(|_| minutes >= ENOUGH).or(self.ratio_before).unwrap_or(1.0);
        let mut new: Vec<Event> = self.all.range(..self.all_until).map(|(&t, b)| bar(t, b, 1.0)).collect();
        new.extend(self.iex.range(self.all_until..).map(|(&t, b)| bar(t, b, scale)));
        new.extend(phases(&today));
        new.extend(&self.today);
        new.retain(|e| e.ts() <= now);
        new.sort_by_key(Event::key);
        let mut out = self.past.clone();
        out.append(&mut new);
        out
    }
}

/// Shares traded on all exchanges for each on `iex`, in the minutes of regular trading that both have, and how many these are.
fn ratio(all: &Minutes, iex: &Minutes) -> (Option<f64>, u32) {
    let mut clock = NyClock::default();
    let (mut a, mut b, mut n) = (0.0, 0.0, 0);
    for (t, x) in iex {
        if let Some(y) = all.get(t).filter(|_| (OPEN..CLOSE).contains(&clock.split(*t).1)) {
            (a, b, n) = (a + y.volume, b + x.volume, n + 1);
        }
    }
    ((b > 0.0).then(|| a / b), n)
}

fn bar(began: Ts, b: &Traded, scale: f64) -> Event {
    let vwap = if b.vwap > 0.0 { b.vwap } else { b.close };
    Event::Bar(Bar { ts: began + MINUTE - 1, sym: 0, open: b.open, low: b.low, high: b.high, close: b.close, vwap, volume: b.volume * scale })
}

fn phases(s: &Session) -> [Event; 3] {
    [(EARLY, Phase::Day), (OPEN, Phase::Open), (s.close, Phase::Close)].map(|(minute, phase)| Event::Phase { ts: s.day.at(minute), phase })
}
