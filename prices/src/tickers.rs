//! The tickers a stock carried. The source files a company's whole history under its newest ticker, but lists an action under the
//! ticker of that day: a lookup by the ticker of the bars would miss every action from before a change, and find those of
//! another company that had the ticker earlier.
use crate::actions::{issued, Action, Kind};
use crate::Ticker;
use std::collections::HashMap;
use tl_engine::calendar::Day;

/// Days by which an action may be listed under the ticker of before or after.
pub const SLACK: i32 = 5;
/// Tickers followed back or forward for one stock.
const MAX_LINKS: usize = 12;
const LONG_AGO: Day = Day(-25_567); // 1900-01-01

/// How a change of ticker is known; of two within `3 * SLACK` days the earlier one stays, on one day the first here.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Known {
    Listed,
    WithSplit,
    SameBars,
    ByHand,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Link {
    pub old: Ticker,
    pub new: Ticker,
    pub day: Day,
    pub known: Known,
}

/// The changes of ticker that the corporate actions list.
fn listed_links(actions: &[Action]) -> Vec<Link> {
    let link = |a: &Action| {
        let (old, new, day, known) = match a.kind {
            Kind::NameChange => (&a.old_symbol, &a.new_symbol, a.process, Known::Listed),
            Kind::ForwardSplit | Kind::ReverseSplit => (&a.symbol, &a.new_symbol, a.ex, Known::WithSplit),
            _ => return None,
        };
        Some(Link { old: old.clone()?, new: new.clone()?, day: day?, known })
    };
    actions.iter().filter_map(link).collect()
}

/// Every change of ticker once, by old and new ticker and day. `more`: those the corporate actions do not list.
pub fn changes(actions: &[Action], more: Vec<Link>) -> Vec<Link> {
    let mut x = more;
    x.extend(listed_links(actions));
    x.retain(|l| !l.old.is_empty() && !l.new.is_empty());
    for l in &mut x {
        (l.old, l.new) = (issued(&l.old), issued(&l.new));
    }
    x.retain(|l| l.old != l.new);
    x.sort();
    let near = |a: &Link, b: &Link| a.old == b.old && a.new == b.new && b.day.0 - a.day.0 <= 3 * SLACK;
    let keep: Vec<bool> = (0..x.len()).map(|i| i == 0 || !near(&x[i - 1], &x[i])).collect();
    let mut kept = keep.iter();
    x.retain(|_| *kept.next().unwrap_or(&true));
    x
}

/// A stretch of days on which a stock had a ticker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Span {
    pub from: Day,
    pub to: Day,
    pub ticker: Ticker,
}

/// Bars of one stock filed under one ticker, from the first to the last.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Run {
    pub ticker: Ticker,
    pub first: Day,
    pub last: Day,
}

/// One entry per stretch of bars filed under one ticker.
pub fn runs(tickers: &[Ticker], days: &[Day]) -> Vec<Run> {
    let mut out: Vec<Run> = Vec::new();
    for (t, d) in tickers.iter().zip(days) {
        match out.last_mut() {
            Some(r) if r.ticker == *t => r.last = *d,
            _ => out.push(Run { ticker: t.clone(), first: *d, last: *d }),
        }
    }
    out
}

#[derive(Default)]
pub struct TickerHistory {
    back: HashMap<Ticker, Vec<(Day, Ticker)>>,
    forward: HashMap<Ticker, Vec<(Day, Ticker)>>,
}

impl TickerHistory {
    /// `more`: changes the corporate actions do not list.
    pub fn new(actions: &[Action], more: Vec<Link>) -> TickerHistory {
        let mut x = changes(actions, more);
        x.sort_by_key(|l| l.day);
        let mut h = TickerHistory::default();
        for l in x {
            h.back.entry(l.new.clone()).or_default().push((l.day, l.old.clone()));
            h.forward.entry(l.old).or_default().push((l.day, l.new));
        }
        h
    }

    /// The tickers, newest first, of a stock whose bars `first` to `last` are filed under `ticker`.
    pub fn spans(&self, ticker: &Ticker, first: Day, last: Day) -> Vec<Span> {
        let (mut out, mut cur, mut hi) = (Vec::new(), ticker.clone(), Day(last.0 + 2 * SLACK));
        for _ in 0..MAX_LINKS {
            let Some((d, old)) = self.back.get(&cur).and_then(|v| v.iter().rev().find(|(d, _)| first < *d && *d <= hi)) else { break };
            out.push(Span { from: *d, to: hi, ticker: std::mem::replace(&mut cur, old.clone()) });
            hi = *d;
        }
        out.push(Span { from: LONG_AGO, to: hi, ticker: cur });
        out
    }

    /// The ticker under which the bars of the stock that was `ticker` on a day are filed today.
    pub fn now(&self, ticker: &Ticker, day: Day) -> Ticker {
        let (mut cur, mut t) = (ticker.clone(), day);
        for _ in 0..MAX_LINKS {
            let Some((d, new)) = self.forward.get(&cur).and_then(|v| v.iter().find(|(d, _)| *d >= t)) else { break };
            (t, cur) = (*d, new.clone());
        }
        cur
    }

    /// Every ticker that leads to one of `tickers`, whatever the order of the changes.
    pub fn linked(&self, tickers: &[Ticker], first: Day) -> Vec<Ticker> {
        let mut seen: Vec<Ticker> = Vec::new();
        for t in tickers {
            if !seen.contains(t) {
                seen.push(t.clone());
            }
        }
        let mut todo = tickers.to_vec();
        while seen.len() < MAX_LINKS {
            let Some(t) = todo.pop() else { break };
            for (d, old) in self.back.get(&t).into_iter().flatten() {
                if *d > first && !seen.contains(old) {
                    seen.push(old.clone());
                    todo.push(old.clone());
                }
            }
        }
        seen
    }

    /// Did the company that had the ticker change to another one within `SLACK` days?
    pub fn left(&self, ticker: &Ticker, day: Day) -> bool {
        self.forward.get(ticker).is_some_and(|v| v.iter().any(|(d, _)| (d.0 - day.0).abs() <= SLACK))
    }
}
