//! Listings: which bars of a ticker belong to one company, and how a listing ended.
//!
//! A gap of more than `GAP` sessions in a ticker's bars starts a new listing when the corporate actions show another company (an
//! action that ends the ticker or gives it away, CUSIPs of another issuer), or without such proof when it is longer than
//! `LONG_GAP`. A listing whose last bar is `LISTED_WITHIN` sessions before the end of the data or later is still listed; else the
//! nearest action that ends a ticker decides, and with none the ending stays `ToOtcOrUnknown`. One whose last bar is also a
//! bar of another ticker that trades on was renamed: Alpaca serves a company's whole history under its newest ticker.
use crate::actions::{issued, Action, Kind};
use crate::store::{Bars, Row};
use crate::{Res, Sid, Ticker};
use std::collections::{BTreeSet, HashMap};
use tl_engine::calendar::Day;

const GAP: usize = 40;
const LONG_GAP: usize = 120;
const LISTED_WITHIN: usize = 10;
/// Delisted by Nasdaq from 2018-08 to 2020-01, the same company after it.
const SAME_COMPANY: [&str; 1] = ["SMCI"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ending {
    Listed,
    CashMerger,
    StockMerger,
    Renamed,
    Worthless,
    ToOtcOrUnknown,
    BarsMissing,
}

impl Ending {
    pub fn name(self) -> &'static str {
        match self {
            Ending::Listed => "listed",
            Ending::CashMerger => "cash_merger",
            Ending::StockMerger => "stock_merger",
            Ending::Renamed => "renamed",
            Ending::Worthless => "worthless",
            Ending::ToOtcOrUnknown => "to_otc_or_unknown",
            Ending::BarsMissing => "bars_missing",
        }
    }
    pub fn parse(s: &str) -> Res<Ending> {
        [Ending::Listed, Ending::CashMerger, Ending::StockMerger, Ending::Renamed, Ending::Worthless, Ending::ToOtcOrUnknown, Ending::BarsMissing]
            .into_iter()
            .find(|e| e.name() == s)
            .ok_or_else(|| format!("unknown ending {s}"))
    }
}

/// What an ending rests on.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Proof {
    #[default]
    None,
    Action { kind: Kind, day: Day, id: Option<Ticker>, rate: Option<f64>, cash: Option<f64> },
    SameBars,
    ByHand,
    AsOfBars,
}

#[derive(Clone, Debug)]
pub struct Listing {
    pub sid: Sid,
    pub symbol: Ticker,
    pub first: Day,
    pub last: Day,
    pub bars: usize,
    pub last_close: f64,
    pub last_volume: f64,
    pub cusips: BTreeSet<String>,
    pub name: Option<String>,
    pub exchange: Option<String>,
    pub status: Option<String>,
    pub ending: Ending,
    pub successor: Option<Ticker>,
    pub proof: Proof,
}

/// A name in the source's list of assets.
#[derive(Clone, Debug, Default)]
pub struct Asset {
    pub name: Option<String>,
    pub exchange: Option<String>,
    pub status: Option<String>,
    /// The day of an older list, for a ticker that has left the list since.
    pub seen: Option<Day>,
}

/// An action that ends a ticker.
#[derive(Clone, Debug)]
struct End {
    kind: Kind,
    day: Day,
    id: Option<Ticker>,
    ending: Ending,
    successor: Option<Ticker>,
    rate: Option<f64>,
    cash: Option<f64>,
    /// days before and after the last bar in which it is accepted
    within: (i32, i32),
    priority: u8,
}

/// The actions that end, start or name a ticker, by ticker.
pub struct Changes {
    ends: HashMap<Ticker, Vec<End>>,
    worthless: HashMap<Ticker, Vec<End>>,
    starts: HashMap<Ticker, Vec<Day>>,
    cusips: HashMap<Ticker, Vec<(Day, Ticker)>>,
}

const ENDING_KINDS: [Kind; 9] = [
    Kind::CashMerger, Kind::StockMerger, Kind::StockAndCashMerger, Kind::NameChange, Kind::UnitSplit, Kind::ReverseSplit, Kind::ForwardSplit,
    Kind::Redemption, Kind::WorthlessRemoval,
];

