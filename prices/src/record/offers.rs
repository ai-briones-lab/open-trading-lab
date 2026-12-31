//! What the broker offers: the stocks it trades and lends (Alpaca's list), and the shares to borrow with their yearly fee (Interactive Brokers' public list).
//! Neither can be asked for again later.
use super::changes::Row;
use crate::columns::{count_col, number_col, text_col, Table};
use crate::download::{Utc, SECOND};
use crate::{Res, Ticker};
use arrow_array::{ArrayRef, BooleanArray};
use std::sync::Arc;
use tl_engine::calendar::Day;

#[derive(Clone, Debug, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct Asset {
    pub symbol: Ticker,
    pub exchange: Option<String>,
    #[serde(default)]
    pub tradable: bool,
    #[serde(default)]
    pub shortable: bool,
    #[serde(default)]
    pub easy_to_borrow: bool,
    pub borrow_status: Option<String>,
    #[serde(default)]
    pub marginable: bool,
    #[serde(default)]
    pub fractionable: bool,
    pub name: Option<String>,
}

impl Asset {
    /// Its minutes are asked for.
    pub fn watched(&self) -> bool {
        self.tradable && self.exchange.as_deref() != Some("OTC")
    }
}

pub fn assets(text: &str) -> Res<Vec<Asset>> {
    serde_json::from_str(text).map_err(|x| format!("the list of assets cannot be read: {x}"))
}

impl Row for Asset {
    const LIST: &'static str = "assets";
    type Key = Ticker;
    fn key(&self) -> Ticker {
        self.symbol.clone()
    }
    fn columns(rows: &[&Asset]) -> Vec<(&'static str, ArrayRef)> {
        let flag = |f: fn(&Asset) -> bool| Arc::new(BooleanArray::from_iter(rows.iter().map(|r| Some(f(r))))) as ArrayRef;
        let text = |f: fn(&Asset) -> Option<&str>| text_col(rows.iter().map(|r| f(r)));
        vec![
            ("symbol", text(|r| Some(&*r.symbol))), ("exchange", text(|r| r.exchange.as_deref())), ("tradable", flag(|r| r.tradable)), ("shortable", flag(|r| r.shortable)),
            ("easy_to_borrow", flag(|r| r.easy_to_borrow)), ("borrow_status", text(|r| r.borrow_status.as_deref())), ("marginable", flag(|r| r.marginable)),
            ("fractionable", flag(|r| r.fractionable)), ("name", text(|r| r.name.as_deref())),
        ]
    }
    fn read(t: &Table) -> Res<Vec<Asset>> {
        let (symbol, exchange, status, name) = (t.text("symbol")?, t.text("exchange")?, t.text("borrow_status")?, t.text("name")?);
        let flags = ["tradable", "shortable", "easy_to_borrow", "marginable", "fractionable"].map(|c| t.flag(c));
        let [tradable, shortable, easy, margin, parts] = flags;
        let (tradable, shortable, easy, margin, parts) = (tradable?, shortable?, easy?, margin?, parts?);
        let one = |i: usize| {
            let (words, yes) = (|x: &Vec<Option<Ticker>>| x[i].as_deref().map(String::from), |x: &Vec<Option<bool>>| x[i] == Some(true));
            Ok(Asset {
                symbol: symbol[i].clone().ok_or("an asset without a symbol")?, exchange: words(&exchange), tradable: yes(&tradable), shortable: yes(&shortable),
                easy_to_borrow: yes(&easy), borrow_status: words(&status), marginable: yes(&margin), fractionable: yes(&parts), name: words(&name),
            })
        };
        (0..symbol.len()).map(one).collect()
    }
}

/// Shares of one paper to borrow. One that is not in the list was not offered.
#[derive(Clone, Debug, PartialEq)]
pub struct Loan {
    pub symbol: Ticker,
    /// The broker's number of the paper.
    pub con: i64,
    /// Both in percent a year.
    pub rebate: Option<f64>,
    pub fee: Option<f64>,
    /// At most 10,000,000 is said.
    pub available: i64,
}

