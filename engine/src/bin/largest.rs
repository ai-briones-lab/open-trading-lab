//! The largest companies in equal parts, chosen anew every month (`tl_engine::largest`), in an account with a broker's fees, on daily prices.
//!
//! `largest --config FILE --out DIR`. The config names the daily history, the trading days and the list of candidates (`day,sid,shares` a line: the last trading day
//! of a month, a stock, its number of shares as known on that day). Runs once for each of `costs_bp` (half the spread, in hundredths of a percent).
//! Writes the account by day (`account.parquet`), every fill (`fills.parquet`), the sums (`summary.json`) and the config. Dates from the holdout on (`replay::HOLDOUT_FROM`) are refused.
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use tl_engine::account::{Account, Limits, StrategyId};
use tl_engine::barfeed::Watched;
use tl_engine::calendar::{read_sessions, Day};
use tl_engine::config::Config;
use tl_engine::dayfeed::{day_feed, read_prices};
use tl_engine::engine::{run_floors, Entry, Floor, FloorResult, Seat};
use tl_engine::fees::{Finra, Plan, Schedule};
use tl_engine::history::{load, HistoryFiles};
use tl_engine::house::{AccountId, House};
use tl_engine::largest::{Counts, Largest, Rules, Worth};
use tl_engine::replay::Res;
use tl_engine::table::{dates, numbers, times, words, write};
use tl_engine::types::*;
use tl_engine::units::{StockId, Usd};

const ACCOUNT: AccountId = AccountId(1);
const ME: StrategyId = StrategyId(1);

/// The candidates by day, by their names.
fn read_counts(path: &Path, first: Day, last: Day) -> Res<BTreeMap<Day, Vec<(String, f64)>>> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut out: BTreeMap<Day, Vec<(String, f64)>> = BTreeMap::new();
    for line in text.lines().skip(1) {
        let wrong = || format!("{}: not a candidate: {line:?}", path.display());
        let [day, sid, shares] = line.split(',').collect::<Vec<_>>()[..] else { return Err(wrong()) };
        let (day, shares) = (Day::parse(day)?, shares.parse::<f64>().ok().filter(|n| *n > 0.0).ok_or_else(wrong)?);
        if (first..=last).contains(&day) {
            out.entry(day).or_default().push((sid.into(), shares));
        }
    }
    Ok(out)
}

fn floor(c: &Config, cost_bp: f64, stocks: usize, strategy: Largest) -> Res<Floor> {
    let limits = Limits { order: 1.0, stock: 1.0, from_price: 1.0, orders_a_minute: 100_000, market_room: Some(0.0), day_loss: None };
    let schedule = Schedule { plan: Plan::Tiered, finra: Finra::From2027 };
    let account = Account::new(Usd::new(c.number("cash")?), schedule, limits, BTreeMap::from([(ME, 1.0)]));
    Ok(Floor {
        name: format!("{cost_bp}"),
        delays: Delays { feed: 0, decide: 0, order: 0, report: 0 },
        rules: FillRules { market: MarketRule::RestUnfilled, limit: LimitRule::Middle, stale_after: None },
        bars: Some(BarRule { market: Some(cost_bp * 1e-4), ..BarRule::both(c.number("of_volume")?) }),
        house: House::new(BTreeMap::from([(ACCOUNT, account)]), None),
        stocks: (0..stocks as u32).map(StockId).collect(),
        seats: vec![Seat { account: ACCOUNT, id: ME, strategy: Box::new(strategy) }],
    })
}

/// Return a year, by year, and the deepest fall from a high, by the values at the close.
fn sums(cash: f64, w: &[Worth]) -> Value {
    let (mut top, mut fall, mut before) = (cash, 0.0_f64, cash);
    let mut years: BTreeMap<i32, f64> = BTreeMap::new();
    for x in w {
        let v = x.worth.dollars();
        top = top.max(v);
        fall = fall.min(v / top - 1.0);
        *years.entry(x.day.ymd().0).or_insert(1.0) *= v / before;
        before = v;
    }
    let long = w.first().zip(w.last()).map_or(1.0, |(a, b)| (b.day.0 - a.day.0) as f64 / 365.25);
    let years: BTreeMap<String, f64> = years.into_iter().map(|(y, r)| (y.to_string(), r - 1.0)).collect();
    json!({"end": before, "a_year": (before / cash).powf(1.0 / long) - 1.0, "deepest_fall": fall, "by_year": years})
}

/// Orders by how they ended, and the fees.
fn orders(r: &FloorResult) -> Value {
    let mut done: BTreeMap<String, usize> = BTreeMap::new();
    for o in &r.lane.orders {
        *done.entry(format!("{:?}", o.done)).or_default() += 1;
    }
    let traded: f64 = r.lane.fills.iter().map(|f| f.qty as f64 * f.price).sum();
    let fees: f64 = r.booked.iter().map(|b| if let Entry::Trade(t) = b.2 { t.fee.dollars() } else { 0.0 }).sum();
    json!({"orders": done, "dollars_traded": traded, "fees": fees})
}