fn filled(x: &Option<Ticker>) -> Option<Ticker> {
    x.clone().filter(|x| !x.is_empty())
}

/// (ticker, its CUSIP, the end) when the action ends a ticker.
fn end_of(a: &Action) -> Option<(Ticker, Option<Ticker>, End)> {
    let (symbol, cusip, successor) = match a.kind {
        Kind::CashMerger | Kind::StockMerger | Kind::StockAndCashMerger => (&a.acquiree_symbol, &a.acquiree_cusip, &a.acquirer_symbol),
        Kind::NameChange | Kind::UnitSplit => (&a.old_symbol, &a.old_cusip, &a.new_symbol),
        Kind::ReverseSplit | Kind::ForwardSplit => {
            if filled(&a.new_symbol).is_none() || a.new_symbol == a.symbol {
                return None;
            }
            (&a.symbol, &a.old_cusip, &a.new_symbol)
        }
        Kind::Redemption | Kind::WorthlessRemoval => (&a.symbol, &a.cusip, &None),
        Kind::CashDividend | Kind::StockDividend | Kind::SpinOff | Kind::Other => return None,
    };
    let (ending, within, priority) = match a.kind {
        Kind::CashMerger => (Ending::CashMerger, (10, 90), 0),
        Kind::StockMerger | Kind::StockAndCashMerger => (Ending::StockMerger, (10, 90), 0),
        Kind::Redemption => (Ending::CashMerger, (10, 180), 2),
        Kind::WorthlessRemoval => (Ending::Worthless, (10, 1100), 3),
        _ => (Ending::Renamed, (10, 45), 1),
    };
    let rate = match a.kind {
        Kind::CashMerger | Kind::Redemption => a.rate,
        Kind::StockMerger | Kind::StockAndCashMerger => a.acquirer_rate.zip(a.acquiree_rate.filter(|r| *r != 0.0)).map(|(x, y)| x / y),
        _ => None,
    };
    let cash = if a.kind == Kind::StockAndCashMerger { a.cash_rate } else { None };
    let end = End { kind: a.kind, day: a.day()?, id: a.id.clone(), ending, successor: filled(successor), rate, cash, within, priority };
    Some((symbol.clone().unwrap_or_else(|| "".into()), filled(cusip), end))
}

/// A plain ticker or share class: letters, or letters, a dot and letters.
pub fn plain_ticker(s: &str) -> bool {
    let letters = |x: &str| !x.is_empty() && x.bytes().all(|b| b.is_ascii_uppercase());
    match s.split_once('.') {
        None => letters(s),
        Some((a, b)) => letters(a) && letters(b),
    }
}

impl Changes {
    pub fn new(actions: &[Action]) -> Changes {
        let mut c = Changes { ends: HashMap::new(), worthless: HashMap::new(), starts: HashMap::new(), cusips: HashMap::new() };
        for kind in ENDING_KINDS {
            for (symbol, cusip, end) in actions.iter().filter(|a| a.kind == kind).filter_map(end_of) {
                if let (Kind::WorthlessRemoval, Some(q)) = (kind, cusip) {
                    c.worthless.entry(q).or_default().push(end.clone());
                }
                c.ends.entry(symbol).or_default().push(end);
            }
        }
        for a in actions {
            let Some(day) = a.day() else { continue };
            if let (Kind::NameChange | Kind::UnitSplit | Kind::SpinOff, Some(s)) = (a.kind, &a.new_symbol) {
                c.starts.entry(issued(s)).or_default().push(day);
            }
            for (s, q) in [
                (&a.symbol, &a.cusip), (&a.old_symbol, &a.old_cusip), (&a.new_symbol, &a.new_cusip), (&a.acquiree_symbol, &a.acquiree_cusip),
                (&a.acquirer_symbol, &a.acquirer_cusip), (&a.source_symbol, &a.source_cusip), (&a.alternate_symbol, &a.alternate_cusip),
            ] {
                if let (Some(s), Some(q)) = (s, q) {
                    if q.chars().count() == 9 && plain_ticker(s) {
                        c.cusips.entry(s.clone()).or_default().push((day, q.clone()));
                    }
                }
            }
        }
        c
    }

