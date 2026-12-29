//! The trades of the engine's runs (`derived/engine_runs/<name>/`), in the shape of all others.
//!
//! `lots.parquet` (an account on real quotes): bought and sold at the prices of the time, so the spread is in them. Without costs means
//! without fees, twice the costs means twice the fees. `trips.parquet` (ideas on minute bars): every trip was run at costs of 0, 1
//! and 2 hundredths of a percent a side; each stock and variant is a backtest of its own.
use crate::files::{numbers, open, texts, times};
use crate::times::{midnight, Unix};
use crate::trades::{Raw, Set, Side, Source};
use arrow_array::RecordBatch;
use serde::Deserialize;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use tl_engine::calendar::CLOSE;

/// Which runs are shown, and under what name.
#[derive(Deserialize, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct Run {
    /// The folder's name.
    name: String,
    title: String,
    study: String,
    note: String,
    /// The folder of the minute bars it was run on, under the data folder: a folder a stock, named by its `sid`.
    bars: Option<PathBuf>,
    #[serde(default)]
    old: bool,
    /// Of trips: what to call each variant. One that is not here is left out.
    #[serde(default)]
    variants: HashMap<String, String>,
}

/// The list of a file of runs, JSON.
pub fn read(file: &Path) -> Result<Vec<Run>, String> {
    let text = std::fs::read_to_string(file).map_err(|e| format!("{}: {e}", file.display()))?;
    serde_json::from_str(&text).map_err(|e| format!("{}: {e}", file.display()))
}

impl Run {
    /// The bars of a backtest of this run, by the backtest's name.
    pub fn bars(&self, source: &str) -> Option<&Path> {
        self.bars.as_deref().filter(|_| self.name == source)
    }

    pub fn file(&self, runs: &Path) -> PathBuf {
        let folder = runs.join(&self.name);
        let trips = folder.join("trips.parquet");
        if trips.exists() { trips } else { folder.join("lots.parquet") }
    }

    /// `data`: the data folder.
    pub fn load(&self, file: &Path, data: &Path) -> Result<Vec<Set>, String> {
        if file.ends_with("trips.parquet") {
            return self.trips(file);
        }
        let bars = self.bars.as_ref().map(|b| data.join(b));
        let mut rows = Vec::new();
        for b in open(file, &["sid", "symbol", "t_in", "t_out", "px_in", "px_out", "closed", "how", "paid", "got", "extra", "fees"], None)? {
            lots(&b.map_err(|e| e.to_string())?, bars.as_deref(), &mut rows)?;
        }
        Ok(vec![Set::new(self.source(self.name.clone(), self.title.clone()), rows)?])
    }

    fn source(&self, id: String, title: String) -> Source {
        Source::backtest(id, title, self.study.clone(), self.old, self.note.clone())
    }

    fn trips(&self, file: &Path) -> Result<Vec<Set>, String> {
        let mut by: Vec<((String, String), [Vec<Raw>; 3])> = Vec::new();
        for b in open(file, &["ticker", "variant", "cost", "side", "opened", "closed", "entry", "exit", "gain"], None)? {
            let b = b.map_err(|e| e.to_string())?;
            let (ticker, variant, side) = (texts(&b, "ticker")?, texts(&b, "variant")?, texts(&b, "side")?);
            let (cost, gain, entry, exit) = (numbers(&b, "cost")?, numbers(&b, "gain")?, numbers(&b, "entry")?, numbers(&b, "exit")?);
            let (opened, closed) = (times(&b, "opened")?, times(&b, "closed")?);
            for i in 0..b.num_rows() {
                let (Some(ticker), Some(variant)) = (&ticker[i], &variant[i]) else { return Err("a trip without a stock or variant".into()) };
                let lane = [0.0, 1.0, 2.0].iter().position(|c| Some(*c) == cost[i]).ok_or_else(|| format!("a cost of {:?}", cost[i]))?;
                let side = match side[i].as_deref() {
                    Some("Buy") => Side::Long,
                    Some("Sell") => Side::Short,
                    other => return Err(format!("side {other:?}")),
                };
                let g = gain[i].map_or(f32::NAN, |g| g as f32);
                let raw = Raw { symbol: ticker.clone(), sid: None, side, how: String::new(), t_in: opened[i].ok_or("a trip without a time")?, t_out: closed[i], px_in: entry[i], px_out: exit[i], gain: [g; 3], usd: None };
                let key = (ticker.clone(), variant.clone());
                let at = by.iter().position(|x| x.0 == key).unwrap_or_else(|| {
                    by.push((key, Default::default()));
                    by.len() - 1
                });
                by[at].1[lane].push(raw);
            }
        }
        let mut out = Vec::new();
        for ((ticker, variant), lanes) in by {
            if let Some(title) = self.variants.get(&variant) {
                let rows = together(lanes).map_err(|e| format!("{ticker} {variant}: {e}"))?;
                out.push(Set::new(self.source(format!("{}-{ticker}-{variant}", self.name), format!("{ticker}, {title}")), rows)?);
            }
        }
        Ok(out)
    }
}

