//! The listings as the history has them: what each paper is, how it ended and what a holder was left with after its last bar.
//!
//! What a share could be sold at after its last bar comes first, its first price over the counter (`otc`); then what a filing says holders
//! got (`endings.csv`); then the corporate action that ended it; else an assumption, nothing lost, or everything after a bankruptcy.
use crate::adjust::Cut;
use crate::evidence::{Fail, Fails};
use crate::hand::{Ended, Hand, Outcome};
use crate::kinds::{Kind, Known, Papers, TYPES};
use crate::otc::{Book, End, Price, State};
use crate::securities::{Ending, Listing};
use crate::tickers::SLACK;
use crate::{Res, Sid, Ticker};
use std::collections::{BTreeMap, HashMap, HashSet};
use tl_engine::calendar::Day;

/// A listing with its last bar this many days before the end of the data is still listed.
const LISTED_DAYS: i32 = 14;

/// What the listings need of a stock's bars in the history.
#[derive(Clone, Debug)]
pub struct Traded {
    pub sid: Sid,
    pub first: Day,
    pub last: Day,
    pub last_ticker: Ticker,
    pub last_close: f64,
    /// first and last day under each ticker
    pub tickers: BTreeMap<Ticker, (Day, Day)>,
}

/// What `exit_ret` rests on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ValueFrom {
    OverTheCounter,
    Filing,
    /// the last price stands
    FilingWithoutAmount,
    CorporateAction,
    Assumed,
}

impl ValueFrom {
    pub fn name(self) -> &'static str {
        match self {
            ValueFrom::OverTheCounter => "over the counter",
            ValueFrom::Filing => "filing",
            ValueFrom::FilingWithoutAmount => "filing without an amount",
            ValueFrom::CorporateAction => "corporate action",
            ValueFrom::Assumed => "assumed",
        }
    }
}

/// How a listing ended and what a holder had left.
#[derive(Clone, Debug, PartialEq)]
pub struct Exit {
    pub ending: Ending,
    /// the return after the last bar; `None` for a stock that trades on
    pub ret: Option<f64>,
    pub outcome: Option<Outcome>,
    pub source: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Final {
    pub sid: Sid,
    pub first: Day,
    pub last: Day,
    pub symbol: Option<Ticker>,
    pub name: Option<String>,
    pub kind: Option<Kind>,
    pub cusips: Vec<String>,
    pub exit: Exit,
    pub paper: &'static str,
    pub paper_from: &'static str,
    pub otc: Option<(State, Option<Price>)>,
    pub value_from: Option<ValueFrom>,
}

/// `ending`: as the corporate actions and the bars have it. `said`: what was entered by hand. `ran_on`: the stock traded on, our bars stop.
pub fn exit(ending: Ending, said: Option<&Ended>, ran_on: bool, last_close: f64) -> Res<Exit> {
    let gone = matches!(ending, Ending::Worthless | Ending::ToOtcOrUnknown);
    let said = said.filter(|_| gone);
    let source = said.map(|s| s.source.clone());
    if gone && ran_on {
        return Ok(Exit { ending: Ending::BarsMissing, ret: Some(0.0), outcome: Some(Outcome::Unknown), source });
    }
    let ending = said.and_then(|s| s.ending.as_deref()).map_or(Ok(ending), Ending::parse)?;
    let (ret, usual) = match ending {
        Ending::CashMerger | Ending::StockMerger => (Some(0.0), None),
        Ending::Worthless => (Some(-1.0), Some(Outcome::Assumed)),
        Ending::ToOtcOrUnknown => (Some(0.0), Some(Outcome::Unknown)),
        Ending::Listed | Ending::Renamed | Ending::BarsMissing => (None, None),
    };
    let outcome = said.and_then(|s| s.outcome).or(usual);
    let ret = match outcome {
        Some(Outcome::Cancelled | Outcome::Removed) => Some(-1.0),
        Some(Outcome::Otc) => Some(0.0),
        Some(Outcome::Paid(v)) => Some(v / last_close - 1.0),
        Some(Outcome::Unknown | Outcome::Assumed | Outcome::LastPrice) | None => ret,
    };
    Ok(Exit { ending, ret, outcome, source })
}

/// Is what the share could be sold at after its last bar worth looking for?
fn otc_asked(x: &Exit, paper: &str) -> bool {
    let ended = matches!(x.ending, Ending::Worthless | Ending::ToOtcOrUnknown | Ending::BarsMissing);
    ended && paper == "share" && match x.outcome {
        Some(Outcome::Otc | Outcome::Unknown | Outcome::Assumed | Outcome::Cancelled | Outcome::Removed) => true,
        Some(Outcome::Paid(_) | Outcome::LastPrice) | None => false,
    }
}

fn value_from(x: &Exit) -> Option<ValueFrom> {
    x.ret?;
    Some(match (x.outcome, x.ending) {
        (Some(Outcome::Paid(_) | Outcome::Cancelled | Outcome::Removed), _) => ValueFrom::Filing,
        (Some(Outcome::LastPrice), _) => ValueFrom::FilingWithoutAmount,
        (_, Ending::CashMerger | Ending::StockMerger) => ValueFrom::CorporateAction,
        (Some(Outcome::Otc | Outcome::Unknown | Outcome::Assumed) | None, _) => ValueFrom::Assumed,
    })
}

/// All that is known about the listings before the prices were adjusted.
pub struct Background<'a> {
    pub listings: &'a [Listing],
    pub kinds: &'a HashMap<Sid, Kind>,
    pub cuts: &'a [Cut],
    pub hand: &'a Hand,
    pub fails: &'a Fails,
    pub papers: Papers,
}

