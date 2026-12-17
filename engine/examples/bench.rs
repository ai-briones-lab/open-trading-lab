//! Engine speed without file reading: one day loaded into memory, then run with k idle lanes (best of 5).
use std::time::Instant;
use tl_engine::batch::pulse_lanes;
use tl_engine::engine::*;
use tl_engine::feed::*;
use tl_engine::replay::*;
use tl_engine::strategy::Strategy;
use tl_engine::types::*;
struct Idle;
impl Strategy for Idle {}
struct Mem(std::vec::IntoIter<Event>);
impl Feed for Mem {
    fn next(&mut self) -> Option<Event> {
        self.0.next()
    }
}
fn main() {
    let data = std::path::PathBuf::from(std::env::var("TRADING_LAB_DATA").unwrap());
    let days = load_days(&data).unwrap();
    let (date, names) = &days[std::env::args().nth(1).map_or(0, |x| x.parse().unwrap())];
    let (s, e) = day_window(date).unwrap();
    let mut f = DayFeed::open(&data, date, names, None, s, e).unwrap();
    let ev: Vec<Event> = std::iter::from_fn(|| f.next()).collect();
    let n = ev.len() as f64;
    let best = |make: &dyn Fn() -> Vec<Lane>| {
        (0..5)
            .map(|_| {
                let mut feed = Mem(ev.clone().into_iter());
                let lanes = make();
                let t = Instant::now();
                run_day(&mut feed, names, lanes, s, e);
                t.elapsed().as_secs_f64()
            })
            .fold(f64::MAX, f64::min)
    };
    let idle = |k: usize, feed: Ts| {
        (0..k)
            .map(|i| Lane {
                name: format!("{i}"),
                delays: Delays { feed, decide: MS, order: 69 * MS, report: 60 * MS },
                rules: FillRules { market: MarketRule::RestUnfilled, limit: LimitRule::Middle, stale_after: None },
                strategy: Box::new(Idle) as Box<dyn Strategy>,
            })
            .collect::<Vec<_>>()
    };
    eprintln!("{date}: {} events; ns per event:", ev.len());
    for (label, k, fd) in [("no lane", 0, 0), ("x1 feed 0", 1, 0), ("x1 feed 1ns", 1, 1), ("x1 feed 1ms", 1, MS), ("x1 feed 60ms", 1, 60 * MS), ("x1 feed 1s", 1, SEC), ("x4 feed 60ms", 4, 60 * MS)] {
        eprintln!("  {label}: {:.0}", best(&|| idle(k, fd)) / n * 1e9);
    }
    eprintln!("  pulse x4: {:.0}", best(&pulse_lanes) / n * 1e9);
}
