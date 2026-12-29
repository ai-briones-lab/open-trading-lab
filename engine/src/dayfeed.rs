//! Many stocks over many days from a daily history alone, for strategies that decide once a day and trade at the opening or the closing price.
//!
//! A day of a stock is two bars of a minute: the first of regular trading at the opening price, the last at the closing price, each with half of the day's
//! volume. So a market order sent before the open gets the opening price and `AtClose` the closing price, by the same rules of the market as in every run.
//! What happened between them is not there: a limit or a stop has no meaning on this feed.
//! Splits, dividends and ends of stocks come before the open, as in `barfeed`. Held whole in memory: the days of the stocks asked for.
//! Days from the holdout on (`replay::HOLDOUT_FROM`) are refused.
use crate::barfeed::{happenings, Watched};
use crate::calendar::{Day, Session, EARLY, OPEN};
use crate::feed::VecFeed;
use crate::replay::{col, f64s, open_reader, refuse_holdout, strs, times_ns, Res};
use crate::types::*;
use arrow_array::types::Int16Type;
use arrow_array::{DictionaryArray, Float32Array};
use std::collections::HashMap;
use std::path::Path;

/// As traded on that day.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Prices {
    pub day: Day,
    pub open: f64,
    pub close: f64,
    pub volume: f64,
}

/// The prices of these stocks from `first` to `last`, in the order of `sids`.
pub fn read_prices(path: &Path, sids: &[String], first: Day, last: Day) -> Res<Vec<Vec<Prices>>> {
    let place: HashMap<&str, usize> = sids.iter().enumerate().map(|(i, s)| (s.as_str(), i)).collect();
    let mut out = vec![Vec::new(); sids.len()];
    let (reader, _) = open_reader(path, &["date", "sid", "open", "close", "volume"], 65_536)?.ok_or_else(|| format!("{}: not there", path.display()))?;
    for b in reader {
        let b = b.map_err(|e| format!("{}: {e}", path.display()))?;
        let sid = col(&b, "sid").as_any().downcast_ref::<DictionaryArray<Int16Type>>().ok_or_else(|| format!("{}: sid is not a dictionary", path.display()))?;
        let at: Vec<Option<usize>> = strs(sid.values().as_ref()).iter().map(|s| place.get(s).copied()).collect();
        // f32 to its shortest decimal form: 4.39 stands for 4.39, not 4.389999866
        let price = |c| {
            let x = col(&b, c).as_any().downcast_ref::<Float32Array>().ok_or_else(|| format!("{}: {c} is not a 4-byte number", path.display()))?;
            x.values().iter().map(|v| v.to_string().parse().map_err(|e| format!("{e}"))).collect::<Res<Vec<f64>>>()
        };
        let (open, close, volume) = (price("open")?, price("close")?, f64s(col(&b, "volume")));
        for (i, t) in times_ns(col(&b, "date")).into_iter().enumerate() {
            let day = Day(t.div_euclid(86_400 * SEC) as i32);
            if let (Some(k), true) = (at[sid.keys().value(i) as usize], (first..=last).contains(&day)) {
                out[k].push(Prices { day, open: open[i], close: close[i], volume: volume[i] });
            }
        }
    }
    Ok(out)
}

/// The feed of the days `first` to `last`; `prices` beside `stocks`. The place of a stock is its `SymId`.
pub fn day_feed(stocks: &[Watched], prices: &[Vec<Prices>], sessions: &[Session], first: Day, last: Day) -> Res<VecFeed> {
    refuse_holdout(&last.to_string())?;
    let all = &sessions[..sessions.partition_point(|s| s.day <= last)];
    let mut events = Vec::new();
    for s in all.iter().filter(|s| s.day >= first) {
        for (minute, phase) in [(EARLY, Phase::Day), (OPEN, Phase::Open), (s.close, Phase::Close)] {
            events.push(Event::Phase { ts: s.day.at(minute), phase });
        }
    }
    for (sym, (w, prices)) in (0..).zip(stocks.iter().zip(prices)) {
        for p in prices.iter().filter(|p| (first..=last).contains(&p.day)) {
            let i = all.binary_search_by_key(&p.day, |s| s.day).map_err(|_| format!("{}: a price on {}, which is no trading day", w.sid, p.day))?;
            for (minute, price) in [(OPEN, p.open), (all[i].close - 1, p.close)] {
                if !(price > 0.0) {
                    return Err(format!("{}: a price of {price} on {}", w.sid, p.day));
                }
                let ts = p.day.at(minute + 1) - 1;
                events.push(Event::Bar(Bar { ts, sym, open: price, low: price, high: price, close: price, vwap: price, volume: p.volume / 2.0 }));
            }
        }
        events.extend(happenings(w, sym, all).into_iter().filter(|e| e.0 >= first).map(|e| e.1));
    }
    Ok(VecFeed::new(events))
}
