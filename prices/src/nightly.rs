//! The first download (`start`), and the nightly update after the close: what is missing since the last good run, so that a missed night mends itself.
//!
//! `start` takes minute bars for the tickers it is told, and daily bars of every listed stock when asked to; the updates then go on with the same ones.
//!
//! In this order: the asset list, corporate actions, daily bars of every live ticker, new listings (a new list at most weekly), minute bars. Each
//! part's place in `bars/1Min/market/nightly.json` moves on only when the part succeeded.
//!
//! Daily and minute bars start at the day of the last run, so that what Alpaca corrected after it takes the place of the first version.
//!
//! Corporate actions are filed by the year of their process date, which is the day of payment: a dividend of December paid in January is in the
//! file of the next year, so that year is always asked for too. An action whose process date moves to another year is taken out of the old one.
use crate::alpaca::{Host, Source};
use crate::columns::{scan, Table};
use crate::download::{daily, daily_history, minutes, sets, ticker_list, Set, Utc, Window, DAILY};
use crate::files::{About, Store};
use crate::loose::{self, Object, Whole};
use crate::securities::plain_ticker;
use crate::{Res, Ticker};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap, HashSet};
use tl_engine::calendar::Day;

/// The free plan refuses data younger than 15 minutes.
const EMBARGO: i64 = 16 * 60;
/// Days before the last run from which actions are asked for again: some are published late.
const OVERLAP: i32 = 14;
/// A ticker traded in this many days is still asked for, so that a company that left lately gets its last month whole.
const LIVE_DAYS: i32 = 40;
const NEW_LIST_DAYS: i32 = 7;
const FIRST_YEAR: i32 = 2016;
const STATE: &str = "bars/1Min/market/nightly.json";
const MINUTE_LISTS: [&str; 2] = ["bars/1Min/market/universe.txt", "bars/1Min/market/added.txt"];
const ADDED: &str = MINUTE_LISTS[1];
/// In the state after `start`: minute bars only for the tickers of the list, not for every stock.
const CHOSEN: &str = "minutes_of_the_list_only";
const TRADING_DAYS: &str = "reference/market_days.csv";

fn text<'a>(o: &'a Object, k: &str) -> Option<&'a str> {
    o.get(k).and_then(Value::as_str)
}

/// The asset list as it is today, also kept by date.
fn assets(source: &dyn Source, store: &Store, today: Day) -> Res<Vec<Object>> {
    let t = source.get(Host::Trading, "/v2/assets", &[("asset_class", "us_equity")]).map_err(|x| x.text())?;
    let mut rows: Vec<Object> = serde_json::from_str(&t).map_err(|x| format!("the asset list cannot be read: {x}"))?;
    for r in &mut rows {
        let list = r.get("attributes").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).collect::<Vec<_>>().join(",");
        r.insert("attributes".into(), json!(list));
        r.insert("snapshot_date".into(), json!(today.to_string()));
    }
    if rows.is_empty() {
        return Err("the asset list is empty".into());
    }
    let table = loose::table(&rows, Whole::Kept)?;
    store.write_table("alpaca/assets.parquet", &table, None)?;
    store.write_table(&format!("alpaca/assets/{today}.parquet"), &table, None)?;
    Ok(rows)
}

/// The tickers listed on an exchange, without codes, rights and the names of tickers given to another company.
fn listed(assets: &[Object], active: bool) -> BTreeSet<Ticker> {
    let ours = |a: &&Object| text(a, "exchange") != Some("OTC") && (!active || text(a, "status") == Some("active"));
    assets.iter().filter(ours).filter_map(|a| text(a, "symbol")).filter(|s| plain_ticker(s)).map(Ticker::from).collect()
}

