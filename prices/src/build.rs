//! The build: from the files on disk to the history and its side files in one folder.
use crate::actions::{self, issued, Action, Kind};
use crate::adjust::{Adjusted, Builder, Found, Known};
use crate::columns::Table;
use crate::evidence::{read_filings, Evidence, Fails};
use crate::fold::{self, Joined, Rows};
use crate::hand::{Hand, Stretch};
use crate::listings::{self, Background, Final, Traded};
use crate::match_actions::{place_splits, ByHand, Looked, Matcher, Payment, Series, SplitBook};
use crate::securities::{self, Asset, Changes, Listing, Proof};
use crate::store::{self, Bar, Bars, Row};
use crate::tickers::{Known as LinkFrom, Link, Run, TickerHistory};
use crate::{base, kinds, otc, Res, Sid, Ticker};
use rayon::prelude::*;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use tl_engine::calendar::Day;

/// Where the data lies, and what was entered by hand.
pub struct Input {
    pub data: PathBuf,
    pub entries: Option<PathBuf>,
    /// build these tickers only (samples)
    pub only: Option<HashSet<Ticker>>,
}

/// The rows of a stock in the history, its factors, and the marks of days with an unexplained return.
pub struct Kept {
    pub sid: Sid,
    pub rows: Vec<Row>,
    pub factor: Vec<f64>,
    pub unexplained: Vec<bool>,
}

/// A finished build, in memory: raw bars once, everything else by row number.
pub struct Built {
    pub bars: Bars,
    pub kept: Vec<Kept>,
    pub finals: Vec<Final>,
    /// every listing there is, before anything was joined
    pub securities: Vec<Listing>,
    pub found: Found,
    pub splits: Vec<RawSplit>,
    pub joined: Vec<Joined>,
    pub sp500_fixes: usize,
}

/// Raw open and close of the bars that the repairs of the S&P 500 panel changed: other stocks' payments, and splits of raw bars, go by the
/// prices as delivered.
type Delivered = HashMap<Row, (f64, f64)>;

fn log(t: &std::time::Instant, what: &str) {
    eprintln!("{:6.1} s  {what}", t.elapsed().as_secs_f64());
}

fn asset_list(file: &Path) -> Res<HashMap<Ticker, Asset>> {
    let t = Table::read(file, &["symbol", "name", "exchange", "status"])?;
    let (s, name, exchange, status) = (t.text("symbol")?, t.text("name")?, t.text("exchange")?, t.text("status")?);
    let mut out = HashMap::new();
    let own = |x: &Option<Ticker>| x.as_ref().map(|x| x.to_string());
    for i in 0..s.len() {
        if let Some(s) = &s[i] {
            out.entry(s.clone()).or_insert_with(|| Asset { name: own(&name[i]), exchange: own(&exchange[i]), status: own(&status[i]), seen: None });
        }
    }
    Ok(out)
}

impl Input {
    fn at(&self, p: &str) -> PathBuf {
        self.data.join(p)
    }

    /// A file that not everyone has: without it the history is built with less evidence.
    fn there(&self, p: &str) -> Option<PathBuf> {
        let p = self.at(p);
        if p.exists() {
            return Some(p);
        }
        eprintln!("not there, so not used: {}", p.display());
        None
    }

    /// The last asset list, and of each ticker that has left the list its last name and exchange, from the lists kept by day.
    pub fn assets(&self) -> Res<HashMap<Ticker, Asset>> {
        let mut out = asset_list(&self.at("alpaca/assets.parquet"))?;
        let folder = self.at("alpaca/assets");
        let mut kept: Vec<PathBuf> = match folder.exists() {
            true => std::fs::read_dir(&folder).map_err(|x| format!("{}: {x}", folder.display()))?.map(|f| f.map(|f| f.path()).map_err(|x| x.to_string())).collect::<Res<_>>()?,
            false => Vec::new(),
        };
        kept.retain(|f| f.extension().is_some_and(|x| x == "parquet") && !f.file_name().is_some_and(|n| n.to_string_lossy().starts_with('.')));
        kept.sort();
        for f in kept.iter().rev() {
            let day = Day::parse(&f.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default())?;
            for (t, a) in asset_list(f)? {
                out.entry(t).or_insert(Asset { status: None, seen: Some(day), ..a });
            }
        }
        Ok(out)
    }