impl Background<'_> {
    /// The type the fails files state for the tickers of a stock, by most rows ("plain" when they state none), and the CUSIP with most rows.
    fn described(&self, t: &Traded) -> (Option<String>, Option<String>) {
        let mut by: BTreeMap<&str, i64> = BTreeMap::new();
        let mut most: Option<&Fail> = None;
        for (ticker, (first, last)) in &t.tickers {
            for f in self.fails.get(ticker).into_iter().flatten().filter(|f| f.last.0 >= first.0 - SLACK && f.first.0 <= last.0 + SLACK) {
                *by.entry(self.papers.of_name(&f.name).unwrap_or("plain")).or_default() += f.rows;
                if most.is_none_or(|m| f.rows >= m.rows) {
                    most = Some(f);
                }
            }
        }
        (by.into_iter().max_by_key(|x| x.1).map(|x| x.0.to_string()), most.map(|f| f.cusip.to_string()))
    }

    fn paper(&self, x: &Final, t: &Traded, listed: &HashSet<&str>) -> Res<(&'static str, &'static str)> {
        if self.hand.test_symbols.contains(&x.sid) {
            return Ok(("other", "test symbol of an exchange"));
        }
        if let Some(p) = self.hand.papers.get(&x.sid) {
            return TYPES.into_iter().find(|k| k == p).map(|k| (k, "filing")).ok_or_else(|| format!("{}: unknown type {p}", x.sid));
        }
        let (said, cusip) = self.described(t);
        let cusip = cusip.or_else(|| x.cusips.iter().find(|c| c.len() == 9).cloned());
        let known = Known {
            sid: &x.sid, symbol: x.symbol.as_deref().unwrap_or(""), name: x.name.as_deref().unwrap_or(""), kind: x.kind.unwrap_or(Kind::Unnamed),
            described: said.as_deref(), cusip: cusip.as_deref(),
        };
        Ok(self.papers.paper(&known, listed))
    }

    /// One line per stock of the history, without the prices over the counter.
    pub fn finals(&self, traded: &[Traded], data_end: Day) -> Res<Vec<Final>> {
        let by: HashMap<&Sid, &Listing> = self.listings.iter().map(|l| (&l.sid, l)).collect();
        let was: HashMap<&Sid, &Sid> = self.cuts.iter().flat_map(|c| [(&c.old, &c.was), (&c.new, &c.was)]).filter(|(a, b)| a != b).collect();
        let ended: HashMap<&Sid, Ending> = self.cuts.iter().map(|c| (&c.old, c.ending)).collect();
        let listed: HashSet<&str> = self.listings.iter().map(|l| &*l.symbol).collect();
        let one = |t: &Traded| {
            let mut from = &t.sid; // a listing can be cut more than once
            while let Some(s) = was.get(from) {
                from = s;
            }
            let l = by.get(from);
            let ending = match (ended.get(&t.sid), l.map(|l| l.ending)) {
                (Some(e), _) => *e,
                (None, _) if t.last.0 >= data_end.0 - LISTED_DAYS => Ending::Listed,
                (None, None | Some(Ending::Renamed)) => Ending::ToOtcOrUnknown,
                (None, Some(e)) => e,
            };
            let mut x = Final {
                sid: t.sid.clone(), first: t.first, last: t.last, symbol: l.map(|l| l.symbol.clone()),
                name: l.and_then(|l| l.name.clone()).filter(|_| !ended.contains_key(&t.sid)), // the name is that of the ticker's owner today
                kind: self.kinds.get(from).copied(), cusips: l.map(|l| l.cusips.iter().cloned().collect()).unwrap_or_default(),
                exit: exit(ending, self.hand.endings.get(&t.sid), self.hand.bars_stop.contains(&t.sid), t.last_close)?,
                paper: "share", paper_from: "", otc: None, value_from: None,
            };
            (x.paper, x.paper_from) = self.paper(&x, t, &listed)?;
            x.value_from = value_from(&x.exit);
            Ok(x)
        };
        traded.iter().map(one).collect()
    }
}

