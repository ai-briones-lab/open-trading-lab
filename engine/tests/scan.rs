//! The scanner on hand-made minutes with known answers.
use tl_engine::calendar::{Day, Session, CLOSE};
use tl_engine::scan::{Before, Hit, Rule, Scanner, Unfit};
use tl_engine::types::{Bar, SymId, MINUTE};
use tl_engine::units::Price;

const DAY: Day = Day(20_000);

fn stock(close: f64) -> Option<Before> {
    Some(Before { close: Price::new(close).unwrap(), usual: 10_000.0, unfit: None })
}

/// Rule 0: 20% up, from $1 to $50; rule 1: 50% up.
fn scanner(close: i64, before: Vec<Option<Before>>) -> Scanner {
    let rules = r#"[{"name": "riser", "from": 1, "to": 50, "up": 0.2, "busy": 2, "shares": 1000, "until": 60}, {"name": "big", "from": 1, "to": 50, "up": 0.5, "busy": 2, "shares": 1000, "until": 60}]"#;
    Scanner::new(Session { day: DAY, close }, Rule::list(rules).unwrap(), before)
}

/// A minute in which a stock traded at one price, after a high.
fn bar(sym: SymId, minute: i64, high: f64, close: f64, volume: f64) -> Bar {
    Bar { ts: DAY.at(minute) + MINUTE - 1, sym, open: close, low: close, high, close, vwap: close, volume }
}

fn short(hits: &[Hit]) -> Vec<(SymId, i64, usize)> {
    hits.iter().map(|h| (h.sym, h.minute, h.rule)).collect()
}

#[test]
fn each_rule_finds_a_stock_once() {
    let mut s = scanner(CLOSE, vec![stock(10.0)]);
    let steps = [
        (bar(0, 240, 12.5, 12.5, 19_999.0), vec![]), // too little volume
        (bar(0, 250, 12.0, 11.9, 1.0), vec![]),      // enough now, but only 19% up
        (bar(0, 251, 12.0, 12.0, 1.0), vec![(0, 251, 0)]),
        (bar(0, 252, 16.0, 13.0, 1.0), vec![]),
        (bar(0, 253, 15.0, 15.0, 1.0), vec![(0, 253, 1)]),
        (bar(0, 254, 18.0, 17.0, 1e6), vec![]),
    ];
    for (b, expected) in steps {
        assert_eq!(short(&s.minute(&[b]).unwrap()), expected, "minute {}", (b.began() - DAY.at(0)) / MINUTE);
    }
    let both = scanner(CLOSE, vec![stock(10.0)]).minute(&[bar(0, 600, 20.0, 16.0, 3e4)]).unwrap();
    assert_eq!((short(&both), both[0].below_high, both[0].unfit), (vec![(0, 600, 0), (0, 600, 1)], 16.0 / 20.0 - 1.0, None));
}

#[test]
fn the_limits_of_price_volume_and_time() {
    let one = |close, minute, before: Option<Before>, price, volume| scanner(close, vec![before]).minute(&[bar(0, minute, price, price, volume)]).unwrap().len();
    assert_eq!((one(CLOSE, 700, stock(0.8), 0.99, 3e4), one(CLOSE, 700, stock(0.8), 1.0, 3e4), one(CLOSE, 700, stock(40.0), 50.0, 3e4), one(CLOSE, 700, stock(40.0), 50.01, 3e4)), (0, 1, 1, 0));
    let quiet = stock(10.0).map(|b| Before { usual: 10.0, ..b });
    assert_eq!((one(CLOSE, 700, quiet, 12.0, 999.0), one(CLOSE, 700, quiet, 12.0, 1000.0)), (0, 1));
    assert_eq!((one(CLOSE, 900, stock(10.0), 12.0, 3e4), one(CLOSE, 901, stock(10.0), 12.0, 3e4)), (1, 0));
    assert_eq!((one(780, 720, stock(10.0), 12.0, 3e4), one(780, 721, stock(10.0), 12.0, 3e4)), (1, 0), "a short day");
}

#[test]
fn an_unfit_stock_is_reported_with_its_reason_and_of_two_copies_the_first_stays() {
    let split = stock(5.0).map(|b| Before { unfit: Some(Unfit::Split), ..b });
    let same = [bar(0, 600, 7.0, 7.0, 3e4), bar(1, 600, 7.0, 7.0, 3e4), bar(2, 600, 7.0, 7.0, 3e4), bar(3, 600, 7.0, 7.0, 4e4)];
    let hits = scanner(CLOSE, vec![split, stock(5.0), stock(5.0), stock(5.0)]).minute(&same).unwrap();
    assert_eq!(hits.iter().map(|h| (h.sym, h.unfit)).collect::<Vec<_>>(), vec![(0, Some(Unfit::Split)), (1, None), (2, Some(Unfit::Copy)), (3, None)]);
}

#[test]
fn a_stock_not_looked_at_is_passed_over_and_a_minute_out_of_order_refused() {
    let mut s = scanner(CLOSE, vec![None, stock(5.0)]);
    assert_eq!(s.minute(&[bar(0, 600, 8.0, 8.0, 2e5), bar(7, 600, 8.0, 8.0, 2e5)]), Ok(vec![]));
    assert_eq!(s.minute(&[]), Ok(vec![]));
    for bad in [vec![bar(1, 600, 8.0, 8.0, 2e5)], vec![bar(1, 601, 8.0, 8.0, 1.0), bar(1, 602, 8.0, 8.0, 1.0)], vec![bar(1, 1200, 8.0, 8.0, 1.0)], vec![bar(1, 601, 8.0, 8.0, 1.0); 2]] {
        assert!(s.minute(&bad).is_err(), "{bad:?}");
    }
}

#[test]
fn late_bars_count_from_the_next_minute_on() {
    let mut s = scanner(CLOSE, vec![stock(5.0)]);
    assert_eq!(s.minute(&[bar(0, 600, 7.0, 7.0, 1.0)]), Ok(vec![]));
    s.late(&[bar(0, 590, 9.0, 8.0, 2e5), bar(3, 590, 9.0, 8.0, 2e5)]);
    assert_eq!(short(&s.minute(&[bar(0, 601, 7.0, 7.0, 1.0)]).unwrap()), vec![(0, 601, 0)]);
}

#[test]
fn a_list_of_rules_with_a_mistake_is_refused() {
    for bad in ["[]", "{}", r#"[{"name": "a"}]"#, r#"[{"name": "a,b", "from": 1, "to": 5, "up": 0.2, "busy": 2, "shares": 1, "until": 60}]"#,
        r#"[{"name": "a", "from": 1, "to": 5, "up": 0.2, "busy": 2, "shares": 1, "until": 60, "down": 1}]"#] {
        assert!(Rule::list(bad).is_err(), "{bad}");
    }
}