/// Every ticker there is a trace of: the asset list, over the counter too, and the corporate actions. The asset list alone forgets many companies that
/// were taken over or delisted, and a test on what is left looks better than it was.
fn ever_listed(store: &Store, assets: &[Object]) -> Res<BTreeSet<Ticker>> {
    let mut out: BTreeSet<Ticker> = assets.iter().filter_map(|a| text(a, "symbol")).filter(|s| plain_ticker(s)).map(Ticker::from).collect();
    for n in store.names("corporate_actions")?.iter().filter(|n| n.ends_with(".parquet")) {
        let Some(p) = store.find(&format!("corporate_actions/{n}")) else { continue };
        for o in loose::read(&p)? {
            let named = o.iter().filter(|(k, _)| k.ends_with("symbol")).filter_map(|(_, v)| v.as_str());
            out.extend(named.filter(|s| plain_ticker(s)).map(Ticker::from));
        }
    }
    Ok(out)
}

/// The tickers worth asking for: listed and active ones, and those traded in the last `LIVE_DAYS`.
fn live(store: &Store, assets: &[Object], now: Utc) -> Res<Vec<Ticker>> {
    let mut out = listed(assets, true);
    let since = now.minus(LIVE_DAYS as i64 * 86_400);
    for year in since.date().ymd().0..=now.date().ymd().0 {
        let folder = format!("{DAILY}/year={year}");
        for n in store.names(&folder)?.iter().filter(|n| n.ends_with(".parquet")) {
            let Some(p) = store.find(&format!("{folder}/{n}")) else { continue };
            scan(&p, &["symbol", "timestamp", "volume"], |b| {
                let t = Table::of(&p, b.clone());
                let (s, time, v) = (t.text("symbol")?, t.time("timestamp")?, t.number("volume")?);
                let there = |i: &usize| time[*i].is_some_and(|x| x >= since.0) && v[*i].is_some_and(|v| v > 0.0);
                out.extend((0..s.len()).filter(there).filter_map(|i| s[i].clone()));
                Ok(())
            })?;
        }
    }
    Ok(out.into_iter().collect())
}

#[derive(Deserialize)]
struct ActionPage {
    corporate_actions: Option<HashMap<String, Vec<Object>>>,
    next_page_token: Option<String>,
}

/// Every corporate action processed between two days; lists are kept as text.
fn fetch_actions(source: &dyn Source, from: Day, to: Day) -> Res<Vec<Object>> {
    let (from, to, mut token, mut out) = (from.to_string(), to.to_string(), None::<String>, Vec::new());
    loop {
        let mut q = vec![("start", from.as_str()), ("end", to.as_str()), ("limit", "1000")];
        q.extend(token.as_deref().map(|t| ("page_token", t)));
        let t = source.get(Host::Data, "/v1/corporate-actions", &q).map_err(|x| x.text())?;
        let p: ActionPage = serde_json::from_str(&t).map_err(|x| format!("a page of corporate actions cannot be read: {x}"))?;
        let mut kinds: Vec<_> = p.corporate_actions.unwrap_or_default().into_iter().collect();
        kinds.sort_by(|a, b| a.0.cmp(&b.0));
        for (kind, items) in kinds {
            for item in items {
                let mut o = Object::from_iter([("type".to_string(), json!(kind))]);
                o.extend(item);
                out.push(o);
            }
        }
        token = p.next_page_token.filter(|t| !t.is_empty());
        if token.is_none() {
            return Ok(out);
        }
    }
}

type Key = (Option<String>, Option<String>);

fn key(o: &Object) -> Key {
    let of = |k| text(o, k).map(String::from);
    (of("type"), of("id"))
}