    fn stretches(&self, hand: &Hand) -> Res<Vec<(Stretch, Vec<Bar>)>> {
        let folder = self.at("bars/asof/1Day");
        let wanted = hand.stretches.iter().filter(|s| self.only.as_ref().is_none_or(|o| o.contains(&s.ticker)));
        wanted.map(|s| Ok((s.clone(), store::read_stretch(&folder, s)?))).collect()
    }

    /// The market's return of each day: SPY with its dividends where a panel has them, else by its raw close.
    fn market(&self, bars: &Bars) -> Res<HashMap<Day, f64>> {
        let r: Vec<usize> = bars.rows("SPY").map(|i| i as usize).collect();
        let mut out: HashMap<Day, f64> = r.windows(2).map(|w| (bars.day[w[1]], bars.close[w[1]] / bars.close[w[0]] - 1.0)).collect();
        let Some(panel) = self.there("derived/daily/etf.parquet") else { return Ok(out) };
        let t = Table::read(&panel, &["sid", "date", "ret"])?;
        let (sid, day, ret) = (t.text("sid")?, t.day("date")?, t.number("ret")?);
        out.extend((0..sid.len()).filter(|i| sid[*i].as_deref() == Some("SPY")).filter_map(|i| Some((day[i]?, ret[i]?))));
        Ok(out)
    }

    /// The company number of each listing: by its id, else by a ticker that only one company in the map has.
    fn companies(&self, all: &[Listing], hand: &Hand, history: &TickerHistory) -> Res<HashMap<Sid, i64>> {
        let (mut out, mut by): (HashMap<Sid, i64>, HashMap<Ticker, Vec<i64>>) = Default::default();
        let (sid, symbol, cik) = match self.there("reference/sec_cik_map.parquet") {
            Some(p) => {
                let t = Table::read(&p, &["sid", "symbol", "cik"])?;
                (t.text("sid")?, t.text("symbol")?, t.number("cik")?)
            }
            None => Default::default(),
        };
        for i in 0..sid.len() {
            let Some(c) = cik[i].map(|c| c as i64) else { continue };
            sid[i].iter().for_each(|s| {
                out.insert(s.clone(), c);
            });
            symbol[i].iter().for_each(|s| by.entry(s.clone()).or_default().push(c));
        }
        out.extend(hand.more_stocks.iter().filter_map(|(s, x)| Some((s.clone(), x.cik?))));
        by.retain(|_, v| v.len() == 1);
        for l in all {
            if !out.contains_key(&l.sid) {
                let mut tickers = history.linked(std::slice::from_ref(&l.symbol), Day::civil(2015, 1, 1));
                tickers.sort();
                if let Some(c) = std::iter::once(&l.symbol).chain(&tickers).find_map(|t| by.get(t)) {
                    out.insert(l.sid.clone(), c[0]);
                }
            }
        }
        Ok(out)
    }

    /// Repairs of the S&P 500 panel, found with minute bars: replaces a close or open that still has the old value.
    fn sp500_fixes(&self, bars: &mut Bars, wanted: &HashSet<&Ticker>) -> Res<(usize, Delivered)> {
        let (Some(panel), Some(fixes)) = (self.there("derived/daily/sp500.parquet"), self.there("derived/daily/fixes_sp500.parquet")) else {
            return Ok((0, Delivered::new()));
        };
        let p = Table::read(&panel, &["sid", "date", "symbol"])?;
        let (sid, day, symbol) = (p.text("sid")?, p.day("date")?, p.text("symbol")?);
        let f = Table::read(&fixes, &["sid", "date", "field", "old", "new"])?;
        let (fs, fd, field, old, new) = (f.text("sid")?, f.day("date")?, f.text("field")?, f.number("old")?, f.number("new")?);
        let asked: HashSet<(&Sid, Day)> = (0..fs.len()).filter_map(|i| Some((fs[i].as_ref()?, fd[i]?))).collect();
        let named: HashMap<(&Sid, Day), &Ticker> = (0..sid.len()).filter_map(|i| {
            let k = (sid[i].as_ref()?, day[i]?);
            asked.contains(&k).then_some((k, symbol[i].as_ref()?))
        }).collect();
        let (mut n, mut delivered) = (0, Delivered::new());
        for i in 0..fs.len() {
            let (Some(s), Some(d), Some(old), Some(new)) = (&fs[i], fd[i], old[i], new[i]) else { continue };
            let Some(t) = named.get(&(s, d)).filter(|t| wanted.contains(**t)) else { continue };
            let Some(r) = bars.from(t, d).filter(|r| bars.day[*r as usize] == d) else { continue };
            let as_sent = (bars.open[r as usize], bars.close[r as usize]);
            let x = match field[i].as_deref() {
                Some("close") => &mut bars.close[r as usize],
                Some("open") => &mut bars.open[r as usize],
                _ => continue,
            };
            if (*x - old).abs() <= 1e-8 + 1e-6 * old.abs() {
                *x = new;
                delivered.entry(r).or_insert(as_sent);
                n += 1;
            }
        }
        Ok((n, delivered))
    }
}

