//! `scan day --data DIR --recorded DIR --rules FILE --day D --out FILE`: the scanner on the minutes that `record` stored of a day.
//! `scan list --data DIR --rules FILE --day D --out FILE`: every stock that a rule could find, as it is known before the day, and why one is unfit.
//! `scan years --data DIR --rules FILE --from D --to D --out FILE`: on the downloaded minutes, a month at a time.
//!
//! One line a find (`record::finds`). `--rules`: `tl_engine::scan`, `examples/scanner.json`. `--data` holds a history, as for `record`.
use rayon::prelude::*;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use tl_engine::calendar::{read_sessions, Day, Session};
use tl_engine::replay::HOLDOUT_FROM;
use tl_engine::scan::{Before, Hit, Rule, Scanner, Unfit};
use tl_engine::types::SymId;
use tl_prices::record::before::{compare_closes, highest, read, rules, Reference};
use tl_prices::record::finds::{line, HEAD};
use tl_prices::record::minutes::{downloaded, recorded, Minutes};
use tl_prices::{Res, Ticker};

const USE: &str = "scan day --data DIR --recorded DIR --rules FILE --day D --out FILE
scan list --data DIR --rules FILE --day D --out FILE
scan years --data DIR --rules FILE --from D --to D --out FILE";
const HISTORY: &str = "stocks";

fn scan(session: Session, rules: &[Rule], stocks: &BTreeMap<Ticker, Before>, minutes: &Minutes) -> Res<Vec<Hit>> {
    let mut s = Scanner::new(session, rules.to_vec(), stocks.values().copied().map(Some).collect());
    Ok(minutes.values().map(|m| s.minute(m)).collect::<Res<Vec<_>>>()?.concat())
}

fn list(data: &Path, day: Day, rules: &[Rule]) -> Res<String> {
    let line = |(t, b): (&Ticker, &Before)| format!("{t},{},{},{}\n", b.close.dollars(), b.usual, b.unfit.map_or("", Unfit::name));
    Ok(String::from("symbol,close,usual,unfit\n") + &read(data, &Reference::read(data, HISTORY)?, &[day], highest(rules))?.remove(0).iter().map(line).collect::<String>())
}

fn day(data: &Path, store: &Path, sessions: &[Session], day: Day, rules: &[Rule]) -> Res<String> {
    let session = sessions.iter().find(|s| s.day == day).ok_or_else(|| format!("{day} is no trading day"))?;
    let mut stocks = read(data, &Reference::read(data, HISTORY)?, &[day], highest(rules))?.remove(0);
    compare_closes(data, sessions, day, &mut stocks)?;
    let names: Vec<Ticker> = stocks.keys().cloned().collect();
    Ok(scan(*session, rules, &stocks, &recorded(store, day, &names)?)?.iter().map(|h| line(day, &names, rules, h)).collect())
}

/// The days of one month. Only stock-days whose highest price allows a find are kept in memory.
fn month(data: &Path, reference: &Reference, rules: &[Rule], sessions: &[Session], days: &[Session]) -> Res<String> {
    let dates: Vec<Day> = days.iter().map(|s| s.day).collect();
    // a stock whose highest price of the day is less above yesterday's close cannot be found
    let least = 1.0 + rules.iter().map(|r| r.up).fold(f64::INFINITY, f64::min);
    let known = read(data, reference, &dates, highest(rules))?;
    let mut by_stock: BTreeMap<&Ticker, Vec<usize>> = BTreeMap::new();
    known.iter().enumerate().for_each(|(i, k)| k.keys().for_each(|t| by_stock.entry(t).or_default().push(i)));
    let stocks: Vec<(&Ticker, Vec<usize>)> = by_stock.into_iter().collect();
    let one = |(t, at): &(&Ticker, Vec<usize>)| -> Res<Vec<(usize, Ticker, Vec<_>)>> {
        let wanted: Vec<Day> = at.iter().map(|&i| dates[i]).collect();
        let rose = |i: usize, bars: &[tl_engine::types::Bar]| bars.iter().any(|b| b.high >= least * known[i][*t].close.dollars());
        let read = downloaded(data, t, 0, &wanted)?;
        Ok(at.iter().zip(read).filter(|(&i, (_, b))| rose(i, b)).map(|(&i, (_, b))| (i, (*t).clone(), b)).collect())
    };
    let mut kept = vec![BTreeMap::new(); days.len()];
    for (i, t, bars) in stocks.par_iter().map(one).collect::<Res<Vec<_>>>()?.into_iter().flatten() {
        kept[i].insert(t, bars);
    }
    let mut out = String::new();
    for (i, bars) in kept.into_iter().enumerate() {
        let mut stocks: BTreeMap<Ticker, Before> = bars.keys().map(|t| (t.clone(), known[i][t])).collect();
        compare_closes(data, sessions, dates[i], &mut stocks)?;
        let names: Vec<Ticker> = stocks.keys().cloned().collect();
        let mut minutes = Minutes::new();
        for (sym, b) in bars.into_values().enumerate().flat_map(|(s, v)| v.into_iter().map(move |b| (s, b))) {
            minutes.entry(b.began()).or_default().push(tl_engine::types::Bar { sym: sym as SymId, ..b });
        }
        out.extend(scan(days[i], rules, &stocks, &minutes)?.iter().map(|h| line(dates[i], &names, rules, h)));
    }
    Ok(out)
}

fn run() -> Res<()> {
    let mut a = std::env::args().skip(1);
    let what = a.next().ok_or(USE)?;
    let mut set: BTreeMap<String, String> = BTreeMap::new();
    while let Some(k) = a.next() {
        let v = a.next().ok_or_else(|| format!("{k} needs a value"))?;
        set.insert(k, v);
    }
    let mut take = |k: &str| set.remove(k).ok_or_else(|| format!("{k} is missing\n{USE}"));
    let (data, out) = (PathBuf::from(take("--data")?), PathBuf::from(take("--out")?));
    let rules = rules(Path::new(&take("--rules")?))?;
    let sessions = read_sessions(&data.join("reference/market_days.csv"))?;
    let mut text = String::from(HEAD);
    match what.as_str() {
        "day" => {
            let store = PathBuf::from(take("--recorded")?);
            text += &day(&data, &store, &sessions, Day::parse(&take("--day")?)?, &rules)?
        }
        "list" => text = list(&data, Day::parse(&take("--day")?)?, &rules)?,
        "years" => {
            let (from, to) = (Day::parse(&take("--from")?)?, Day::parse(&take("--to")?)?);
            if to >= Day::parse(HOLDOUT_FROM)? {
                return Err(format!("days from {HOLDOUT_FROM} on are kept back (`tl_engine::replay`); recorded ones are read with `scan day`"));
            }
            let days: Vec<Session> = sessions.iter().filter(|s| (from..=to).contains(&s.day)).copied().collect();
            let reference = Reference::read(&data, HISTORY)?;
            for m in days.chunk_by(|a, b| a.day.month() == b.day.month()) {
                text += &month(&data, &reference, &rules, &sessions, m)?;
            }
        }
        _ => return Err(USE.into()),
    }
    if let Some(k) = set.keys().next() {
        return Err(format!("unknown setting {k}\n{USE}"));
    }
    std::fs::write(&out, text).map_err(|x| format!("{}: {x}", out.display()))
}

fn main() {
    if let Err(x) = run() {
        eprintln!("{x}");
        std::process::exit(1);
    }
}