/// The same trips at three costs, as one list.
fn together([none, once, twice]: [Vec<Raw>; 3]) -> Result<Vec<Raw>, String> {
    if none.len() != once.len() || once.len() != twice.len() {
        return Err("not the same trips at every cost".into());
    }
    let same = |a: &Raw, b: &Raw| (a.t_in, a.t_out, a.side) == (b.t_in, b.t_out, b.side);
    let one = |((a, b), c): ((Raw, Raw), Raw)| {
        if same(&a, &b) && same(&b, &c) { Ok(Raw { gain: [a.gain[0], b.gain[0], c.gain[0]], ..b }) } else { Err("not the same trips at every cost".to_string()) }
    };
    none.into_iter().zip(once).zip(twice).map(one).collect()
}

/// The name under which a run's bars hold a purchase: the company's, or the ticker of that day where it was served under that one.
fn name(bars: &Path, sid: &str, t: Unix) -> Option<String> {
    let month = format!("{}.parquet", t.new_york().0.month());
    bars.join(sid).join(month).exists().then(|| sid.to_string())
}

/// `bars`: the run's own bars, where it has some.
fn lots(b: &RecordBatch, bars: Option<&Path>, rows: &mut Vec<Raw>) -> Result<(), String> {
    let (sid, symbol, how) = (texts(b, "sid")?, texts(b, "symbol")?, texts(b, "how")?);
    let (t_in, t_out, closed) = (times(b, "t_in")?, times(b, "t_out")?, times(b, "closed")?);
    let (px_in, px_out) = (numbers(b, "px_in")?, numbers(b, "px_out")?);
    let (paid, got, extra, fees) = (numbers(b, "paid")?, numbers(b, "got")?, numbers(b, "extra")?, numbers(b, "fees")?);
    for i in 0..b.num_rows() {
        let (how, end) = match how[i].as_deref() {
            Some("Unfilled") => continue,
            Some("Limit") => ("limit reached", t_out[i]),
            Some("LastSale") => ("sold at the end", t_out[i]),
            // the day is known, not the minute
            Some("Ended") => ("the stock ended", t_out[i].or(closed[i].map(|day| Unix(midnight(day.utc_day()).0 + CLOSE * 60)))),
            Some("StillOpen") => ("", None),
            other => return Err(format!("an end not known here: {other:?}")),
        };
        let (Some(paid), Some(got), Some(fees)) = (paid[i].filter(|p| *p > 0.0), got[i], fees[i]) else { return Err("a lot without its money".into()) };
        let got = got + extra[i].unwrap_or(0.0);
        let gain = [0.0, 1.0, 2.0].map(|k| if how.is_empty() { f32::NAN } else { ((got - k * fees - paid) / paid) as f32 });
        let bought = t_in[i].ok_or("a lot without a time")?;
        rows.push(Raw {
            symbol: symbol[i].clone().ok_or("a lot without a stock")?, sid: bars.zip(sid[i].as_deref()).and_then(|(b, s)| name(b, s, bought)), side: Side::Long, how: how.into(), t_in: bought, t_out: end,
            px_in: px_in[i], px_out: px_out[i], gain, usd: end.map(|_| got - fees - paid),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(t: i64, gain: f32) -> Raw {
        Raw { symbol: "SPY".into(), sid: None, side: Side::Long, how: String::new(), t_in: Unix(t), t_out: Some(Unix(t + 60)), px_in: Some(1.0), px_out: Some(1.0), gain: [gain; 3], usd: None }
    }

    #[test]
    fn three_costs_become_one_trade_only_if_they_are_the_same_trips() -> Result<(), String> {
        let r = together([vec![raw(1, 0.3)], vec![raw(1, 0.2)], vec![raw(1, 0.1)]])?;
        assert_eq!((r.len(), r[0].gain), (1, [0.3, 0.2, 0.1]));
        assert!(together([vec![raw(1, 0.3)], vec![raw(2, 0.2)], vec![raw(1, 0.1)]]).is_err());
        assert!(together([vec![raw(1, 0.3)], vec![], vec![raw(1, 0.1)]]).is_err());
        Ok(())
    }
}