fn close(bars: &Bars, delivered: &Delivered, r: Row) -> f64 {
    delivered.get(&r).map_or(bars.close[r as usize], |x| x.1)
}

/// A listed split looked at against the raw bars of one ticker.
pub struct RawSplit {
    pub ticker: Ticker,
    pub sid: Sid,
    /// the bar on which it takes effect, `None` when the price does not show it
    pub day: Option<Day>,
    pub looked: Looked,
}

/// The splits of every ticker's raw bars, funds, warrants and the copies of renamed stocks included: for code that reads raw bars by ticker.
fn raw_splits(g: &Ground, b: &Builder) -> Vec<RawSplit> {
    let one = |t: &Ticker| {
        let from = g.all.partition_point(|l| l.symbol < *t);
        let own: Vec<&Listing> = g.all[from..].iter().take_while(|l| l.symbol == *t).collect();
        // the listing that began last before a day has its bars
        let of = |r: &Row| own.partition_point(|l| l.first <= g.bars.day[*r as usize]);
        let rows: Vec<Row> = g.bars.rows(t).collect();
        let mut out = Vec::new();
        for part in rows.chunk_by(|x, y| of(x) == of(y)) {
            let listing = of(&part[0]).checked_sub(1).map(|i| own[i]);
            let sent = |r: &Row| g.delivered.get(r).copied().unwrap_or((g.bars.open[*r as usize], g.bars.close[*r as usize]));
            let day: Vec<Day> = part.iter().map(|r| g.bars.day[*r as usize]).collect();
            let (open, close): (Vec<f64>, Vec<f64>) = part.iter().map(sent).unzip();
            let runs = [Run { ticker: t.clone(), first: day[0], last: day[day.len() - 1] }];
            let mut cusips: Vec<Ticker> = listing.into_iter().flat_map(|l| l.cusips.iter().map(|c| c.as_str().into())).collect();
            cusips.extend(b.evidence.cusips(&runs));
            let found = b.matcher.splits.candidates(&runs, &cusips, &g.history);
            let sid = listing.map_or_else(|| t.clone(), |l| l.sid.clone());
            for looked in place_splits(&Series { day: &day, open: &open, close: &close }, &found, &HashMap::new()) {
                out.push(RawSplit { ticker: t.clone(), sid: sid.clone(), day: looked.row.map(|i| day[i]), looked });
            }
        }
        out
    };
    let tickers: Vec<&Ticker> = g.bars.of.keys().collect();
    tickers.into_par_iter().flat_map_iter(one).collect()
}

