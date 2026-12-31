//! The minutes of a day of many stocks, one after the other, as the scanner and the engine see them.
//!
//! `recorded`: what the recorder stored, `<store>/<DAY>/bars/*.parquet` and `bars/parts`; a minute that was fetched more than once counts as it first came.
//! `downloaded`: the files by ticker and month, for past days.
use crate::columns::Table;
use crate::{Res, Ticker};
use rayon::prelude::*;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use tl_engine::calendar::{Day, EARLY, LATE};
use tl_engine::types::{Bar, SymId, Ts, MINUTE};

/// The bars that began in a minute, by the time it began, each stock once.
pub type Minutes = BTreeMap<Ts, Vec<Bar>>;

fn bars(t: &Table, ids: &dyn Fn(usize) -> Option<SymId>, day: Day) -> Res<Vec<(Ts, usize, Bar)>> {
    let time = t.time("timestamp")?;
    let x: Vec<_> = ["open", "high", "low", "close", "volume", "vwap"].iter().map(|c| t.number(c)).collect::<Res<_>>()?;
    let hours = day.at(EARLY)..day.at(LATE);
    let mut out = Vec::new();
    for i in 0..time.len() {
        let Some(sym) = ids(i) else { continue };
        let gap = || format!("a bar of {day} has a gap in row {i}");
        let began = time[i].ok_or_else(gap)?;
        if !hours.contains(&began) {
            continue;
        }
        let v = |k: usize| x[k][i].ok_or_else(gap);
        out.push((began, i, Bar { ts: began + MINUTE - 1, sym, open: v(0)?, high: v(1)?, low: v(2)?, close: v(3)?, volume: v(4)?, vwap: v(5)? }));
    }
    Ok(out)
}

/// The recorded files of a table, the last hour's parts too.
fn files(table: &Path) -> Res<Vec<PathBuf>> {
    let mut out = Vec::new();
    for folder in [table.to_path_buf(), table.join("parts")].iter().filter(|f| f.exists()) {
        for f in std::fs::read_dir(folder).map_err(|x| format!("{}: {x}", folder.display()))? {
            out.push(f.map_err(|x| format!("{}: {x}", folder.display()))?.path());
        }
    }
    out.retain(|p| p.extension().is_some_and(|x| x == "parquet") && !p.file_name().is_some_and(|n| n.to_string_lossy().starts_with('.')));
    out.sort();
    Ok(out)
}

/// `names`: the stocks wanted, sorted; a bar's `sym` is the place in it.
pub fn recorded(store: &Path, day: Day, names: &[Ticker]) -> Res<Minutes> {
    let table = store.join(day.to_string()).join("bars");
    let files = files(&table)?;
    if files.is_empty() {
        return Err(format!("{}: nothing recorded", table.display()));
    }
    let id: HashMap<&str, SymId> = names.iter().enumerate().map(|(i, n)| (&**n, i as SymId)).collect();
    let one = |f: &PathBuf| -> Res<Vec<(Ts, Bar)>> {
        let t = Table::read(f, &["symbol", "timestamp", "open", "high", "low", "close", "volume", "vwap", "fetched_at"])?;
        let (symbol, fetched) = (t.text("symbol")?, t.instant("fetched_at")?);
        let bars = bars(&t, &|i| id.get(symbol[i].as_deref()?).copied(), day).map_err(|x| format!("{}: {x}", f.display()))?;
        bars.into_iter().map(|(_, i, b)| Ok((fetched[i].ok_or_else(|| format!("{}: row {i} was never fetched", f.display()))?, b))).collect()
    };
    let mut first: HashMap<(Ts, SymId), (Ts, Bar)> = HashMap::new();
    for (at, b) in files.par_iter().map(one).collect::<Res<Vec<_>>>()?.into_iter().flatten() {
        let old = first.entry((b.began(), b.sym)).or_insert((at, b));
        if at < old.0 {
            *old = (at, b);
        }
    }
    let mut out = Minutes::new();
    first.into_iter().for_each(|((began, _), (_, b))| out.entry(began).or_default().push(b));
    out.values_mut().for_each(|v| v.sort_by_key(|b| b.sym));
    Ok(out)
}

/// The bars of one stock on some days of a month, from its file; none when there is no file.
pub fn downloaded(data: &Path, ticker: &Ticker, sym: SymId, days: &[Day]) -> Res<Vec<(Day, Vec<Bar>)>> {
    let Some(first) = days.first() else { return Ok(Vec::new()) };
    let p = data.join(crate::download::minute_path(ticker, &first.month()));
    if !p.exists() {
        return Ok(Vec::new());
    }
    let t = Table::read(&p, &["timestamp", "open", "high", "low", "close", "volume", "vwap"])?;
    let one = |&day: &Day| Ok((day, bars(&t, &|_| Some(sym), day).map_err(|x| format!("{}: {x}", p.display()))?.into_iter().map(|x| x.2).collect()));
    days.iter().map(one).collect()
}
