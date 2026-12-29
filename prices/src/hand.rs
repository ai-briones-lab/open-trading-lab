//! What was entered by hand: CSV files in one folder, a source on every line (a line without one is refused). A file that is not there
//! holds nothing.
//! Lists of the same shape share a type; what a list means is said at its field in `Hand`.
use crate::{Res, Sid, Ticker};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use tl_engine::calendar::Day;

/// What a holder of one share has after a day.
#[derive(Clone, Debug)]
pub struct Measured {
    pub symbol: Ticker,
    pub day: Day,
    /// shares of the same stock
    pub own: f64,
    /// shares of other companies, counted at their first close from that day on
    pub others: Vec<(Ticker, f64)>,
    pub paid: f64,
    pub what: String,
}

#[derive(Clone, Debug)]
pub struct Payment {
    pub symbol: Ticker,
    pub day: Day,
    /// a split, `value` new shares for one; else dollars a share
    pub split: bool,
    pub value: f64,
    pub what: String,
}

#[derive(Clone, Debug)]
pub struct Renamed {
    pub old: Ticker,
    pub new: Ticker,
    /// the last day of the old ticker
    pub last: Day,
}

/// What holders of a listing that ended got.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Outcome {
    Otc,
    Unknown,
    Assumed,
    Cancelled,
    Removed,
    Paid(f64),
    LastPrice,
}