/// Without what is listed and did not happen to these bars: the entries of `not_split`, and stock dividends listed a second time as cash, with
/// the ratio (1.05) read as dollars. With the splits entered by hand.
pub fn listed_right(all: Vec<Action>, hand: &Hand) -> Vec<Action> {
    let mut ratios: HashMap<(Ticker, Day), Vec<f64>> = HashMap::new();
    for a in all.iter().filter(|a| a.kind == Kind::StockDividend) {
        if let (Some(s), Some(d), Some(r)) = (&a.symbol, a.ex, a.rate) {
            ratios.entry((s.clone(), d)).or_default().push(r);
        }
    }
    let wrong = |a: &Action| {
        let named = match a.kind {
            Kind::ForwardSplit | Kind::ReverseSplit | Kind::StockDividend | Kind::StockMerger | Kind::StockAndCashMerger => a.symbol.as_ref().or(a.acquiree_symbol.as_ref()),
            Kind::SpinOff => a.source_symbol.as_ref(),
            Kind::CashDividend | Kind::UnitSplit | Kind::NameChange | Kind::CashMerger | Kind::Redemption | Kind::WorthlessRemoval | Kind::Other => None,
        };
        named.zip(a.ex.or(a.effective)).is_some_and(|(s, d)| hand.not_split.contains(&(s.clone(), d)))
    };
    let twice = |a: &Action| match (a.kind, &a.symbol, a.ex, a.rate) {
        (Kind::CashDividend, Some(s), Some(d), Some(r)) => ratios.get(&(s.clone(), d)).is_some_and(|v| v.iter().any(|x| (r / x - 1.0).abs() < 1e-4)),
        _ => false,
    };
    let mut out: Vec<Action> = all.into_iter().filter(|a| !wrong(a) && !twice(a)).collect();
    out.extend(hand.splits.iter().map(|(s, d, r, source)| Action::split_by_hand(s, *d, *r, source)));
    out
}

/// Every payment to holders, by ticker of the day; `spun_off`: the ticker and the price of a new company by the one it is listed under and the ex-date. Of two records of one large
/// dividend, one with the usual ex-date and one with that of its due bills (same ticker, record date and amount), the later counts.
pub fn payments(all: &[Action], hand: &Hand, spun_off: impl Fn(Ticker, Day) -> Option<(Ticker, f64)>) -> HashMap<Ticker, Vec<Payment>> {
    let key = |a: &Action| Some((a.symbol.clone()?, a.record?, a.rate?.to_bits()));
    let mut latest: HashMap<_, Day> = HashMap::new();
    for a in all.iter().filter(|a| a.kind == Kind::CashDividend) {
        if let (Some(k), Some(d)) = (key(a), a.ex) {
            latest.entry(k).and_modify(|x| *x = d.max(*x)).or_insert(d);
        }
    }
    let of = |a: &Action| -> Option<Payment> {
        let cash = |symbol: &Option<Ticker>, ex: Option<Day>, value: f64, source: String| Some(Payment { symbol: symbol.clone()?, ex: ex?, split: false, value, source });
        match a.kind {
            Kind::CashDividend if a.currency.as_deref().is_none_or(|c| c == "USD") && !key(a).and_then(|k| latest.get(&k)).zip(a.ex).is_some_and(|(z, d)| d < *z) => {
                cash(&a.symbol, a.ex, a.rate?, if a.special { "special_dividend" } else { "cash_dividends" }.into())
            }
            Kind::SpinOff => {
                let (new, price) = spun_off(issued(a.new_symbol.as_deref()?), a.ex?)?;
                let shares = a.new_rate? / a.source_rate.filter(|r| *r != 0.0)?;
                cash(&a.source_symbol, a.ex, shares * price, format!("spin_offs:{new}"))
            }
            // the shares are in `match_actions::Split`
            Kind::StockAndCashMerger if a.takes_over_itself() => {
                cash(&a.acquiree_symbol, a.effective, a.cash_rate? / a.acquiree_rate?, "stock_and_cash_mergers".into()).filter(|p| p.value > 0.0)
            }
            Kind::CashDividend | Kind::StockDividend | Kind::ForwardSplit | Kind::ReverseSplit | Kind::UnitSplit | Kind::NameChange | Kind::CashMerger
            | Kind::StockMerger | Kind::StockAndCashMerger | Kind::Redemption | Kind::WorthlessRemoval | Kind::Other => None,
        }
    };
    let six = |x: f64| (x * 1e6).round();
    let paid = |p: &Payment| !hand.not_paid.iter().any(|(s, d, v)| *s == p.symbol && *d == p.ex && v.is_none_or(|v| six(v) == six(p.value)));
    let mut out: HashMap<Ticker, Vec<Payment>> = HashMap::new();
    let by_hand = hand.payments.iter().map(|p| Payment { symbol: p.symbol.clone(), ex: p.day, split: p.split, value: p.value, source: p.what.clone() });
    for p in all.iter().filter_map(of).filter(paid).chain(by_hand) {
        out.entry(p.symbol.clone()).or_default().push(p);
    }
    out
}

