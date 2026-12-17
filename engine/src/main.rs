//! Command line: replay held days through the engine.
//!
//! ```text
//! tl-engine run     --out DIR [--data DIR] [--threads N] [--days D,D,..] [--first N]
//! tl-engine check   [--data DIR] [--threads N] [--days D,D,..]
//! tl-engine seconds --out FILE [--data DIR] SYM:DATE ...
//! tl-engine scan    [--data DIR] [--threads N] [--days ..] [--first N]   (reads the feed only: decoding speed)
//! ```
//! `--data` defaults to `$TRADING_LAB_DATA`. Results go to files; time and throughput to stderr only.
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tl_engine::batch::*;
use tl_engine::builtin::{Recorder, Seconds};
use tl_engine::engine::{Lane, LaneResult};
use tl_engine::replay::{day_window, load_days, ny_minute, Halts, Res};
use tl_engine::types::*;

#[derive(Clone)]
struct Args {
    cmd: String,
    data: PathBuf,
    out: Option<PathBuf>,
    threads: usize,
    days: Option<Vec<String>>,
    first: Option<usize>,
    rest: Vec<String>,
}

fn parse() -> Res<Args> {
    let mut it = std::env::args().skip(1);
    let cmd = it.next().ok_or("usage: tl-engine run|check|seconds ... (see src/main.rs)")?;
    let mut a = Args {
        cmd,
        data: std::env::var_os("TRADING_LAB_DATA").map(PathBuf::from).unwrap_or_default(),
        out: None,
        threads: 6,
        days: None,
        first: None,
        rest: vec![],
    };
    while let Some(x) = it.next() {
        let mut val = || it.next().ok_or(format!("{x} needs a value"));
        match x.as_str() {
            "--data" => a.data = val()?.into(),
            "--out" => a.out = Some(val()?.into()),
            "--threads" => a.threads = val()?.parse().map_err(|e| format!("--threads: {e}"))?,
            "--days" => a.days = Some(val()?.split(',').map(str::to_string).collect()),
            "--first" => a.first = Some(val()?.parse().map_err(|e| format!("--first: {e}"))?),
            _ if x.starts_with("--") => return Err(format!("unknown option {x}")),
            _ => a.rest.push(x),
        }
    }
    if a.data.as_os_str().is_empty() {
        return Err("no data folder: give --data or set TRADING_LAB_DATA".into());
    }
    Ok(a)
}

fn chosen_days(a: &Args) -> Res<Vec<Day>> {
    let all = load_days(&a.data)?;
    let mut days: Vec<Day> = match &a.days {
        None => all,
        Some(want) => {
            let mut v = Vec::new();
            for w in want {
                v.push(all.iter().find(|(d, _)| d == w).cloned().ok_or(format!("{w} is not a held day"))?);
            }
            v
        }
    };
    if let Some(n) = a.first {
        days.truncate(n);
    }
    Ok(days)
}