/// The ended shares whose price over the counter is looked for, as `otc` asks for them; the numbers are their places in `all`.
pub fn ends(all: &[Final], traded: &[Traded]) -> Vec<(usize, End)> {
    let end = |(i, (x, t)): (usize, (&Final, &Traded))| {
        let e = End { sid: x.sid.clone(), symbol: t.last_ticker.clone(), last: x.last, close: t.last_close, cusips: x.cusips.clone() };
        otc_asked(&x.exit, x.paper).then_some((i, e))
    };
    all.iter().zip(traded).enumerate().filter_map(end).collect()
}

/// Replaces the return after the last bar by that to the first price over the counter, where there is one.
pub fn with_otc(all: &mut [Final], ends: &[(usize, End)], book: &Book, sessions: &[Day], reviewed: &HashMap<Sid, String>) -> Res<()> {
    for (i, e) in ends {
        let x = &mut all[*i];
        let (state, price) = book.first_price(e, sessions, reviewed.get(&e.sid).map(String::as_str))?;
        if let (State::Measured, Some(p)) = (state, &price) {
            x.exit.ret = Some(p.ret);
            x.value_from = Some(ValueFrom::OverTheCounter);
        }
        x.otc = Some((state, price));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn said(outcome: Option<Outcome>, ending: Option<&str>) -> Ended {
        Ended { outcome, ending: ending.map(String::from), source: "raw bars".into() }
    }

    #[test]
    fn a_filing_counts_only_for_a_listing_whose_end_nothing_else_explains() {
        let paid = said(Some(Outcome::Paid(3.0)), None);
        assert_eq!(exit(Ending::ToOtcOrUnknown, Some(&paid), false, 2.0).unwrap().ret, Some(0.5));
        let merged = exit(Ending::CashMerger, Some(&paid), false, 2.0).unwrap();
        assert_eq!((merged.ret, merged.outcome, merged.source), (Some(0.0), None, None));
        assert_eq!(exit(Ending::Listed, Some(&paid), false, 2.0).unwrap().ret, None);
    }

    #[test]
    fn a_bankruptcy_loses_everything_unless_something_says_otherwise() {
        assert_eq!(exit(Ending::Worthless, None, false, 2.0).unwrap().ret, Some(-1.0));
        assert_eq!(exit(Ending::Worthless, Some(&said(Some(Outcome::Otc), None)), false, 2.0).unwrap().ret, Some(0.0));
        let merged = exit(Ending::Worthless, Some(&said(None, Some("cash_merger"))), false, 2.0).unwrap();
        assert_eq!((merged.ending, merged.ret), (Ending::CashMerger, Some(0.0)));
    }

    #[test]
    fn missing_bars_are_no_end() {
        let x = exit(Ending::ToOtcOrUnknown, None, true, 2.0).unwrap();
        assert_eq!((x.ending, x.ret, x.outcome), (Ending::BarsMissing, Some(0.0), Some(Outcome::Unknown)));
        assert_eq!(exit(Ending::Listed, None, true, 2.0).unwrap().ending, Ending::Listed);
    }
}