fn main() -> Res<()> {
    const USAGE: &str = "largest --config FILE --out DIR";
    let a: Vec<String> = std::env::args().skip(1).collect();
    let given: HashMap<&str, &str> = a.chunks_exact(2).map(|p| (p[0].as_str(), p[1].as_str())).collect();
    let (Some(config), Some(out), 4) = (given.get("--config"), given.get("--out"), a.len()) else { return Err(USAGE.into()) };
    let (c, text) = Config::read(Path::new(config))?;
    let out = PathBuf::from(out);
    std::fs::create_dir_all(&out).map_err(|e| format!("{}: {e}", out.display()))?;

    let (first, last) = (c.day("first")?, c.day("last")?);
    let mut named = read_counts(&c.file("candidates")?, first, last)?;
    let sids: Vec<String> = named.values().flatten().map(|x| x.0.clone()).collect::<BTreeSet<_>>().into_iter().collect();
    // the ids come from the history: one built from less evidence may have a company under another one
    let found = read_prices(&c.file("history")?, &sids, first, last)?;
    let (there, missing): (Vec<_>, Vec<_>) = sids.into_iter().zip(found).partition(|x| !x.1.is_empty());
    let (sids, prices): (Vec<String>, Vec<_>) = there.into_iter().unzip();
    if !missing.is_empty() {
        let missing: Vec<String> = missing.into_iter().map(|x| x.0).collect();
        eprintln!("left out, the history does not have them: {}", missing.join(", "));
        named.values_mut().for_each(|l| l.retain(|x| !missing.contains(&x.0)));
    }
    let history = load(&HistoryFiles { daily: c.file("history")?, tickers: None }, &sids.iter().cloned().collect(), Day(last.0 + 1))?;
    let place: HashMap<&str, SymId> = sids.iter().map(String::as_str).zip(0..).collect();
    let counts: Counts = named.iter().map(|(d, l)| (*d, l.iter().map(|(s, n)| (place[s.as_str()], *n)).collect())).collect();
    let watched: Vec<Watched> = history.into_iter().map(|(sid, stock)| Watched { sid, stock, spans: vec![(first, last)] }).collect();
    let sessions = read_sessions(&c.file("sessions")?)?;
    let mut feed = day_feed(&watched, &prices, &sessions, first, last)?;

    let rules = Rules { n: c.count("n")? as usize, invested: c.number("invested")? };
    let costs: Vec<f64> = c.list("costs_bp")?.iter().map(|x| x.as_f64().ok_or("config: costs_bp are numbers")).collect::<Result<_, _>>()?;
    let (mut floors, mut worth) = (Vec::new(), Vec::new());
    for &cost in &costs {
        let (strategy, w) = Largest::new(rules, counts.clone());
        floors.push(floor(&c, cost, sids.len(), strategy)?);
        worth.push(w);
    }
    let names: Vec<Name> = sids.iter().map(|s| Name { symbol: s.clone(), t_active: Ts::MIN }).collect();
    let (_, results) = run_floors(&mut feed, &names, floors, first.at(0), Day(last.0 + 1).at(0));

    let (mut by_day, mut fills, mut all) = (Vec::new(), Vec::new(), serde_json::Map::new());
    for (r, w) in results.iter().zip(&worth) {
        if let Some(m) = r.misfits.first() {
            return Err(format!("{} reports do not fit the account, the first: {m:?}", r.misfits.len()));
        }
        let w = w.lock().map_err(|e| e.to_string())?;
        let mut s = sums(c.number("cash")?, &w);
        s["trading"] = orders(r);
        all.insert(format!("cost {} bp", r.lane.name), s);
        by_day.extend(w.iter().map(|x| (r.lane.name.clone(), *x)));
        fills.extend(r.lane.fills.iter().map(|f| (r.lane.name.clone(), *f)));
    }
    write(&out.join("account.parquet"), vec![
        ("cost_bp", words(by_day.iter().map(|x| x.0.clone()))),
        ("date", dates(by_day.iter().map(|x| x.1.day))),
        ("worth", numbers(by_day.iter().map(|x| x.1.worth.dollars()))),
        ("stocks", numbers(by_day.iter().map(|x| x.1.stocks as f64))),
    ])?;
    write(&out.join("fills.parquet"), vec![
        ("cost_bp", words(fills.iter().map(|x| x.0.clone()))),
        ("sid", words(fills.iter().map(|x| sids[x.1.sym as usize].clone()))),
        ("t", times(fills.iter().map(|x| x.1.ts))),
        ("side", words(fills.iter().map(|x| format!("{:?}", x.1.side)))),
        ("shares", numbers(fills.iter().map(|x| x.1.qty as f64))),
        ("price", numbers(fills.iter().map(|x| x.1.price))),
    ])?;
    let sums = serde_json::to_string_pretty(&Value::Object(all)).map_err(|e| e.to_string())?;
    std::fs::write(out.join("summary.json"), &sums).map_err(|e| e.to_string())?;
    std::fs::write(out.join("config.json"), text).map_err(|e| e.to_string())?;
    println!("{sums}");
    Ok(())
}