    fn issuers(&self, t: &Ticker, from: Day, to: Day) -> BTreeSet<&str> {
        self.cusips.get(t).into_iter().flatten().filter(|(d, _)| *d >= from && *d <= to).filter_map(|(_, q)| q.get(..6)).collect()
    }

    /// Does something show that the bars after a gap are another company's?
    fn another_company(&self, t: &Ticker, before: &Part, after: &Part) -> bool {
        let (lo, hi) = (Day(before.last.0 - 5), Day(after.first.0 + 5));
        if self.ends.get(t).is_some_and(|v| v.iter().any(|e| e.day >= lo && e.day <= hi)) {
            return true;
        }
        if self.starts.get(t).is_some_and(|v| v.iter().any(|d| *d > before.last && *d <= hi)) {
            return true;
        }
        let b = self.issuers(t, Day(before.first.0 - 30), Day(before.last.0 + 5));
        let a = self.issuers(t, Day(after.first.0 - 5), Day(after.last.0 + 30));
        !b.is_empty() && !a.is_empty() && b.is_disjoint(&a)
    }

    /// Settles how a listing ended, from its last day, ticker and CUSIPs.
    pub fn settle(&self, l: &mut Listing, sessions: &[Day]) {
        let at = |d: Day| sessions.partition_point(|x| *x < d);
        l.successor = None;
        l.proof = Proof::None;
        if sessions.len() - 1 <= at(l.last) + LISTED_WITHIN {
            l.ending = Ending::Listed;
            return;
        }
        l.ending = Ending::ToOtcOrUnknown;
        let mut seen: Vec<&Option<Ticker>> = Vec::new();
        let mut best: Option<((i32, u8), &End)> = None;
        let by_cusip = l.cusips.iter().filter_map(|q| self.worthless.get(q.as_str()));
        for e in self.ends.get(&l.symbol).into_iter().chain(by_cusip).flatten() {
            if seen.contains(&&e.id) {
                continue;
            }
            seen.push(&e.id);
            let after = e.day.0 - l.last.0;
            let rank = (after.abs(), e.priority);
            if after >= -e.within.0 && after <= e.within.1 && best.as_ref().is_none_or(|b| rank < b.0) {
                best = Some((rank, e));
            }
        }
        if let Some((_, e)) = best {
            l.ending = e.ending;
            l.successor = e.successor.clone();
            l.proof = Proof::Action { kind: e.kind, day: e.day, id: e.id.clone(), rate: e.rate, cash: e.cash };
        }
    }
}

/// Bars of a ticker without a long gap.
struct Part {
    first: Day,
    last: Day,
    rows: std::ops::Range<Row>,
}

fn parts(bars: &Bars, t: &Ticker, sessions: &[Day]) -> Vec<Part> {
    let r = bars.rows(t);
    let days = &bars.day[r.start as usize..r.end as usize];
    let at = |d: Day| sessions.partition_point(|x| *x < d);
    let mut out: Vec<Part> = Vec::new();
    let mut from = 0;
    for i in 1..=days.len() {
        // more than GAP sessions are at least as many calendar days: most rows need no search
        if i == days.len() || (days[i].0 - days[i - 1].0 > GAP as i32 && at(days[i]) - at(days[i - 1]) > GAP) {
            out.push(Part { first: days[from], last: days[i - 1], rows: r.start + from as Row..r.start + i as Row });
            from = i;
        }
    }
    out
}