impl Outcome {
    pub fn name(self) -> &'static str {
        match self {
            Outcome::Otc => "otc",
            Outcome::Unknown => "unknown",
            Outcome::Assumed => "assumed",
            Outcome::Cancelled => "cancelled",
            Outcome::Removed => "removed",
            Outcome::Paid(_) => "paid",
            Outcome::LastPrice => "last_price",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Ended {
    pub outcome: Option<Outcome>,
    pub ending: Option<String>,
    pub source: String,
}

#[derive(Clone, Debug)]
pub struct ExtraStock {
    pub name: Option<String>,
    pub cik: Option<i64>,
}

/// A stretch of days served only when asked with a day on which the ticker was the company's.
#[derive(Clone, Debug)]
pub struct Stretch {
    pub ticker: Ticker,
    pub asof: String,
    pub first: Day,
    pub last: Day,
    pub sid: Sid,
    /// the listing of the same company that ends where the stretch begins
    pub joins: Option<Sid>,
    pub cusip: String,
    /// the name its rows have in the history, when the ticker was already another company's in our own bars
    pub filed: Option<Ticker>,
}

pub type Days = HashSet<(Ticker, Day)>;

pub struct Hand {
    /// payments missing from the corporate actions
    pub payments: Vec<Payment>,
    /// spin-offs whose value is not known: the day gets the market's return
    pub market_return: Vec<(Ticker, Day)>,
    pub measured: Vec<Measured>,
    /// days on which holders also got something without a price
    pub unmeasured: Vec<(Ticker, Day, String)>,
    /// exchanges of shares missing from the corporate actions: ticker, day, new shares for one, source
    pub splits: Vec<(Ticker, Day, f64, String)>,
    /// splits listed that did not happen to these bars
    pub not_split: Days,
    /// splits listed before the shares trade after them
    pub not_yet: Days,
    /// splits listed for this sid that are another company's
    pub other_company: Days,
    /// listed splits confirmed by a filing although the price moved against them
    pub large_move: Days,
    /// days that look like an exchange in another ratio and are none
    pub same_ratio: Days,
    /// by sid: moves like a split that were moves of the price
    pub real_move: Days,
    /// dividends listed that were something else; with an amount, only that one
    pub not_paid: Vec<(Ticker, Day, Option<f64>)>,
    /// changes of ticker nobody listed: old, new, first day of the new one
    pub links: Vec<(Ticker, Ticker, Day)>,
    /// ... of stocks whose bars all lie under the new one
    pub ticker_changes: Vec<(Ticker, Ticker, Day)>,
    /// ... by which one stock's bars lie under two tickers
    pub renames: Vec<Renamed>,
    /// bars that are no trades of the stock: ticker, first, last
    pub junk: Vec<(Ticker, Day, Day)>,
    /// tickers that went to another company within one listing: ticker, its first day, ending of the old one
    pub reused: Vec<(Ticker, Day, String)>,
    pub test_symbols: HashSet<Sid>,
    /// companies whose name or CUSIP looks like that of another paper
    pub are_shares: HashSet<Sid>,
    pub papers: HashMap<Sid, String>,
    pub endings: HashMap<Sid, Ended>,
    /// listings that traded on after our bars stop
    pub bars_stop: HashSet<Sid>,
    /// over-the-counter prices read by somebody: sid -> yes, no or the day to use
    pub otc_reviewed: HashMap<Sid, String>,
    pub more_stocks: BTreeMap<Sid, ExtraStock>,
    pub stretches: Vec<Stretch>,
}

struct Lines {
    file: String,
    columns: HashMap<String, usize>,
    rows: Vec<csv::StringRecord>,
}

struct Line<'a>(&'a Lines, usize);

impl Lines {
    fn read(folder: &Path, name: &str) -> Res<Lines> {
        let path = folder.join(format!("{name}.csv"));
        if !path.exists() {
            return Ok(Lines { file: String::new(), columns: HashMap::new(), rows: Vec::new() });
        }
        let e = |x: csv::Error| format!("{}: {x}", path.display());
        let mut r = csv::Reader::from_path(&path).map_err(e)?;
        let columns = r.headers().map_err(e)?.iter().enumerate().map(|(i, h)| (h.to_string(), i)).collect();
        let l = Lines { file: path.display().to_string(), columns, rows: r.records().collect::<Result<_, _>>().map_err(e)? };
        for i in 0..l.rows.len() {
            let line = Line(&l, i);
            let s = line.text("source")?;
            if !names_source(s) {
                return Err(format!("{}, line {}: no source", l.file, i + 2));
            }
        }
        Ok(l)
    }
    fn map<T>(&self, f: impl Fn(Line) -> Res<T>) -> Res<Vec<T>> {
        (0..self.rows.len()).map(|i| f(Line(self, i)).map_err(|x| format!("{}, line {}: {x}", self.file, i + 2))).collect()
    }
}

/// Does the text say what an entry rests on: a filing, a web address or the raw bars?
pub fn names_source(s: &str) -> bool {
    s.contains("raw bars") || s.contains("https://") || s.contains("http://") || has_accession(s)
}

/// Does the text hold `SEC 0001234567-89-012345`?
fn has_accession(s: &str) -> bool {
    s.match_indices("SEC ").any(|(i, _)| {
        let b = &s.as_bytes()[i + 4..];
        b.len() >= 20 && (0..20).all(|k| if k == 10 || k == 13 { b[k] == b'-' } else { b[k].is_ascii_digit() })
    })
}

impl Line<'_> {
    fn text(&self, c: &str) -> Res<&str> {
        let i = *self.0.columns.get(c).ok_or_else(|| format!("no column {c}"))?;
        Ok(self.0.rows[self.1].get(i).unwrap_or(""))
    }
    fn ticker(&self, c: &str) -> Res<Ticker> {
        Ok(self.text(c)?.into())
    }
    fn some(&self, c: &str) -> Res<Option<&str>> {
        self.text(c).map(|x| (!x.is_empty()).then_some(x))
    }
    fn day(&self, c: &str) -> Res<Day> {
        Day::parse(self.text(c)?)
    }
    fn number(&self, c: &str) -> Res<Option<f64>> {
        self.some(c)?.map(|x| x.parse().map_err(|_| format!("{c}: not a number: {x}"))).transpose()
    }
    fn needed(&self, c: &str) -> Res<f64> {
        self.number(c)?.ok_or_else(|| format!("{c} is empty"))
    }
}

fn outcome(l: &Line) -> Res<Option<Outcome>> {
    Ok(Some(match l.text("outcome")? {
        "" => return Ok(None),
        "otc" => Outcome::Otc,
        "unknown" => Outcome::Unknown,
        "assumed" => Outcome::Assumed,
        "cancelled" => Outcome::Cancelled,
        "removed" => Outcome::Removed,
        "paid" => Outcome::Paid(l.needed("value")?),
        "last_price" => Outcome::LastPrice,
        x => return Err(format!("unknown outcome {x}")),
    }))
}