/// The days entered by hand, by ticker of the bars. Shares of another company count at its first close within a week.
fn days_by_hand(hand: &Hand, bars: &Bars, delivered: &Delivered) -> Res<HashMap<Ticker, BTreeMap<Day, ByHand>>> {
    let mut out: HashMap<Ticker, BTreeMap<Day, ByHand>> = HashMap::new();
    for m in &hand.measured {
        let mut paid = m.paid;
        for (t, n) in &m.others {
            let r = bars.from(t, m.day).filter(|r| bars.day[*r as usize].0 <= m.day.0 + 7).ok_or_else(|| format!("{} {}: no price of {t} within a week", m.symbol, m.day))?;
            paid += n * close(bars, delivered, r);
        }
        let what = ByHand::Holding { why: format!("{}, with what holders got", m.what), own: m.own, paid };
        out.entry(m.symbol.clone()).or_default().insert(m.day, what);
    }
    for (t, d, what) in &hand.unmeasured {
        out.entry(t.clone()).or_default().insert(*d, ByHand::Unmeasured(what.clone()));
    }
    for (t, d) in &hand.market_return {
        out.entry(t.clone()).or_default().entry(*d).or_insert_with(|| ByHand::Market("spin-off not in the corporate actions".into()));
    }
    Ok(out)
}

fn after(d: Day) -> Day {
    Day(d.0 + 1)
}

/// Changes of ticker known from bars that are the same under both.
fn same_bars_links(all: &[Listing]) -> Vec<Link> {
    let link = |l: &Listing| (l.proof == Proof::SameBars).then_some(Link { old: l.symbol.clone(), new: l.successor.clone()?, day: after(l.last), known: LinkFrom::SameBars });
    all.iter().filter_map(link).collect()
}

/// ... and those entered by hand, of as-of stretches filed under a name of their own, and of copies that were joined.
fn links_by_hand(hand: &Hand, read: &[(Stretch, Vec<Bar>)], joined: &[Joined]) -> Vec<Link> {
    let link = |old: &Ticker, new: &Ticker, day: Day| Link { old: old.clone(), new: new.clone(), day, known: LinkFrom::ByHand };
    let mut filed: BTreeMap<(&Ticker, &Ticker), Day> = BTreeMap::new();
    for s in read.iter().map(|x| &x.0) {
        if let Some(f) = &s.filed {
            let d = filed.entry((&s.ticker, f)).or_insert(s.last);
            *d = s.last.max(*d);
        }
    }
    let listed = hand.links.iter().chain(&hand.ticker_changes).map(|(a, b, d)| link(a, b, *d));
    let copies = joined.iter().filter(|j| j.old != j.new).map(|j| link(&j.old, &j.new, after(j.last)));
    listed.chain(hand.renames.iter().map(|r| link(&r.old, &r.new, after(r.last)))).chain(filed.into_iter().map(|((a, b), d)| link(a, b, after(d)))).chain(copies).collect()
}