/// The corporate actions from two weeks before `since` to the end of next year, merged by id into the year files.
fn actions(source: &dyn Source, store: &Store, since: Day, today: Day) -> Res<usize> {
    let since = Day(since.0 - OVERLAP);
    let path = |y: i32| format!("corporate_actions/{y}.parquet");
    let years: Vec<i32> = (since.ymd().0..=today.ymd().0 + 1).collect();
    let mut news: Vec<(i32, Day, Vec<Object>)> = Vec::new();
    for &y in &years {
        if !store.complete(&path(y))? {
            let first = Day::civil(y, 1, 1);
            let from = if store.find(&path(y)).is_some() { since.max(first) } else { first };
            news.push((y, from, fetch_actions(source, from, Day::civil(y, 12, 31))?));
            if years.len() > 2 {
                eprintln!("corporate actions of {y}");
            }
        }
    }
    let mut at: HashMap<Key, i32> = HashMap::new();
    news.iter().for_each(|(y, _, v)| v.iter().for_each(|o| {
        at.insert(key(o), *y);
    }));
    let mut n = 0;
    for (y, from, new) in news {
        let mut all = store.find(&path(y)).map(|p| loose::read(&p)).transpose()?.unwrap_or_default();
        n += new.len();
        all.extend(new);
        // of two records with one id the later stands, and none that has moved to another year
        let mut seen: HashSet<Key> = HashSet::new();
        let keep: Vec<bool> = all.iter().rev().map(|o| {
            let k = key(o);
            at.get(&k).is_none_or(|x| *x == y) && seen.insert(k)
        }).collect();
        let mut keep = keep.iter().rev();
        all.retain(|_| keep.next() == Some(&true));
        if all.is_empty() && store.find(&path(y)).is_none() {
            continue;
        } else if all.is_empty() {
            return Err(format!("no corporate action of {y} would be left"));
        }
        let about = json!({
            "year": y, "fetched_at": Utc::now().exact(), "complete": Day::civil(y, 12, 31).0 < today.0 - 7, "rows": all.len(), "since": from.to_string(),
        });
        store.write_table(&path(y), &loose::table(&all, Whole::AsDecimal)?, about.as_object())?;
    }
    Ok(n)
}

/// Listed tickers that no list holds become a new one, at most once a week, and get their daily bars from the first year on.
fn new_listings(source: &dyn Source, store: &Store, assets: &[Object], today: Day, to: Utc, workers: usize) -> Res<usize> {
    let all = sets(store)?;
    let known: HashSet<&Ticker> = all.iter().flat_map(|s| &s.tickers).collect();
    let new: Vec<Ticker> = listed(assets, false).into_iter().filter(|t| !known.contains(t)).collect();
    if new.is_empty() || all.iter().filter_map(|s| s.created).max().is_some_and(|d| today.0 - d.0 < NEW_LIST_DAYS) {
        return Ok(0);
    }
    if all.is_empty() {
        return Err(format!("{DAILY}/universe.txt is missing"));
    }
    let number = all.iter().filter_map(|s| s.prefix.strip_prefix("ext")?.parse::<u32>().ok()).max().unwrap_or(0) + 1;
    let set = Set { prefix: format!("ext{number:02}"), tickers: new, size: 100, created: Some(today) };
    let lines = format!("# batch_size={} created={today}\n{}\n", set.size, set.tickers.join("\n"));
    store.write_text(&format!("{DAILY}/universe-{}.txt", set.prefix), &lines)?;
    let failed = daily_history(source, store, &set, FIRST_YEAR, to, workers);
    if failed.is_empty() { Ok(set.tickers.len()) } else { Err(failed.join("; ")) }
}

/// The lists made by an earlier run whose history was not fetched whole then.
fn unfinished(source: &dyn Source, store: &Store, to: Utc, workers: usize) -> Res<()> {
    let year = to.date().ymd().0;
    for s in sets(store)?.iter().filter(|s| s.created.is_some()) {
        let files = s.tickers.len().div_ceil(s.size);
        let missing = (0..files).any(|k| store.find(&format!("{DAILY}/year={year}/{}-{k:04}.parquet", s.prefix)).is_none());
        if missing {
            let failed = daily_history(source, store, s, FIRST_YEAR, to, workers);
            if !failed.is_empty() {
                return Err(failed.join("; "));
            }
        }
    }
    Ok(())
}

