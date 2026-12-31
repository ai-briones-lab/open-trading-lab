//! Trading halts from two public lists: Nasdaq's (its own stocks, a few others; milliseconds, codes) and New York's (all exchanges; whole seconds, words).
//!
//! Each list is stored as it says it, a row when a halt is new or its end or reason changes, with the time we first saw it. `together` makes one list of both: they
//! stamp the same halt up to `SAME` apart. `only` says what one list alone had, to judge whether it is needed.
use crate::columns::{text_col, Table};
use crate::download::{Utc, SECOND};
use crate::files::Store;
use crate::{Res, Ticker};
use arrow_array::{ArrayRef, RecordBatch, TimestampNanosecondArray};
use std::collections::BTreeMap;
use std::sync::Arc;
use tl_engine::calendar::Day;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum List {
    Nasdaq,
    NewYork,
}

impl List {
    pub const ALL: [List; 2] = [List::Nasdaq, List::NewYork];
    pub fn name(self) -> &'static str {
        match self {
            List::Nasdaq => "nasdaq",
            List::NewYork => "nyse",
        }
    }
    pub fn url(self) -> &'static str {
        match self {
            List::Nasdaq => "https://www.nasdaqtrader.com/rss.aspx?feed=tradehalts",
            List::NewYork => "https://www.nyse.com/api/trade-halts/current/download",
        }
    }
    pub fn parse(self, text: &str) -> Res<Vec<Halt>> {
        match self {
            List::Nasdaq => of_nasdaq(text),
            List::NewYork => of_new_york(text),
        }
    }
}

const SAME: i64 = 2 * SECOND;

#[derive(Clone, Debug, PartialEq)]
pub struct Halt {
    pub symbol: Ticker,
    pub name: Option<String>,
    pub market: Option<String>,
    pub reason: Option<String>,
    pub at: Utc,
    pub pause_price: Option<String>,
    /// When quotes and trades begin again, once it is known.
    pub quotes: Option<Utc>,
    pub trades: Option<Utc>,
}

fn filled(s: &str) -> Option<String> {
    Some(s.trim().to_string()).filter(|s| !s.is_empty())
}

/// A New York time. `None` when either is empty.
fn moment(day: Option<Day>, time: Option<String>) -> Res<Option<Utc>> {
    let (Some(day), Some(time)) = (day, time) else { return Ok(None) };
    let wrong = || format!("not a time: {time:?}");
    let (whole, part) = time.split_once('.').unwrap_or((&time, "0"));
    let x: Vec<i64> = whole.split(':').map(|x| x.parse().map_err(|_| wrong())).collect::<Res<_>>()?;
    let nanos: i64 = format!("{part:0<9}").parse().map_err(|_| wrong())?;
    let [h, m, s] = x[..] else { return Err(wrong()) };
    Ok(Some(Utc(day.at(h * 60 + m) + s * SECOND + nanos)))
}

/// `12/08/2026`.
fn american(s: Option<String>) -> Res<Option<Day>> {
    let Some(s) = s else { return Ok(None) };
    let [m, d, y] = s.split('/').collect::<Vec<_>>()[..] else { return Err(format!("not a date: {s:?}")) };
    Day::parse(&format!("{y}-{m:0>2}-{d:0>2}")).map(Some)
}