/// The rows of the kept listings: own bars by listing, then those of the as-of stretches; bars that are no trades and a second row of a
/// ticker on one day left out.
fn rows_of(bars: &mut Bars, own: &[Listing], keep: &HashSet<Sid>, symbols: &HashSet<Ticker>, read: &[(Stretch, Vec<Bar>)], hand: &Hand) -> Rows {
    let mut all = Rows::new();
    for g in own.chunk_by(|a, b| a.symbol == b.symbol) {
        let t = &g[0].symbol;
        if symbols.contains(t) {
            let r = bars.rows(t);
            let mut from = r.start;
            for (k, l) in g.iter().enumerate() {
                let to = g.get(k + 1).and_then(|n| bars.from(t, n.first)).unwrap_or(r.end);
                all.insert(l.sid.clone(), (from..to).collect());
                from = to;
            }
        }
    }
    let held = |s: &Sid, d: Day| all.get(s).is_some_and(|r| r.binary_search_by_key(&d, |i| bars.day[*i as usize]).is_ok());
    let days_held: Vec<(Stretch, Vec<Bar>)> = read.iter().map(|(s, x)| (s.clone(), x.iter().filter(|b| !held(&s.sid, b.day)).copied().collect())).collect();
    let mut more = store::add_stretches(bars, &days_held);
    more.sort_by_key(|(s, r)| (s.clone(), bars.day[*r as usize]));
    all.retain(|s, _| keep.contains(s));
    let taken = |bars: &Bars, r: Row| (bars.name(r).clone(), bars.day[r as usize]);
    let names: HashSet<Ticker> = more.iter().map(|(_, r)| bars.name(*r).clone()).collect();
    let mut there: HashSet<(Ticker, Day)> = names.iter().flat_map(|t| bars.rows(t)).filter(|r| {
        let t = bars.name(*r);
        let k = own.partition_point(|l| (&l.symbol, l.first) <= (t, bars.day[*r as usize]));
        k > 0 && own[k - 1].symbol == *t && all.contains_key(&own[k - 1].sid)
    }).map(|r| taken(bars, r)).collect();
    for (s, r) in more {
        if keep.contains(&s) && there.insert(taken(bars, r)) {
            all.entry(s).or_default().push(r);
        }
    }
    let junk = |r: &Row| hand.junk.iter().any(|(t, a, z)| bars.name(*r) == t && (*a..=*z).contains(&bars.day[*r as usize]));
    let junky: HashSet<&Ticker> = hand.junk.iter().map(|x| &x.0).collect();
    for r in all.values_mut() {
        r.sort_by_key(|i| bars.day[*i as usize]);
        if r.first().is_some_and(|i| junky.contains(bars.name(*i))) || r.last().is_some_and(|i| junky.contains(bars.name(*i))) {
            r.retain(|i| !junk(i));
        }
    }
    all.retain(|_, r| !r.is_empty());
    all
}

/// What the stocks of the history traded, for the endings.
fn traded(bars: &Bars, kept: &[Kept]) -> Vec<Traded> {
    let one = |k: &Kept| {
        let day = |r: &Row| bars.day[*r as usize];
        let (first, last) = (&k.rows[0], &k.rows[k.rows.len() - 1]);
        let mut tickers: BTreeMap<Ticker, (Day, Day)> = BTreeMap::new();
        for g in k.rows.chunk_by(|a, b| bars.name(*a) == bars.name(*b)) {
            let (a, z) = (day(&g[0]), day(&g[g.len() - 1]));
            tickers.entry(base(bars.name(g[0])).into()).and_modify(|x| *x = (a.min(x.0), z.max(x.1))).or_insert((a, z));
        }
        // the history holds prices with 24 bits: what is worked out from its last close uses that number
        let close = bars.close[*last as usize] as f32 as f64;
        Traded { sid: k.sid.clone(), first: day(first), last: day(last), last_ticker: base(bars.name(*last)).into(), last_close: close, tickers }
    };
    kept.iter().map(one).collect()
}

/// Every day on which one of the stocks traded.
fn sessions_of(bars: &Bars, kept: &[Kept]) -> Vec<Day> {
    let seen: HashSet<Day> = kept.iter().flat_map(|k| k.rows.iter().map(|r| bars.day[*r as usize])).collect();
    let mut out: Vec<Day> = seen.into_iter().collect();
    out.sort();
    out
}

fn splits_listed(all: &[Action]) -> HashMap<Ticker, Vec<(Day, f64)>> {
    let mut out: HashMap<Ticker, Vec<(Day, f64)>> = HashMap::new();
    for a in all.iter().filter(|a| a.kind.splits()) {
        if let (Some(s), Some(d), Some(x), Some(y)) = (&a.symbol, a.ex, a.new_rate, a.old_rate) {
            out.entry(s.clone()).or_default().push((d, x / y));
        }
    }
    out
}

/// The bars, listings and rows as they are before any price is adjusted.
struct Ground {
    bars: Bars,
    securities: Vec<Listing>,
    all: Vec<Listing>,
    kinds: HashMap<Sid, kinds::Kind>,
    actions: Vec<Action>,
    rows: Rows,
    joined: Vec<Joined>,
    history: TickerHistory,
    delivered: Delivered,
    sp500_fixes: usize,
}