fn main() {
    if let Err(e) = parse().and_then(|a| match a.cmd.as_str() {
        "run" => run(&a),
        "check" => check(&a),
        "seconds" => seconds(&a),
        "scan" => scan(&a),
        c => Err(format!("unknown command {c}")),
    }) {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

fn write(path: &Path, bytes: &[u8]) -> Res<()> {
    std::fs::write(path, bytes).map_err(|e| format!("{}: {e}", path.display()))
}

fn run(a: &Args) -> Res<()> {
    let out = a.out.as_ref().ok_or("run needs --out DIR")?;
    std::fs::create_dir_all(out).map_err(|e| e.to_string())?;
    let days = chosen_days(a)?;
    let halts = Halts::load(&a.data)?;
    let t0 = Instant::now();
    let outs = run_batch(&a.data, &halts, &days, a.threads, pulse_lanes)?;
    let secs = t0.elapsed().as_secs_f64();
    let ev: u64 = outs.iter().map(|d| events(&d.result)).sum();
    let sd: usize = outs.iter().map(|d| d.names.len()).sum();
    eprintln!(
        "{} days, {sd} stock-days, {ev} events, {} lanes, {} threads: {secs:.2} s, {:.1} M events/s",
        outs.len(),
        pulse_lanes().len(),
        a.threads,
        ev as f64 / secs / 1e6
    );
    write(&out.join("fills.parquet"), &fills_parquet(&outs))?;
    write(&out.join("orders.parquet"), &orders_parquet(&outs))?;
    write(&out.join("summary.json"), summary_text(&outs, &pulse_lanes()).as_bytes())?;
    eprintln!("written in {:.2} s total", t0.elapsed().as_secs_f64());
    Ok(())
}

/// Decisions made before `cut` and fills before it.
fn before(l: &LaneResult, cut: Ts) -> (Vec<(OrderId, Ts, NewOrder)>, Vec<Fill>) {
    (
        l.orders.iter().filter(|o| o.decided < cut).map(|o| (o.id, o.decided, o.order)).collect(),
        l.fills.iter().filter(|f| f.ts < cut).copied().collect(),
    )
}

/// The checks on real data: (a) no look-ahead, (b) same bytes whatever the thread count and on a second run,
/// (c) a day alone equals that day in the batch.
fn check(a: &Args) -> Res<()> {
    let mut days = chosen_days(a)?;
    if a.days.is_none() && a.first.is_none() {
        // A spread over the years: every 16th held day.
        days = days.into_iter().step_by(16).collect();
    }
    let halts = Halts::load(&a.data)?;
    let mut failed = 0;
    let mut ok = |cond: bool, what: String| {
        eprintln!("{} {what}", if cond { "ok  " } else { "FAIL" });
        failed += !cond as u32;
    };

    let bytes = |outs: &[DayOut]| (fills_parquet(outs), orders_parquet(outs), summary_text(outs, &pulse_lanes()));
    let one = run_batch(&a.data, &halts, &days, 1, pulse_lanes)?;
    let again = run_batch(&a.data, &halts, &days, 1, pulse_lanes)?;
    let many = run_batch(&a.data, &halts, &days, a.threads, pulse_lanes)?;
    let (b1, b2, bn) = (bytes(&one), bytes(&again), bytes(&many));
    let fills: usize = one.iter().flat_map(|d| &d.result.lanes).map(|l| l.fills.len()).sum();
    ok(b1 == b2, format!("(b) same run twice: identical bytes ({} days, {fills} fills)", days.len()));
    ok(b1 == bn, format!("(b) 1 thread and {} threads: identical bytes", a.threads));

    for (i, d) in days.iter().enumerate() {
        let alone = run_file_day(&a.data, &halts, d, pulse_lanes(), None)?;
        ok(alone.result == many[i].result && alone.issues == many[i].issues, format!("(c) {} alone equals the batch", d.0));
        let (start, end) = day_window(&d.0)?;
        for cut in [ny_minute(&d.0, 10 * 60)?, ny_minute(&d.0, 12 * 60 + 17)?, (start + end) / 2 + 123_456_789] {
            let part = run_file_day(&a.data, &halts, d, pulse_lanes(), Some(cut))?;
            let same = alone.result.lanes.iter().zip(&part.result.lanes).all(|(f, p)| before(f, cut) == before(p, cut));
            let n: usize = alone.result.lanes.iter().map(|l| before(l, cut).0.len()).sum();
            ok(same && n > 0, format!("(a) {} cut at {}: {n} decisions before the cut identical", d.0, (cut - start) / SEC));
        }
    }
    if failed > 0 {
        return Err(format!("{failed} checks failed"));
    }
    Ok(())
}

/// Per-second view of single stock-days, as a strategy without feed delay sees it.
/// All names of the day are replayed; one is recorded.
fn seconds(a: &Args) -> Res<()> {
    let out = a.out.as_ref().ok_or("seconds needs --out FILE")?;
    let all = load_days(&a.data)?;
    let halts = Halts::load(&a.data)?;
    let mut cols: (Vec<String>, Vec<String>, Vec<u32>) = (vec![], vec![], vec![]);
    let mut acc = Seconds::default();
    for x in &a.rest {
        let (sym, date) = x.split_once(':').ok_or(format!("{x}: want SYM:DATE"))?;
        let day = all.iter().find(|(d, _)| d == date).ok_or(format!("{date} is not a held day"))?;
        let id = day.1.iter().position(|n| n.symbol == sym).ok_or(format!("{sym} not held on {date}"))?;
        let (start, end) = day_window(date)?;
        let n_sec = ((end - start) / SEC) as usize;
        let (rec, got) = Recorder::new(id as SymId, start, n_sec);
        let lane = Lane {
            name: "seconds".into(),
            delays: Delays { feed: 0, decide: 0, order: 0, report: 0 },
            rules: FillRules { market: MarketRule::RestUnfilled, limit: LimitRule::Middle, stale_after: None },
            strategy: Box::new(rec),
        };
        run_file_day(&a.data, &halts, day, vec![lane], None)?;
        let s: Arc<Mutex<Seconds>> = got;
        let s = s.lock().unwrap();
        for i in 0..n_sec {
            cols.0.push(sym.to_string());
            cols.1.push(date.to_string());
            cols.2.push(i as u32);
        }
        acc.bid.extend(&s.bid);
        acc.ask.extend(&s.ask);
        acc.bid_size.extend(&s.bid_size);
        acc.ask_size.extend(&s.ask_size);
        acc.bad.extend(&s.bad);
        acc.vol.extend(&s.vol);
        acc.n.extend(&s.n);
    }
    let bytes = seconds_parquet(cols, acc);
    write(out, &bytes)
}

/// Reads the feeds of the chosen days without running anything: the cost of reading and merging alone.
fn scan(a: &Args) -> Res<()> {
    use rayon::prelude::*;
    use tl_engine::feed::Feed;
    use tl_engine::replay::DayFeed;
    let days = chosen_days(a)?;
    let halts = Halts::load(&a.data)?;
    let pool = rayon::ThreadPoolBuilder::new().num_threads(a.threads).build().map_err(|e| e.to_string())?;
    let t0 = Instant::now();
    let n: Res<Vec<u64>> = pool.install(|| {
        days.par_iter()
            .map(|(date, names)| {
                let (start, end) = day_window(date)?;
                let mut f = DayFeed::open(&a.data, date, names, Some(&halts), start, end)?;
                let mut n = 0u64;
                while f.next().is_some() {
                    n += 1;
                }
                Ok(n)
            })
            .collect()
    });
    let n: u64 = n?.iter().sum();
    let secs = t0.elapsed().as_secs_f64();
    eprintln!("scan: {} days, {n} events, {} threads: {secs:.2} s, {:.1} M events/s", days.len(), a.threads, n as f64 / secs / 1e6);
    Ok(())
}
