//! A first look at an idea on minute bars (`tl_engine::ideas`): all its variants at every cost, in one pass. Not a verdict.
//!
//! `ideas --config FILE --out DIR`. Writes every trip (`trips.parquet`), the sums (`summary.json`) and the config. Dates from the holdout on (`replay::HOLDOUT_FROM`) are refused.
//! For funds and other tickers without a history of their own: dividends and splits come from Alpaca's list, which is not checked for stocks.
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tl_engine::calendar::{read_sessions, Day, Session};
use tl_engine::config::Config;
use tl_engine::engine::Lane;
use tl_engine::history::announced;
use tl_engine::ideas::{look, summary, write_trips, Looked, Period};
use tl_engine::noise_area::{Exit, NoiseArea, Rules, Steady};
use tl_engine::replay::Res;
use tl_engine::rsi_scalp::{self, RsiScalp};
use tl_engine::strategy::Strategy;
use tl_engine::types::*;
use tl_engine::vwap_trend::VwapTrend;

#[derive(Clone)]
enum Idea {
    NoiseArea(Rules),
    /// Dollars a position.
    VwapTrend(f64),
    RsiScalp(rsi_scalp::Rules),
}

impl Idea {
    fn read(c: &Config, variant: &str) -> Res<Idea> {
        let key = |k: &str| format!("variants.{variant}.{k}");
        match c.text("strategy")? {
            "noise_area" => Ok(Idea::NoiseArea(Rules {
                exit: match c.text(&key("exit"))? {
                    "band" => Exit::Band,
                    "vwap" => Exit::Vwap,
                    e => return Err(format!("config: exit is band or vwap, not {e}")),
                },
                days: if c.has(&key("days")) { c.count(&key("days"))? as usize } else { 14 },
                every: match c.has(&key("every")).then(|| c.count(&key("every"))).transpose()? {
                    Some(0) => return Err(format!("config: {} is minutes from check to check, not 0", key("every"))),
                    n => n.map_or(30, |n| n as usize),
                },
                dollars: c.number("dollars")?,
                steady: if c.has(&key("steady")) {
                    Some(Steady { daily: c.number(&key("steady.daily"))?, most: c.number(&key("steady.most"))? })
                } else {
                    None
                },
            })),
            "vwap_trend" => Ok(Idea::VwapTrend(c.number("dollars")?)),
            "rsi_scalp" => {
                let minutes = u32::try_from(c.count(&key("minutes"))?).ok().filter(|m| *m > 0).ok_or("config: minutes of a step")?;
                Ok(Idea::RsiScalp(rsi_scalp::Rules { minutes, dollars: c.number("dollars")? }))
            }
            s => Err(format!("config: no strategy {s}")),
        }
    }
    fn make(&self, sessions: &Arc<[Session]>) -> Box<dyn Strategy> {
        match self {
            Idea::NoiseArea(r) => Box::new(NoiseArea::new(*r, sessions.clone())),
            Idea::VwapTrend(dollars) => Box::new(VwapTrend::new(*dollars, sessions.clone())),
            Idea::RsiScalp(r) => Box::new(RsiScalp::new(*r, sessions.clone())),
        }
    }
}

struct Cell {
    variant: String,
    idea: Idea,
    /// Half the spread, in hundredths of a percent.
    cost: f64,
}