impl Ground {
    /// A spun-off company under the ticker its bars have today, at its first close from the ex-date on.
    fn spun_off(&self, listed: Ticker, ex: Day) -> Option<(Ticker, f64)> {
        let today = self.history.now(&listed, ex);
        let new = if self.bars.of.contains_key(&today) { today } else { listed };
        let price = close(&self.bars, &self.delivered, self.bars.from(&new, ex)?);
        Some((new, price))
    }
}

fn ground(input: &Input, hand: &Hand, t: &std::time::Instant) -> Res<Ground> {
    let raw = actions::load(&input.at("corporate_actions"))?;
    // bars asked for a second time, of stocks that the first lists lacked
    let more: Vec<PathBuf> = input.there("bars/missing/bars/1Day/raw").into_iter().collect();
    let mut bars = store::load(&input.at("bars/1Day/raw"), &more, None)?;
    log(t, &format!("{} raw bars of {} tickers read", bars.day.len(), bars.of.len()));
    let (sessions, changes) = (bars.sessions(), Changes::new(&raw));
    let securities = securities::listings(&bars, &changes, &input.assets()?, &sessions);
    log(t, &format!("{} listings", securities.len()));
    let mut all = securities.clone();
    let named = |all: &mut [Listing]| all.iter_mut().filter(|l| l.name.is_none()).for_each(|l| l.name = hand.more_stocks.get(&l.sid).and_then(|x| x.name.clone()));
    let read = input.stretches(hand)?;
    fold::extend(&mut all, &read, &changes, &bars.rows("SPY").map(|r| bars.day[r as usize]).collect::<Vec<_>>())?;
    named(&mut all);
    fold::renamed_by_hand(&mut all, &hand.renames);
    let actions = listed_right(raw, hand);
    let of = kinds::of_listings(&all)?;
    let kinds: HashMap<Sid, kinds::Kind> =
        all.iter().zip(of).map(|(l, k)| (l.sid.clone(), if hand.are_shares.contains(&l.sid) { kinds::Kind::Common } else { k })).collect();
    let kept: Vec<&Listing> = all.iter().filter(|l| kinds[&l.sid].kept() && input.only.as_ref().is_none_or(|o| o.contains(&l.symbol))).collect();
    let keep: HashSet<Sid> = kept.iter().map(|l| l.sid.clone()).collect();
    let symbols: HashSet<Ticker> = kept.iter().map(|l| l.symbol.clone()).collect();
    let (sp500_fixes, delivered) = input.sp500_fixes(&mut bars, &symbols.iter().collect())?;
    let rows = rows_of(&mut bars, &securities, &keep, &symbols, &read, hand);
    let mut rows = fold::fold_renames(&mut all, rows, &bars);
    log(t, "renames folded");
    let joined = fold::fold_twins(&mut rows, &bars, &TickerHistory::new(&actions, same_bars_links(&all)));
    log(t, &format!("{} copies joined, {} rows of {} stocks", joined.len(), rows.values().map(Vec::len).sum::<usize>(), rows.len()));
    let mut links = links_by_hand(hand, &read, &joined);
    links.extend(same_bars_links(&all));
    let history = TickerHistory::new(&actions, links);
    Ok(Ground { bars, securities, all, kinds, actions, rows, joined, history, delivered, sp500_fixes })
}

/// Prices that were repaired, to be put into the bars once no one reads them any more.
type Repaired = Vec<(Row, [f64; 4])>;

fn keep(bars: &Bars, x: Adjusted, repaired: &mut Repaired) -> Kept {
    let s = &x.stock;
    for (k, r) in s.row.iter().enumerate() {
        let (i, new) = (*r as usize, [s.open[k], s.high[k], s.low[k], s.close[k]]);
        if new != [bars.open[i], bars.high[i], bars.low[i], bars.close[i]] {
            repaired.push((*r, new));
        }
    }
    Kept { sid: x.sid, rows: x.stock.row, factor: x.factor, unexplained: x.unexplained }
}

struct Adjustment {
    kept: Vec<Kept>,
    repaired: Repaired,
    found: Found,
    splits: Vec<RawSplit>,
}

