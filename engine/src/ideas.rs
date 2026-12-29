//! A first look at an idea: one strategy in many settings over years of minute bars, without an account. **Not a verdict**: the tick engine gives that.
//!
//! The strategy, the clock, the feed and the market are those of every other run, so an idea that holds up here goes on to ticks or a delayed book as it is.
//! What makes it quick: bars instead of ticks, all settings of a stock in one pass, the stocks side by side.
//! Each stock is its own run: a strategy that chooses between stocks does not belong here.
//! Costs are in the prices (`BarRule::market`), so each cost is a lane of its own.
use crate::barfeed::{BarFeed, Permit, Sources, Watched};
use crate::calendar::{Day, NyClock, Session};
use crate::engine::{run_bars, Lane};
use crate::history::Stock;
use crate::replay::Res;
use crate::table::{dates, numbers, times, words, write};
use crate::types::*;
use rayon::prelude::*;
use std::path::Path;

/// From nothing held to nothing held, or to the other side.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Trip {
    pub sym: SymId,
    /// `Buy`: held long.
    pub side: Side,
    pub shares: u32,
    /// Of the first and the last fill. A fill on a bar carries the end of its minute.
    pub opened: Ts,
    pub closed: Ts,
    /// Average prices.
    pub entry: f64,
    pub exit: f64,
}

impl Trip {
    /// Gained on the dollars of the entry.
    pub fn gain(&self) -> f64 {
        match self.side {
            Side::Buy => self.exit / self.entry - 1.0,
            Side::Sell => 1.0 - self.exit / self.entry,
        }
    }
}

/// Shares held in one name while it is not flat.
#[derive(Clone, Copy)]
struct Open {
    side: Side,
    opened: Ts,
    bought: (u32, f64),
    sold: (u32, f64),
}

/// The fills of one name in order, made into trips. An error where something was held over a night: a split would not be seen here.
pub fn trips(fills: &[Fill]) -> Res<Vec<Trip>> {
    let mut out = Vec::new();
    let mut open: Option<Open> = None;
    let mut clock = NyClock::default();
    for f in fills {
        let mut left = f.qty;
        while left > 0 {
            let o = open.get_or_insert(Open { side: f.side, opened: f.ts, bought: (0, 0.0), sold: (0, 0.0) });
            let held = o.bought.0.abs_diff(o.sold.0);
            let n = if f.side == o.side { left } else { left.min(held) };
            let part = if f.side == Side::Buy { &mut o.bought } else { &mut o.sold };
            *part = (part.0 + n, part.1 + n as f64 * f.price);
            left -= n;
            let o = *o;
            if o.bought.0 == o.sold.0 {
                if clock.split(o.opened).0 != clock.split(f.ts).0 {
                    return Err(format!("held over a night until {}", clock.split(f.ts).0));
                }
                let price = |p: (u32, f64)| p.1 / p.0 as f64;
                let (entry, exit) = if o.side == Side::Buy { (price(o.bought), price(o.sold)) } else { (price(o.sold), price(o.bought)) };
                out.push(Trip { sym: f.sym, side: o.side, shares: o.bought.0, opened: o.opened, closed: f.ts, entry, exit });
                open = None;
            }
        }
    }
    open.map_or(Ok(out), |o| Err(format!("still held at the end, since {}", clock.split(o.opened).0)))
}

/// A row for each trip: ticker, variant, half the spread in hundredths of a percent.
pub fn write_trips(path: &Path, rows: &[(&str, &str, f64, Trip)]) -> Res<()> {
    let (mut clock, r) = (NyClock::default(), || rows.iter());
    write(path, vec![
        ("ticker", words(r().map(|x| x.0.into()))),
        ("variant", words(r().map(|x| x.1.into()))),
        ("cost", numbers(r().map(|x| x.2))),
        ("date", dates(r().map(|x| clock.split(x.3.opened).0))),
        ("side", words(r().map(|x| format!("{:?}", x.3.side)))),
        ("shares", numbers(r().map(|x| x.3.shares as f64))),
        ("opened", times(r().map(|x| x.3.opened))),
        ("closed", times(r().map(|x| x.3.closed))),
        ("entry", numbers(r().map(|x| x.3.entry))),
        ("exit", numbers(r().map(|x| x.3.exit))),
        ("gain", numbers(r().map(|x| x.3.gain()))),
    ])
}

