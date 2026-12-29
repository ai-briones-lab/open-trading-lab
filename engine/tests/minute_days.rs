//! Hand-computed days: what each column holds, summer time, and refusals.
use tl_engine::calendar::{Day, NyClock};
use tl_engine::minute_days::*;

/// A bar at a UTC date and minute of the day.
fn bar(d: (i32, u32, u32), minute: i64, price: f64, volume: f64) -> Bar {
    Bar { ts: (Day::civil(d.0, d.1, d.2).0 as i64 * 1440 + minute) * 60_000_000_000, close: price, volume, vwap: price }
}
const WINTER: (i32, u32, u32) = (2026, 1, 15); // New York = UTC - 5 h
const SUMMER: (i32, u32, u32) = (2026, 7, 15); // UTC - 4 h

fn get(r: &DayRow, c: &str) -> f32 {
    r.v[COLS.iter().position(|x| *x == c).unwrap()]
}

#[test]
fn a_day_is_split_into_before_in_and_after_the_session() {
    let h = 300;
    let b = [bar(WINTER, 500 + h, 10.0, 1000.0), bar(WINTER, 570 + h, 11.0, 1000.0), bar(WINTER, 944 + h, 14.0, 1000.0),
             bar(WINTER, 949 + h, 12.0, 1000.0), bar(WINTER, 950 + h, 13.0, 1000.0), bar(WINTER, 960 + h, 9.0, 1000.0)];
    let r = summarize(&b).unwrap();
    assert_eq!(r.len(), 1);
    assert_eq!(r[0].day, Day::civil(2026, 1, 15));
    for (c, x) in [("p1550", 12.0), ("popen", 11.0), ("dv_pre", 10_000.0), ("dv_rth", 50_000.0), ("dv_post", 9_000.0), ("dv_to", 35_000.0),
                   ("hi_to", 14.0), ("lo_to", 10.0), ("hi_rth", 14.0), ("lo_rth", 11.0), ("hi_post", 9.0)] {
        assert_eq!(get(&r[0], c), x, "{c}");
    }
}

#[test]
fn small_minutes_count_as_dollars_but_not_as_highs() {
    let r = summarize(&[bar(SUMMER, 600 + 240, 50.0, 1.0)]).unwrap();
    assert_eq!(get(&r[0], "dv_rth"), 50.0);
    assert!(get(&r[0], "hi_rth").is_nan() && get(&r[0], "lo_rth").is_nan() && get(&r[0], "popen") == 50.0);
}

#[test]
fn the_clock_follows_new_york() {
    let mut c = NyClock::default();
    // 14:30 UTC is 09:30 in winter and 10:30 in summer; the clock changes on 2026-03-08 and 2026-11-01
    for (d, m) in [((2026, 3, 7), 570), ((2026, 3, 8), 630), ((2026, 10, 31), 630), ((2026, 11, 1), 570), ((2016, 3, 13), 630), ((2016, 11, 6), 570)] {
        assert_eq!(c.split(bar(d, 870, 1.0, 1.0).ts), (Day::civil(d.0, d.1, d.2), m), "{d:?}");
    }
}

#[test]
fn the_overnight_session_is_left_out() {
    assert!(summarize(&[bar(WINTER, 100, 5.0, 1e6), bar(WINTER, 239 + 300, 5.0, 1e6)]).unwrap().is_empty());
}

#[test]
fn days_out_of_order_are_refused() {
    assert!(summarize(&[bar(SUMMER, 900, 5.0, 10.0), bar(WINTER, 900, 5.0, 10.0)]).is_err());
}