fn adjust_all(g: &Ground, hand: &Hand, input: &Input, fails: &Fails) -> Res<Adjustment> {
    let files: Vec<PathBuf> = ["filings.parquet", "filings_missing.parquet"].iter().filter_map(|f| input.there(&format!("external/sec_filings/{f}"))).collect();
    let filings = read_filings(&files)?;
    let ids = input.companies(&g.all, hand, &g.history)?;
    let mut taken: HashMap<Ticker, HashSet<Sid>> = HashMap::new();
    g.all.iter().for_each(|l| {
        taken.entry(base(&l.sid).into()).or_default().insert(l.sid.clone());
    });
    let known = |l: &Listing| (l.sid.clone(), Known { cusips: l.cusips.iter().map(|c| c.as_str().into()).collect(), cik: ids.get(&l.sid).copied() });
    let b = Builder {
        matcher: Matcher {
            history: &g.history, splits: SplitBook::new(&g.actions), payments: payments(&g.actions, hand, |t, ex| g.spun_off(t, ex)),
            market: input.market(&g.bars)?, confirmed: &hand.large_move,
        },
        evidence: Evidence::new(&g.actions, &g.history, fails, filings), hand, by_hand: days_by_hand(hand, &g.bars, &g.delivered)?,
        known: g.all.iter().map(known).collect(), taken,
    };
    let (mut kept, mut repaired) = (Vec::new(), Repaired::new());
    let found = b.all(&g.bars, &g.rows, |x| {
        kept.push(keep(&g.bars, x, &mut repaired));
        Ok(())
    })?;
    kept.sort_by(|a, b| a.sid.cmp(&b.sid));
    Ok(Adjustment { kept, repaired, found, splits: raw_splits(g, &b) })
}

/// Works out the whole history. Writes nothing.
pub fn build(input: &Input) -> Res<Built> {
    let t = std::time::Instant::now();
    // a folder without files holds nothing
    let hand = match &input.entries {
        Some(f) if !f.is_dir() => return Err(format!("{}: no such folder", f.display())),
        Some(f) => Hand::read(f)?,
        None => Hand::read(&input.at("no entries"))?,
    };
    let folders = [input.at("external/sec_fails"), input.at("external/sec_fails_more")];
    let mut g = ground(input, &hand, &t)?;
    let fails = otc::papers(&otc::files(&folders[..1])?)?;
    log(&t, "the SEC's fails files read");
    let Adjustment { kept, repaired, found, splits } = adjust_all(&g, &hand, input, &fails)?;
    for (r, [o, h, l, c]) in repaired {
        let i = r as usize;
        (g.bars.open[i], g.bars.high[i], g.bars.low[i], g.bars.close[i]) = (o, h, l, c);
    }
    log(&t, &format!("{} stocks adjusted", kept.len()));
    let traded = traded(&g.bars, &kept);
    let data_end = traded.iter().map(|t| t.last).max().ok_or("no stock is left")?;
    let back = Background { listings: &g.all, kinds: &g.kinds, cuts: &found.cuts, hand: &hand, fails: &fails, papers: kinds::Papers::new()? };
    let mut finals = back.finals(&traded, data_end)?;
    let ends = listings::ends(&finals, &traded);
    let symbols = ends.iter().map(|e| e.1.symbol.clone()).collect();
    let cusips = ends.iter().flat_map(|e| e.1.cusips.iter().filter(|c| c.len() == 9).cloned()).collect();
    let book = otc::Book::new(otc::rows_of(&otc::files(&folders)?, &symbols, &cusips)?, splits_listed(&g.actions));
    listings::with_otc(&mut finals, &ends, &book, &sessions_of(&g.bars, &kept), &hand.otc_reviewed)?;
    log(&t, &format!("{} listings settled, {} of them looked up over the counter", finals.len(), ends.len()));
    Ok(Built { bars: g.bars, kept, finals, securities: g.securities, found, splits, joined: g.joined, sp500_fixes: g.sp500_fixes })
}

/// A file of a history: the history itself, or one of its side files.
pub fn file(folder: &Path, name: &str, part: &str) -> PathBuf {
    folder.join(if part.is_empty() { format!("{name}.parquet") } else { format!("{name}_{part}.parquet") })
}