pub struct Period<'a> {
    pub sessions: &'a [Session],
    pub first: Day,
    pub last: Day,
}

/// Bars read, and by lane the trips and the orders that were not filled whole.
pub struct Looked {
    pub bars: u64,
    pub no_bars: usize,
    pub lanes: Vec<(Vec<Trip>, usize)>,
}

/// Every stock through the lanes that `lanes` makes for it.
pub fn look(bars: &Path, stocks: Vec<(String, Stock)>, p: &Period, lanes: impl Fn(&str) -> Vec<(Lane, BarRule)> + Sync) -> Res<Vec<Looked>> {
    stocks.into_par_iter().map(|(ticker, stock)| one(bars, ticker.clone(), stock, p, lanes(&ticker)).map_err(|e| format!("{ticker}: {e}"))).collect()
}

fn one(bars: &Path, ticker: String, stock: Stock, p: &Period, lanes: Vec<(Lane, BarRule)>) -> Res<Looked> {
    let names = [Name { symbol: ticker.clone(), t_active: Ts::MIN }];
    let from = Sources { bars: bars.into(), quotes: None, halts: None };
    let watched = vec![Watched { sid: ticker, stock, spans: vec![(p.first, p.last)] }];
    let mut feed = BarFeed::open(from, watched, p.sessions, p.first, p.last, Permit::Backtest)?;
    let r = run_bars(&mut feed, &names, lanes, p.first.at(0), Day(p.last.0 + 1).at(0));
    let lanes = r.lanes.iter().map(|l| {
        let short = l.orders.iter().filter(|o| o.filled < o.order.qty && !matches!(o.done, Done::Cancelled | Done::NothingLeft)).count();
        Ok((trips(&l.fills).map_err(|e| format!("{}: {e}", l.name))?, short))
    });
    Ok(Looked { bars: r.counts.bars, no_bars: feed.gaps().no_bars.len(), lanes: lanes.collect::<Res<_>>()? })
}

/// What the trips of a lane come to, in hundredths of a percent a trip.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Summary {
    pub trips: usize,
    pub mean: f64,
    pub median: f64,
    /// Mean without the best hundredth of the trips (at least one).
    pub without_best: f64,
    pub won: f64,
    /// Of the sums by day against nothing.
    pub t: f64,
    /// (year, trips, mean)
    pub years: Vec<(i32, usize, f64)>,
}

pub fn summary(trips: &[Trip]) -> Summary {
    if trips.is_empty() {
        return Summary::default();
    }
    let mean = |x: &[f64]| x.iter().sum::<f64>() / x.len().max(1) as f64;
    let mut clock = NyClock::default();
    let mut days: std::collections::BTreeMap<Day, Vec<f64>> = Default::default();
    for t in trips {
        days.entry(clock.split(t.opened).0).or_default().push(t.gain() * 1e4);
    }
    let mut years: std::collections::BTreeMap<i32, Vec<f64>> = Default::default();
    for (d, x) in &days {
        years.entry(d.ymd().0).or_default().extend(x);
    }
    let mut all: Vec<f64> = days.values().flatten().copied().collect();
    all.sort_by(f64::total_cmp);
    let n = all.len();
    let sums: Vec<f64> = days.values().map(|x| x.iter().sum()).collect();
    let (m, k) = (mean(&sums), sums.len() as f64);
    let var = sums.iter().map(|x| (x - m).powi(2)).sum::<f64>() / (k - 1.0);
    Summary {
        trips: n,
        mean: mean(&all),
        median: (all[(n - 1) / 2] + all[n / 2]) / 2.0,
        without_best: mean(&all[..n - (n / 100).max(1)]),
        won: all.iter().filter(|x| **x > 0.0).count() as f64 / n as f64,
        t: m / (var / k).sqrt(),
        years: years.into_iter().map(|(y, x)| (y, x.len(), mean(&x))).collect(),
    }
}
