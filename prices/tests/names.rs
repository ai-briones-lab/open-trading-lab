//! Names of stocks that have left the provider's asset list: without a name, a fund counts as a share.
use std::collections::HashMap;
use std::path::PathBuf;
use tl_engine::calendar::Day;
use tl_prices::build::Input;
use tl_prices::columns::{text_col, write};
use tl_prices::securities::{listings, Changes};
use tl_prices::store::{Bar, Bars};

const FUND: &str = "Made Up 2X Long Daily ETF";

/// Two kept lists and the last one: LEFT is in the first only, AGAIN in both of them, STAYS in all with a new name.
fn lists(name: &str) -> PathBuf {
    let data = std::env::temp_dir().join(format!("tl-names-{name}-{}", std::process::id()));
    std::fs::create_dir_all(data.join("alpaca/assets")).unwrap();
    let put = |file: &str, rows: &[[&str; 3]]| {
        let col = |k: usize| text_col(rows.iter().map(|r| Some(r[k])));
        write(&data.join(file), vec![("symbol", col(0)), ("name", col(1)), ("exchange", col(2)), ("status", text_col(rows.iter().map(|_| Some("active"))))]).unwrap();
    };
    let (left, again) = (["LEFT", FUND, "BATS"], ["AGAIN", "First Owner ETF", "ARCA"]);
    put("alpaca/assets/2026-12-09.parquet", &[left, again, ["STAYS", "Old Name Inc. Common Stock", "NYSE"]]);
    put("alpaca/assets/2026-12-10.parquet", &[again, ["STAYS", "Old Name Inc. Common Stock", "NYSE"]]);
    put("alpaca/assets.parquet", &[["STAYS", "New Name Inc. Common Stock", "NASDAQ"]]);
    data
}

#[test]
fn a_name_is_kept_but_never_given_to_a_company_that_came_later() {
    let data = lists("kept");
    let assets = Input { data: data.clone(), entries: None, only: None }.assets().unwrap();
    std::fs::remove_dir_all(&data).unwrap();
    assert_eq!(assets["LEFT"].seen, Some(Day::civil(2026, 12, 9)));
    assert_eq!((assets["STAYS"].name.as_deref(), assets["STAYS"].seen), (Some("New Name Inc. Common Stock"), None));

    let days: Vec<Day> = (Day::civil(2026, 11, 2).0..=Day::civil(2026, 12, 28).0).map(Day).filter(|d| (d.0 + 3).rem_euclid(7) < 5).collect();
    let mut bars = Bars::default();
    for (t, from) in [("AGAIN", Day::civil(2026, 12, 21)), ("LEFT", days[0]), ("STAYS", days[0])] {
        let own: Vec<Bar> = days.iter().filter(|d| **d >= from).map(|d| Bar { day: *d, open: 10.0, high: 10.0, low: 10.0, close: 10.0, volume: 1000.0 }).collect();
        bars.add(&t.into(), &own).unwrap();
    }
    let l: HashMap<String, _> = listings(&bars, &Changes::new(&[]), &assets, &days).into_iter().map(|l| (l.symbol.to_string(), l)).collect();
    assert_eq!((l["LEFT"].name.as_deref(), l["LEFT"].exchange.as_deref(), l["LEFT"].status.as_deref()), (Some(FUND), Some("BATS"), None));
    assert_eq!((l["AGAIN"].name.as_deref(), l["AGAIN"].exchange.as_deref()), (None, None));
    assert_eq!(l["STAYS"].exchange.as_deref(), Some("NASDAQ"));
}