const FEWEST: usize = 5000;

/// The file `usa.txt` and the time it states. One that is cut off, or no longer looks as it did, is refused.
pub fn loans(text: &str) -> Res<(Utc, Vec<Loan>)> {
    let lines: Vec<&str> = text.lines().collect();
    let [first, head, rows @ .., end] = lines.as_slice() else { return Err("the list of loans is empty".into()) };
    let (Some(first), Some(end)) = (first.strip_prefix("#BOF|"), end.strip_prefix("#EOF|")) else { return Err("the list of loans is cut off".into()) };
    let said = end.split('|').next().and_then(|n| n.parse::<usize>().ok());
    if said != Some(rows.len()) {
        return Err(format!("the list of loans has {} rows and says {end}", rows.len()));
    }
    let names: Vec<&str> = head.trim_start_matches('#').split('|').collect();
    let at = |c: &str| names.iter().position(|n| *n == c).ok_or_else(|| format!("the list of loans has no column {c}"));
    let (cur, sym, con, rebate, fee, available) = (at("CUR")?, at("SYM")?, at("CON")?, at("REBATERATE")?, at("FEERATE")?, at("AVAILABLE")?);
    let mut out = Vec::new();
    for r in rows.iter().map(|r| r.split('|').collect::<Vec<_>>()) {
        let v = |i: usize| r.get(i).copied().ok_or_else(|| format!("a row of the list of loans is short: {r:?}"));
        let whole = |i: usize| v(i)?.trim_start_matches('>').parse::<i64>().map_err(|_| format!("the list of loans: not a number in {r:?}"));
        if v(cur)? == "USD" {
            // a rate that is not a number ("NA") is not stated
            out.push(Loan { symbol: v(sym)?.into(), con: whole(con)?, rebate: v(rebate)?.trim().parse().ok(), fee: v(fee)?.trim().parse().ok(), available: whole(available)? });
        }
    }
    if out.len() < FEWEST {
        return Err(format!("only {} rows in the list of loans", out.len()));
    }
    Ok((stamp(first)?, out))
}

/// `2026.12.28|08:06:49|...`, New York time.
fn stamp(s: &str) -> Res<Utc> {
    let wrong = || format!("the list of loans has the time {s:?}");
    let [day, time] = s.split('|').take(2).collect::<Vec<_>>()[..] else { return Err(wrong()) };
    let x: Vec<i64> = time.split(':').map(|x| x.parse().map_err(|_| wrong())).collect::<Res<_>>()?;
    let [h, m, s] = x[..] else { return Err(wrong()) };
    Ok(Utc(Day::parse(&day.replace('.', "-"))?.at(h * 60 + m) + s * SECOND))
}

impl Row for Loan {
    const LIST: &'static str = "loans";
    type Key = i64;
    fn key(&self) -> i64 {
        self.con
    }
    fn columns(rows: &[&Loan]) -> Vec<(&'static str, ArrayRef)> {
        vec![
            ("symbol", text_col(rows.iter().map(|r| Some(&*r.symbol)))), ("con", count_col(rows.iter().map(|r| r.con))), ("rebate", number_col(rows.iter().map(|r| r.rebate))),
            ("fee", number_col(rows.iter().map(|r| r.fee))), ("avail", count_col(rows.iter().map(|r| r.available))),
        ]
    }
    fn read(t: &Table) -> Res<Vec<Loan>> {
        let (symbol, con, rebate, fee, available) = (t.text("symbol")?, t.number("con")?, t.number("rebate")?, t.number("fee")?, t.number("avail")?);
        let gap = "a loan with a gap";
        let one = |i: usize| Ok(Loan { symbol: symbol[i].clone().ok_or(gap)?, con: con[i].ok_or(gap)? as i64, rebate: rebate[i], fee: fee[i], available: available[i].ok_or(gap)? as i64 });
        (0..symbol.len()).map(one).collect()
    }
}