/// What stands in `<ndaq:TAG>` of an item; its few escaped signs put back.
fn tag(item: &str, tag: &str) -> Option<String> {
    let from = item.split_once(&format!("<ndaq:{tag}>"))?.1;
    let text = from.split_once(&format!("</ndaq:{tag}>"))?.0;
    filled(&text.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&"))
}

/// A page that is not the list (the site refuses programs at times) is an error, never a day without halts.
fn of_nasdaq(text: &str) -> Res<Vec<Halt>> {
    if !text.contains("<rss") || !text.trim_end().ends_with("</rss>") {
        return Err(format!("a page instead of the list: {:?}", text.trim().chars().take(60).collect::<String>()));
    }
    let mut out = Vec::new();
    for item in text.split("<item>").skip(1) {
        let t = |x| tag(item, x);
        let (Some(symbol), Some(at)) = (t("IssueSymbol"), moment(american(t("HaltDate"))?, t("HaltTime"))?) else {
            return Err(format!("a halt without stock or time: {:?}", item.chars().take(300).collect::<String>()));
        };
        let again = american(t("ResumptionDate"))?;
        out.push(Halt {
            symbol: symbol.into(), name: t("IssueName"), market: t("Market"), reason: t("ReasonCode"), at, pause_price: t("PauseThresholdPrice"),
            quotes: moment(again, t("ResumptionQuoteTime"))?, trades: moment(again, t("ResumptionTradeTime"))?,
        });
    }
    Ok(out)
}

fn of_new_york(text: &str) -> Res<Vec<Halt>> {
    let mut r = csv::Reader::from_reader(text.trim_start_matches('\u{feff}').as_bytes());
    let names = r.headers().map_err(|x| x.to_string())?.clone();
    let at = |c: &str| names.iter().position(|n| n.trim() == c).ok_or_else(|| format!("New York's list has no column {c}"));
    let [day, time, symbol, name, market, reason, again, resume] =
        [at("Halt Date")?, at("Halt Time")?, at("Symbol")?, at("Name")?, at("Exchange")?, at("Reason")?, at("Resume Date")?, at("NYSE Resume Time")?];
    let mut out = Vec::new();
    for row in r.records() {
        let row = row.map_err(|x| x.to_string())?;
        let v = |i: usize| row.get(i).and_then(filled);
        let date = |i: usize| v(i).map(|d| Day::parse(&d)).transpose();
        let (Some(symbol), Some(at)) = (v(symbol), moment(date(day)?, v(time))?) else { return Err(format!("a halt without stock or time: {row:?}")) };
        let trades = moment(date(again)?, v(resume))?;
        let name = v(name).map(|n| n.trim_matches('"').to_string());
        out.push(Halt { symbol: symbol.into(), name, market: v(market), reason: v(reason), at, pause_price: None, quotes: None, trades });
    }
    Ok(out)
}

#[derive(Clone, Debug, PartialEq)]
pub struct Seen {
    pub list: List,
    pub first_seen: Utc,
    pub halt: Halt,
}

/// The halts of a day as last said.
#[derive(Default)]
pub struct Halts {
    known: BTreeMap<(List, Ticker, Utc), Seen>,
}

fn folder(day: Day) -> String {
    format!("{day}/halts")
}

impl Halts {
    pub fn open(store: &Store, day: Day) -> Res<Halts> {
        let mut h = Halts::default();
        for f in store.names(&folder(day))? {
            let path = format!("{}/{f}", folder(day));
            let t = Table::read_all(&store.find(&path).ok_or_else(|| format!("{path} is gone"))?)?;
            read(&t)?.into_iter().for_each(|s| h.keep(s));
        }
        Ok(h)
    }

    pub fn keep(&mut self, s: Seen) {
        self.known.insert((s.list, s.halt.symbol.clone(), s.halt.at), s);
    }

    /// What an answer adds, stored in a file of its own; how many rows.
    pub fn add(&mut self, store: &Store, day: Day, list: List, now: Utc, said: Vec<Halt>) -> Res<usize> {
        let known = |h: &Halt| self.known.get(&(list, h.symbol.clone(), h.at));
        let new: Vec<Seen> = said.into_iter().filter(|h| known(h).is_none_or(|k| k.halt != *h)).map(|h| Seen { list, first_seen: known(&h).map_or(now, |k| k.first_seen), halt: h }).collect();
        if !new.is_empty() {
            let name = format!("{}/{}-{}.parquet", folder(day), now.text().replace(':', ""), list.name());
            store.write_table(&name, &table(&new)?, None)?;
        }
        let n = new.len();
        new.into_iter().for_each(|s| self.keep(s));
        Ok(n)
    }

    pub fn all(&self) -> impl Iterator<Item = &Seen> {
        self.known.values()
    }

    /// Each halt once: with Nasdaq's time and code where both have it, seen when the first of them had it, over when either says so.
    pub fn together(&self) -> Vec<Seen> {
        let mut out: Vec<Seen> = self.known.values().filter(|s| s.list == List::Nasdaq).cloned().collect();
        let nasdaq = out.len();
        for s in self.known.values().filter(|s| s.list == List::NewYork) {
            match out[..nasdaq].iter_mut().find(|o| same(o, s)) {
                Some(o) => {
                    o.first_seen = o.first_seen.min(s.first_seen);
                    o.halt.trades = o.halt.trades.or(s.halt.trades);
                }
                None => out.push(s.clone()),
            }
        }
        out.sort_by(|a, b| (a.halt.at, &a.halt.symbol).cmp(&(b.halt.at, &b.halt.symbol)));
        out
    }

    /// The halts that one list alone had.
    pub fn only(&self, list: List) -> Vec<&Seen> {
        self.known.values().filter(|s| s.list == list && !self.known.values().any(|o| o.list != list && same(o, s))).collect()
    }
}

fn same(a: &Seen, b: &Seen) -> bool {
    a.halt.symbol == b.halt.symbol && (a.halt.at.0 - b.halt.at.0).abs() <= SAME
}

fn table(rows: &[Seen]) -> Res<RecordBatch> {
    let time = |f: fn(&Seen) -> Option<Utc>| Arc::new(TimestampNanosecondArray::from_iter(rows.iter().map(|r| f(r).map(|t| t.0))).with_timezone("UTC")) as ArrayRef;
    let text = |f: fn(&Seen) -> Option<&str>| text_col(rows.iter().map(|r| f(r)));
    RecordBatch::try_from_iter_with_nullable([
        ("symbol", text(|r| Some(&*r.halt.symbol)), true), ("name", text(|r| r.halt.name.as_deref()), true), ("market", text(|r| r.halt.market.as_deref()), true),
        ("reason", text(|r| r.halt.reason.as_deref()), true), ("halt_ts", time(|r| Some(r.halt.at)), true), ("pause_price", text(|r| r.halt.pause_price.as_deref()), true),
        ("resume_quote_ts", time(|r| r.halt.quotes), true), ("resume_trade_ts", time(|r| r.halt.trades), true), ("source", text(|r| Some(r.list.name())), true),
        ("first_seen", time(|r| Some(r.first_seen)), true),
    ]).map_err(|x| x.to_string())
}

/// Rows of our files.
pub fn read(t: &Table) -> Res<Vec<Seen>> {
    let [symbol, name, market, reason, pause, source] = ["symbol", "name", "market", "reason", "pause_price", "source"].map(|c| t.text(c));
    let (symbol, name, market, reason, pause, source) = (symbol?, name?, market?, reason?, pause?, source?);
    let (at, quotes, trades, seen) = (t.instant("halt_ts")?, t.instant("resume_quote_ts")?, t.instant("resume_trade_ts")?, t.instant("first_seen")?);
    let one = |i: usize| {
        let gap = || format!("a stored halt has a gap in row {i}");
        let words = |x: &Vec<Option<Ticker>>| x[i].as_deref().map(String::from);
        let list = List::ALL.into_iter().find(|l| source[i].as_deref() == Some(l.name())).ok_or_else(gap)?;
        let halt = Halt {
            symbol: symbol[i].clone().ok_or_else(gap)?, name: words(&name), market: words(&market), reason: words(&reason), at: Utc(at[i].ok_or_else(gap)?),
            pause_price: words(&pause), quotes: quotes[i].map(Utc), trades: trades[i].map(Utc),
        };
        Ok(Seen { list, first_seen: Utc(seen[i].ok_or_else(gap)?), halt })
    };
    (0..symbol.len()).map(one).collect()
}
