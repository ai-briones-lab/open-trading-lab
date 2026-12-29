//! Market data from Alpaca, with your own key (`APCA_API_KEY_ID`, `APCA_API_SECRET_KEY` in the environment or in the file of `--env`).
//!
//! `market start --data DIR [--tickers SPY,QQQ,IWM] [--from 2016] [--daily yes]`: the first download. Trading days, corporate actions and the minute
//! bars of the tickers; with `--daily yes` also the daily bars of every stock there was. Run it again after an interruption, or with more tickers.
//!
//! `market nightly --data DIR [--out DIR]`: what came since then. With `--out` it reads `--data` and writes only to the other folder.
//!
//! `market demo --data DIR`: made-up prices into an empty folder, without a key (`tl_prices::demo`).
//!
//! The first two take `[--env FILE] [--per-minute N] [--workers N]` and end with 1 when a part failed.
use std::path::PathBuf;
use tl_prices::alpaca::Alpaca;
use tl_prices::files::Store;
use tl_prices::nightly::{self, Wanted};
use tl_prices::{demo::Demo, Res};

const USE: &str = "market start --data DIR [--tickers SPY,QQQ,IWM] [--from 2016] [--daily yes|no]
market nightly --data DIR [--out DIR]
market demo --data DIR [--from 2016]
the first two: [--env FILE] [--per-minute N] [--workers N]";

fn run() -> Res<Vec<String>> {
    let mut a = std::env::args().skip(1);
    let (first, made_up) = match a.next().as_deref() {
        Some("start") => (true, false),
        Some("nightly") => (false, false),
        Some("demo") => (true, true),
        _ => return Err(USE.into()),
    };
    let (mut data, mut out, mut env, mut rate, mut workers) = (None, None, None, 160, 4);
    let mut want = Wanted { tickers: ["SPY", "QQQ", "IWM"].map(Into::into).to_vec(), first_year: 2016, daily: false };
    while let Some(k) = a.next() {
        let v = a.next().ok_or_else(|| format!("{k} needs a value"))?;
        let number = || v.parse::<u32>().map_err(|_| format!("{k}: not a number: {v}"));
        match k.as_str() {
            "--data" => data = Some(PathBuf::from(v)),
            "--out" if !first => out = Some(PathBuf::from(v)),
            "--env" => env = Some(PathBuf::from(v)),
            "--per-minute" => rate = number()?,
            "--workers" => workers = number()? as usize,
            "--tickers" if first => want.tickers = v.split(',').map(|t| t.trim().to_uppercase().as_str().into()).collect(),
            "--from" if first => want.first_year = number()? as i32,
            "--daily" if first => want.daily = match v.as_str() {
                "yes" => true,
                "no" => false,
                _ => return Err(format!("--daily is yes or no, not {v}")),
            },
            _ => return Err(format!("unknown setting {k}\n{USE}")),
        }
    }
    let data = data.ok_or_else(|| format!("--data is missing\n{USE}"))?;
    // made-up prices and real ones never share a folder
    let mark = data.join("MADE_UP_PRICES.txt");
    if made_up {
        if data.read_dir().is_ok_and(|mut d| d.next().is_some()) {
            return Err(format!("{} is not empty", data.display()));
        }
        std::fs::create_dir_all(&data).and_then(|()| std::fs::write(&mark, "Every price in this folder is made up (`market demo`).\n")).map_err(|x| format!("{}: {x}", mark.display()))?;
        want.daily = true;
        want.tickers.push("MADEUP".into());
        return nightly::start(&Demo, &Store { out: data.clone(), data }, &want, workers.max(1));
    }
    if mark.exists() {
        return Err(format!("{} holds made-up prices: choose another folder", data.display()));
    }
    let store = Store { out: out.unwrap_or_else(|| data.clone()), data };
    let alpaca = Alpaca::new(env.as_deref(), rate)?;
    if first { nightly::start(&alpaca, &store, &want, workers.max(1)) } else { nightly::update(&alpaca, &store, workers.max(1)) }
}

fn main() {
    match run() {
        Ok(failed) if failed.is_empty() => {}
        Ok(failed) => {
            eprintln!("{} parts failed: {}", failed.len(), failed.join("; "));
            std::process::exit(1);
        }
        Err(x) => {
            eprintln!("{x}");
            std::process::exit(1);
        }
    }
}