fn measured(l: &Line) -> Res<Measured> {
    let part = |x: &str| {
        let (p, n) = x.rsplit_once(':')?;
        Some((Ticker::from(p), n.parse().ok()?))
    };
    let others = l.text("others")?.split_whitespace().map(|x| part(x).ok_or_else(|| format!("not TICKER:shares: {x}"))).collect::<Res<_>>()?;
    Ok(Measured { symbol: l.ticker("symbol")?, day: l.day("day")?, own: l.needed("own")?, others, paid: l.needed("paid")?, what: l.text("what")?.into() })
}

fn payment(l: &Line) -> Res<Payment> {
    let split = match l.text("kind")? {
        "split" => true,
        "cash" => false,
        x => return Err(format!("neither split nor cash: {x}")),
    };
    Ok(Payment { symbol: l.ticker("symbol")?, day: l.day("day")?, split, value: l.needed("value")?, what: l.text("what")?.into() })
}

fn stretch(l: &Line) -> Res<Stretch> {
    let name = |c: &str| Ok::<_, String>(l.some(c)?.map(Ticker::from));
    Ok(Stretch {
        ticker: l.ticker("ticker")?, asof: l.text("asof")?.into(), first: l.day("first")?, last: l.day("last")?, sid: l.ticker("sid")?, joins: name("joins")?,
        cusip: l.text("cusip")?.into(), filed: name("filed")?,
    })
}

impl Hand {
    pub fn read(folder: &Path) -> Res<Hand> {
        let get = |n: &str| Lines::read(folder, n);
        let days = |n: &str| Ok::<Days, String>(get(n)?.map(|l| Ok((l.ticker("symbol")?, l.day("day")?)))?.into_iter().collect());
        let sids = |n: &str| Ok::<HashSet<Sid>, String>(get(n)?.map(|l| l.ticker("sid"))?.into_iter().collect());
        let change = |l: Line| Ok((l.ticker("old")?, l.ticker("new")?, l.day("date")?));
        let extra = |l: Line| Ok((l.ticker("sid")?, ExtraStock { name: l.some("name")?.map(String::from), cik: l.number("cik")?.map(|x| x as i64) }));
        let ended = |l: Line| Ok((l.ticker("sid")?, Ended { outcome: outcome(&l)?, ending: l.some("ending")?.map(String::from), source: l.text("source")?.into() }));
        Ok(Hand {
            payments: get("payments")?.map(|l| payment(&l))?,
            market_return: get("market_return")?.map(|l| Ok((l.ticker("symbol")?, l.day("day")?)))?,
            measured: get("measured")?.map(|l| measured(&l))?,
            unmeasured: get("unmeasured")?.map(|l| Ok((l.ticker("symbol")?, l.day("day")?, l.text("what")?.into())))?,
            splits: get("splits")?.map(|l| Ok((l.ticker("symbol")?, l.day("day")?, l.needed("ratio")?, l.text("source")?.into())))?,
            not_split: days("not_split")?,
            not_yet: days("not_yet")?,
            other_company: days("other_company")?,
            large_move: days("large_move")?,
            same_ratio: days("same_ratio")?,
            real_move: days("real_move")?,
            not_paid: get("not_paid")?.map(|l| Ok((l.ticker("symbol")?, l.day("day")?, l.number("amount")?)))?,
            links: get("links")?.map(change)?,
            ticker_changes: get("ticker_changes")?.map(change)?,
            renames: get("renames")?.map(|l| Ok(Renamed { old: l.ticker("old")?, new: l.ticker("new")?, last: l.day("last")? }))?,
            junk: get("junk")?.map(|l| Ok((l.ticker("symbol")?, l.day("first")?, l.day("last")?)))?,
            reused: get("reused")?.map(|l| Ok((l.ticker("symbol")?, l.day("day")?, l.text("ending")?.into())))?,
            test_symbols: sids("test_symbols")?,
            are_shares: sids("are_shares")?,
            papers: get("paper_types")?.map(|l| Ok((l.ticker("sid")?, l.text("type")?.into())))?.into_iter().collect(),
            endings: get("endings")?.map(ended)?.into_iter().collect(),
            bars_stop: sids("bars_stop")?,
            otc_reviewed: get("otc_reviewed")?.map(|l| Ok((l.ticker("sid")?, l.text("use")?.into())))?.into_iter().collect(),
            more_stocks: get("more_stocks")?.map(extra)?.into_iter().collect(),
            stretches: get("asof_bars")?.map(|l| stretch(&l))?,
        })
    }
}
