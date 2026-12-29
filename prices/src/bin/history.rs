//! `history build --data DIR [--entries DIR] --out DIR [--name NAME] [--before FILE] [--only A,B,C]`: builds the daily history into a folder of its
//! own and checks it; `--entries` holds corrections entered by hand (`tl_prices::hand`); `--before` is the history in use. Ends with 0 when every test passes, 2 when one fails (the same files would fail
//! again: no reason to retry), 1 on any other error.
use std::path::PathBuf;
use tl_prices::build::{build, file, Input};
use tl_prices::{check, write, Res};

const USE: &str = "history build --data DIR [--entries DIR] --out DIR [--name NAME] [--before FILE] [--only A,B,C]";

fn run() -> Res<bool> {
    let mut a = std::env::args().skip(1);
    if a.next().as_deref() != Some("build") {
        return Err(USE.into());
    }
    let (mut data, mut entries, mut out, mut before, mut only) = (None, None, None, None, None);
    let mut name = "stocks".to_string();
    while let Some(k) = a.next() {
        let v = a.next().ok_or_else(|| format!("{k} needs a value"))?;
        match k.as_str() {
            "--data" => data = Some(PathBuf::from(v)),
            "--entries" => entries = Some(PathBuf::from(v)),
            "--out" => out = Some(PathBuf::from(v)),
            "--before" => before = Some(PathBuf::from(v)),
            "--name" => name = v,
            "--only" => only = Some(v.split(',').map(|t| t.into()).collect()),
            _ => return Err(format!("unknown setting {k}\n{USE}")),
        }
    }
    let need = |x: Option<PathBuf>, n: &str| x.ok_or_else(|| format!("{n} is missing\n{USE}"));
    let out = need(out, "--out")?;
    let data = need(data, "--data")?;
    let jumps = data.join("reference/allstocks_reviewed_jumps.csv");
    let t = std::time::Instant::now();
    let b = build(&Input { data, entries, only })?;
    let now = write::now();
    write::all(&b, &out, &name, &now)?;
    eprintln!("{:6.1} s  written", t.elapsed().as_secs_f64());
    let last = b.bars.rows("SPY").next_back().map(|r| b.bars.day[r as usize]).ok_or("no bars of SPY")?;
    let tests = check::check(&b, &file(&out, &name, ""), before.as_deref(), &jumps, last)?;
    let report = check::report(&b, &tests, &now);
    let path = out.join(format!("{name}_check.json"));
    std::fs::write(&path, format!("{report:#}")).map_err(|x| format!("{}: {x}", path.display()))?;
    eprintln!("{:6.1} s  checked", t.elapsed().as_secs_f64());
    println!("{}", report["counts"]);
    for t in &tests {
        println!("{} {}: {} {}", if t.ok() { "ok  " } else { "FAIL" }, t.name, t.bad.len(), t.detail());
    }
    Ok(tests.iter().all(check::Test::ok))
}

fn main() {
    match run() {
        Ok(true) => {}
        Ok(false) => std::process::exit(2),
        Err(x) => {
            eprintln!("{x}");
            std::process::exit(1);
        }
    }
}