/// The listings of every ticker, sorted by ticker and first day.
pub fn listings(bars: &Bars, changes: &Changes, assets: &HashMap<Ticker, Asset>, sessions: &[Day]) -> Vec<Listing> {
    let at = |d: Day| sessions.partition_point(|x| *x < d);
    let mut out: Vec<Listing> = Vec::new();
    for t in bars.of.keys() {
        let mut joined: Vec<Vec<Part>> = Vec::new();
        for p in parts(bars, t, sessions) {
            match joined.last_mut().and_then(|v| v.last().map(|b| SAME_COMPANY.contains(&&**t) || !(changes.another_company(t, b, &p) || at(p.first) - at(b.last) - 1 > LONG_GAP))) {
                Some(true) => joined.last_mut().into_iter().for_each(|v| v.push(Part { first: p.first, last: p.last, rows: p.rows.clone() })),
                Some(false) | None => joined.push(vec![p]),
            }
        }
        let n = joined.len();
        let year = |p: &[Part]| p[0].first.ymd().0;
        let years: Vec<i32> = joined.iter().map(|p| year(p)).collect();
        for (k, p) in joined.iter().enumerate() {
            let (first, end) = (p[0].first, &p[p.len() - 1]);
            let twice = years.iter().filter(|y| **y == years[k]).count() > 1;
            let sid = if n == 1 { t.clone() } else if twice { format!("{t}@{}", first.month()).into() } else { format!("{t}@{}", years[k]).into() };
            let latest = k + 1 == n;
            let asset = if latest { assets.get(t) } else { assets.get(&*format!("{t}_DELISTED")) };
            let asset = asset.filter(|a| a.seen.is_none_or(|s| s >= first)); // an older list says nothing about a company that came later
            let cusips = changes.cusips.get(t).into_iter().flatten().filter(|(d, _)| d.0 >= first.0 - 30 && d.0 <= end.last.0 + 90);
            let mut l = Listing {
                sid, symbol: t.clone(), first, last: end.last, bars: p.iter().map(|x| x.rows.len()).sum(), last_close: bars.close[end.rows.end as usize - 1],
                last_volume: bars.volume[end.rows.end as usize - 1], cusips: cusips.map(|(_, q)| q.to_string()).collect(),
                name: asset.and_then(|a| a.name.clone()).filter(|x| !x.is_empty()), exchange: asset.filter(|_| latest).and_then(|a| a.exchange.clone()),
                status: asset.filter(|_| latest).and_then(|a| a.status.clone()), ending: Ending::ToOtcOrUnknown, successor: None, proof: Proof::None,
            };
            changes.settle(&mut l, sessions);
            out.push(l);
        }
    }
    same_bars(&mut out, bars);
    out
}

/// `Renamed` for a listing without a known end whose last bar is also a bar of another ticker that trades on after it.
fn same_bars(all: &mut [Listing], bars: &Bars) {
    let key = |d: Day, close: f64, volume: f64| (d, close.to_bits(), volume.to_bits());
    let mut open: HashMap<_, Vec<usize>> = HashMap::new();
    for (i, l) in all.iter().enumerate().filter(|(_, l)| l.ending == Ending::ToOtcOrUnknown) {
        open.entry(key(l.last, l.last_close, l.last_volume)).or_default().push(i);
    }
    let days: std::collections::HashSet<Day> = open.keys().map(|k| k.0).collect();
    let mut spans: HashMap<Ticker, Vec<(Day, Day)>> = HashMap::new();
    for l in all.iter() {
        spans.entry(l.symbol.clone()).or_default().push((l.first, l.last));
    }
    let mut best: HashMap<usize, ((Day, usize), Ticker)> = HashMap::new();
    for (t, r) in &bars.of {
        for i in r.clone().map(|i| i as usize).filter(|i| days.contains(&bars.day[*i])) {
            let d = bars.day[i];
            let Some(hits) = open.get(&key(d, bars.close[i], bars.volume[i])) else { continue };
            let goes_on = spans[t].iter().find(|(a, z)| *a <= d && z.0 > d.0 + 5);
            for &k in hits.iter().filter(|k| all[**k].symbol != *t) {
                if let Some((_, z)) = goes_on {
                    let rank = (*z, bars.order[t]);
                    if best.get(&k).is_none_or(|b| rank > b.0) {
                        best.insert(k, (rank, t.clone()));
                    }
                }
            }
        }
    }
    for (k, (_, t)) in best {
        (all[k].ending, all[k].successor, all[k].proof) = (Ending::Renamed, Some(t), Proof::SameBars);
    }
}