fn minute_bars(source: &dyn Source, store: &Store, live: &[Ticker], chosen: bool, w: Window, today: Day, workers: usize) -> Res<usize> {
    let Window { from: since, to } = w;
    let mut known: HashSet<Ticker> = HashSet::new();
    for f in MINUTE_LISTS {
        known.extend(ticker_list(&store.text(f)?.unwrap_or_default()));
    }
    if known.is_empty() {
        return Err(format!("{} is missing", MINUTE_LISTS[0]));
    }
    let (rest, new): (Vec<Ticker>, Vec<Ticker>) = live.iter().cloned().partition(|t| known.contains(t));
    let new = if chosen { Vec::new() } else { new };
    let whole = Window { from: Utc::midnight(Day::civil(FIRST_YEAR, 1, 1)), to };
    let (n, mut failed) = minutes(source, store, &new, whole, 50, workers);
    if failed.is_empty() && !new.is_empty() {
        let lines: String = new.iter().map(|t| format!("{t}  # {today}\n")).collect();
        store.write_text(ADDED, &(store.text(ADDED)?.unwrap_or_default() + &lines))?;
    }
    // the last day is asked for whole again: Alpaca corrects trades in the hours after the close
    let (m, more) = minutes(source, store, &rest, Window { from: Utc::midnight(since.new_york()), to }, 200, workers);
    failed.extend(more);
    if failed.is_empty() { Ok(n + m) } else { Err(failed.join("; ")) }
}

/// The whole update. Returns what failed, by part.
pub fn update(source: &dyn Source, store: &Store, workers: usize) -> Res<Vec<String>> {
    let t = std::time::Instant::now();
    let now = Utc::now();
    let (today, to) = (now.date(), now.minus(EMBARGO));
    let mut state: About = match store.text(STATE)? {
        Some(s) => serde_json::from_str(&s).map_err(|x| format!("{STATE}: {x}"))?,
        None => return Err(format!("{STATE} is missing: `market start` makes the first download")),
    };
    let known = |k: &str| state.get(k).and_then(Value::as_str).map(String::from).ok_or_else(|| format!("{STATE} has no {k}"));
    let (acted, dailies, minutely) = (Day::parse(&known("corp_actions_through")?)?, Utc::parse(&known("daily_through")?)?, Utc::parse(&known("through")?)?);
    let chosen = state.get(CHOSEN) == Some(&Value::Bool(true));
    // a folder without daily bars has none to go on with
    let has_daily = !chosen || !sets(store)?.is_empty();
    let list = assets(source, store, today)?;
    let live = live(store, &list, now)?;
    let mut failed = Vec::new();
    let mut part = |what: &str, r: Res<usize>, moved: Vec<(&str, Value)>| -> Res<()> {
        match r {
            Ok(n) => {
                eprintln!("{:6.1} s  {what}: {n}", t.elapsed().as_secs_f64());
                if !moved.is_empty() {
                    moved.into_iter().for_each(|(k, v)| {
                        state.insert(k.into(), v);
                    });
                    store.write_text(STATE, &format!("{:#}\n", Value::Object(state.clone())))?;
                }
            }
            Err(x) => {
                eprintln!("{:6.1} s  {what} failed: {x}", t.elapsed().as_secs_f64());
                failed.push(format!("{what}: {x}"));
            }
        }
        Ok(())
    };
    part("corporate actions", actions(source, store, acted, today), vec![("corp_actions_through", json!(today.to_string()))])?;
    if has_daily {
        part("daily bars", daily(source, store, &live, dailies, to, workers), vec![("daily_through", json!(to.exact()))])?;
        part("lists left unfinished", unfinished(source, store, to, workers).map(|()| 0), vec![])?;
        part("new listings", new_listings(source, store, &list, today, to, workers), vec![])?;
    }
    let moved = vec![("through", json!(to.exact())), ("symbols", json!(live.len()))];
    part("minute bars", minute_bars(source, store, &live, chosen, Window { from: minutely, to }, today, workers), moved)?;
    Ok(failed)
}

#[derive(Deserialize)]
struct TradingDay {
    date: String,
    open: String,
    close: String,
}