fn main() -> Res<()> {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let [_, config, _, out] = &a.iter().map(String::as_str).collect::<Vec<_>>()[..] else { return Err("ideas --config FILE --out DIR".into()) };
    if (a[0].as_str(), a[2].as_str()) != ("--config", "--out") {
        return Err("ideas --config FILE --out DIR".into());
    }
    let (c, text) = Config::read(Path::new(config))?;
    let out = PathBuf::from(out);
    std::fs::create_dir_all(&out).map_err(|e| format!("{}: {e}", out.display()))?;
    let began = std::time::Instant::now();

    let (first, last) = (c.day("first")?, c.day("last")?);
    let all = read_sessions(&c.file("sessions")?)?;
    let sessions: Arc<[Session]> = all.iter().copied().filter(|s| (first..=last).contains(&s.day)).collect();
    let list = |key: &str| c.list(key).map(|l| l.iter().filter_map(Value::as_str).map(String::from).collect::<Vec<_>>());
    let days: Vec<Day> = sessions.iter().map(|s| s.day).collect();
    let tickers = list("tickers")?;
    let stocks = announced(&c.file("announced")?, &tickers, &days)?;

    let costs: Vec<f64> = c.list("costs")?.iter().map(|x| x.as_f64().ok_or("config: costs are numbers")).collect::<Result<_, _>>()?;
    let mut cells = Vec::new();
    for variant in c.at("variants")?.as_object().ok_or("config: variants is a table")?.keys() {
        let idea = Idea::read(&c, variant)?;
        cells.extend(costs.iter().map(|&cost| Cell { variant: variant.clone(), idea: idea.clone(), cost }));
    }
    let (share, wait) = (c.number("share")?, c.count("delay_ms")? as Ts * MS);
    let lanes = |_: &str| {
        let lane = |x: &Cell| {
            let rules = FillRules { market: MarketRule::RestUnfilled, limit: LimitRule::Middle, stale_after: None };
            let delays = Delays { feed: 0, decide: 0, order: wait, report: 0 };
            let lane = Lane { name: format!("{} {}", x.variant, x.cost), delays, rules, strategy: x.idea.make(&sessions) };
            (lane, BarRule { market: Some(x.cost * 1e-4), ..BarRule::both(share) })
        };
        cells.iter().map(lane).collect()
    };
    let r = look(&c.file("bars")?, stocks, &Period { sessions: &all, first, last }, lanes)?;
    save(&out, &tickers, &cells, &r)?;
    std::fs::write(out.join("config.json"), text).map_err(|e| e.to_string())?;
    let (bars, gaps) = (r.iter().map(|x| x.bars).sum::<u64>(), r.iter().map(|x| x.no_bars).sum::<usize>());
    println!("NOT A VERDICT (minute bars). {} settings, {bars} bars, {gaps} days without bars, {:.1} s", cells.len(), began.elapsed().as_secs_f64());
    Ok(())
}

fn save(out: &Path, tickers: &[String], cells: &[Cell], r: &[Looked]) -> Res<()> {
    let mut sums = Vec::new();
    let mut rows = Vec::new();
    for (i, x) in cells.iter().enumerate() {
        for (ticker, l) in tickers.iter().zip(r) {
            let (trips, short) = &l.lanes[i];
            let s = summary(trips);
            if tickers.len() <= 20 {
                println!("{ticker} {:16} {:4} bp  {:5} trips  mean {:7.2} bp  median {:7.2}  t {:5.2}  not filled whole {short}", x.variant, x.cost, s.trips, s.mean, s.median, s.t);
            }
            let years: Vec<Value> = s.years.iter().map(|y| json!({"year": y.0, "trips": y.1, "mean_bp": y.2})).collect();
            sums.push(json!({"ticker": ticker, "variant": x.variant, "cost_bp_a_side": x.cost, "trips": s.trips, "mean_bp": s.mean, "median_bp": s.median,
                "mean_bp_without_best_1pct": s.without_best, "won": s.won, "t_by_day": s.t, "not_filled_whole": short, "years": years}));
            rows.extend(trips.iter().map(|t| (ticker.as_str(), x.variant.as_str(), x.cost, *t)));
        }
    }
    write_trips(&out.join("trips.parquet"), &rows)?;
    let text = serde_json::to_string_pretty(&json!({"verdict": "none: minute bars only sort ideas", "lanes": sums})).map_err(|e| e.to_string())?;
    std::fs::write(out.join("summary.json"), text).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_that_are_no_time_apart_are_an_error() {
        std::env::set_var("TRADING_LAB_DATA", std::env::temp_dir()); // the only test of this program
        let path = std::env::temp_dir().join(format!("tl-ideas-every-{}.json", std::process::id()));
        let read = |every: &str| {
            std::fs::write(&path, format!(r#"{{"strategy":"noise_area","dollars":1000,"variants":{{"a":{{"exit":"vwap"{every}}}}}}}"#)).unwrap();
            Idea::read(&Config::read(&path).unwrap().0, "a")
        };
        let every = |r: Res<Idea>| if let Ok(Idea::NoiseArea(r)) = r { r.every } else { 0 };
        assert_eq!((every(read("")), every(read(r#","every":5"#))), (30, 5));
        assert!(read(r#","every":0"#).err().unwrap().contains("variants.a.every"));
        std::fs::remove_file(&path).unwrap();
    }
}