/// The trading days with the minutes at which they open and close, New York, to the end of next year.
fn trading_days(source: &dyn Source, store: &Store, first: Day, today: Day) -> Res<usize> {
    let (from, to) = (first.to_string(), Day::civil(today.ymd().0 + 1, 12, 31).to_string());
    let t = source.get(Host::Trading, "/v2/calendar", &[("start", &from), ("end", &to)]).map_err(|x| x.text())?;
    let days: Vec<TradingDay> = serde_json::from_str(&t).map_err(|x| format!("the trading days cannot be read: {x}"))?;
    if days.is_empty() || days.windows(2).any(|d| d[0].date >= d[1].date) {
        return Err("the trading days are missing or not in order".into());
    }
    let minute = |x: &str| {
        let (h, m) = x.split_once(':')?;
        Some(h.parse::<i64>().ok()? * 60 + m.parse::<i64>().ok()?)
    };
    let mut out = String::from("date,open,close\n");
    for d in &days {
        let (Some(open), Some(close)) = (minute(&d.open), minute(&d.close)) else { return Err(format!("{}: open {} and close {}", d.date, d.open, d.close)) };
        out += &format!("{},{open},{close}\n", Day::parse(&d.date)?);
    }
    store.write_text(TRADING_DAYS, &out)?;
    Ok(days.len())
}

/// What the first download is asked for.
pub struct Wanted {
    /// Minute bars of these.
    pub tickers: Vec<Ticker>,
    /// The year from which on.
    pub first_year: i32,
    /// Also the daily bars of every stock there was, delisted ones included, from 2016 on.
    pub daily: bool,
}

/// The first download into an empty folder; run again after an interruption, it goes on with what is missing. Writes the state from which `update`
/// goes on only when nothing failed. Returns what failed.
pub fn start(source: &dyn Source, store: &Store, want: &Wanted, workers: usize) -> Res<Vec<String>> {
    let now = Utc::now();
    let (today, to) = (now.date(), now.minus(EMBARGO));
    if let Some(s) = store.text(STATE)? {
        let state: About = serde_json::from_str(&s).map_err(|x| format!("{STATE}: {x}"))?;
        if state.get(CHOSEN) != Some(&Value::Bool(true)) {
            return Err(format!("{STATE} is there already: `market nightly` goes on from it"));
        }
    }
    if want.tickers.is_empty() || !(FIRST_YEAR..=today.ymd().0).contains(&want.first_year) {
        return Err(format!("tickers and a year from {FIRST_YEAR} on are needed"));
    }
    let list = assets(source, store, today)?;
    let there: HashSet<&str> = list.iter().filter_map(|a| text(a, "symbol")).collect();
    if let Some(t) = want.tickers.iter().find(|t| !there.contains(&***t)) {
        return Err(format!("{t} is not listed"));
    }
    eprintln!("{} trading days", trading_days(source, store, Day::civil(FIRST_YEAR, 1, 1), today)?);
    eprintln!("{} corporate actions", actions(source, store, Day(Day::civil(FIRST_YEAR, 1, 1).0 + OVERLAP), today)?);
    let mut failed = Vec::new();
    // tickers asked for in an earlier run stay in the list
    let mut all: BTreeSet<Ticker> = ticker_list(&store.text(MINUTE_LISTS[0])?.unwrap_or_default()).into_iter().collect();
    all.extend(want.tickers.iter().cloned());
    let all: Vec<Ticker> = all.into_iter().collect();
    let whole = Window { from: Utc::midnight(Day::civil(want.first_year, 1, 1)), to };
    // a few tickers a request, so that the threads have something to share
    let (n, bad) = minutes(source, store, &all, whole, 1, workers);
    eprintln!("{n} minute bars of {} tickers", all.len());
    failed.extend(bad);
    store.write_text(MINUTE_LISTS[0], &format!("{}\n", all.join("\n")))?;
    if want.daily && sets(store)?.is_empty() {
        let every: Vec<Ticker> = ever_listed(store, &list)?.into_iter().collect();
        store.write_text(&format!("{DAILY}/universe.txt"), &format!("# batch_size=200\n{}\n", every.join("\n")))?;
    }
    for s in sets(store)? {
        eprintln!("daily bars of {} tickers", s.tickers.len());
        failed.extend(daily_history(source, store, &s, FIRST_YEAR, to, workers));
    }
    if failed.is_empty() {
        let state = json!({"corp_actions_through": today.to_string(), "daily_through": to.exact(), "through": to.exact(), "symbols": all.len(), CHOSEN: true});
        store.write_text(STATE, &format!("{state:#}\n"))?;
    }
    Ok(failed)
}
