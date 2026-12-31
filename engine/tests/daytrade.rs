//! The day strategies on made-up minutes with known answers.
use std::sync::Arc;
use std::collections::BTreeMap;
use tl_engine::calendar::{Day, Session, CLOSE, EARLY, OPEN};
use tl_engine::daytrade::Days;
use tl_engine::engine::*;
use tl_engine::feed::VecFeed;
use tl_engine::ideas::{trips, Trip};
use tl_engine::rsi_scalp::{Rules, RsiScalp};
use tl_engine::strategy::Strategy;
use tl_engine::types::*;
use tl_engine::vwap_trend::VwapTrend;

const DAY: Day = Day(19_905); // 2024-07-01

/// One day whose minutes open and end at `price(minute)`; `None`: the minute has no trade.
fn run(close: i64, price: impl Fn(i64) -> Option<f64>, make: impl Fn(Arc<[Session]>) -> Box<dyn Strategy>) -> Vec<Trip> {
    let phase = |m, phase| Event::Phase { ts: DAY.at(m), phase };
    let mut events = vec![phase(EARLY, Phase::Day), phase(OPEN, Phase::Open), phase(close, Phase::Close)];
    for m in OPEN..close {
        if let Some(p) = price(m) {
            events.push(Event::Bar(Bar { ts: DAY.at(m + 1) - 1, sym: 0, open: p, low: p, high: p, close: p, vwap: p, volume: 1e6 }));
        }
    }
    events.sort_by_key(Event::key);
    let lane = Lane {
        name: "x".into(),
        delays: Delays { feed: 0, decide: 0, order: 0, report: 0 },
        rules: FillRules { market: MarketRule::RestUnfilled, limit: LimitRule::Middle, stale_after: None },
        strategy: make(Arc::from([Session { day: DAY, close }])),
    };
    let names = [Name { symbol: "X".into(), t_active: 0 }];
    let rule = BarRule { market: Some(0.0), ..BarRule::both(1.0) };
    trips(&run_bars(&mut VecFeed::new(events), &names, vec![(lane, rule)], DAY.at(0), Day(DAY.0 + 1).at(0)).lanes[0].fills).unwrap()
}
fn vwap(close: i64, price: impl Fn(i64) -> Option<f64>) -> Vec<Trip> {
    run(close, price, |s| Box::new(VwapTrend::new(1e4, s)))
}
fn rsi(minutes: u32, price: impl Fn(i64) -> Option<f64>) -> Vec<Trip> {
    run(CLOSE, price, |s| Box::new(RsiScalp::new(Rules { minutes, dollars: 1e4 }, s)))
}
/// Side, minute of the first and the last fill, prices.
fn short(t: &[Trip]) -> Vec<(Side, i64, i64, f64, f64)> {
    let minute = |ts: Ts| (ts - DAY.at(0)) / DAY.at(1).abs_diff(DAY.at(0)) as i64;
    t.iter().map(|t| (t.side, minute(t.opened), minute(t.closed), t.entry, t.exit)).collect()
}

#[test]
fn it_follows_the_side_of_the_average_price_from_the_next_minute_on() {
    // 100, then 101 from 9:31 and 90 from 11:00
    let t = vwap(CLOSE, |m| Some(if m == OPEN { 100.0 } else if m < 660 { 101.0 } else { 90.0 }));
    assert_eq!(short(&t), vec![(Side::Buy, 572, 661, 101.0, 90.0), (Side::Sell, 661, CLOSE, 90.0, 90.0)]);
}

#[test]
fn nothing_changes_in_the_last_ten_minutes_also_on_a_day_that_ends_early() {
    for close in [CLOSE, 780] {
        let turn = |at: i64| move |m: i64| Some(if m == OPEN { 100.0 } else if m < at { 101.0 } else { 90.0 });
        assert_eq!(vwap(close, turn(close - 11)).len(), 1); // seen at the moment the order for the close goes out
        assert_eq!(vwap(close, turn(close - 12)).len(), 2);
    }
}

#[test]
fn it_buys_after_a_fall_and_leaves_when_the_strength_is_back_in_the_middle() {
    // falls a dollar a minute for 14 changes, then rises by five
    let path = |m: i64| Some(if m <= OPEN + 14 { 200.0 - (m - OPEN) as f64 } else { 186.0 + 5.0 * (m - OPEN - 14) as f64 });
    let t = rsi(1, path);
    let first = short(&t)[0];
    assert_eq!((first.0, first.1, first.3), (Side::Buy, OPEN + 15, 191.0));
    // averages after each rise, rise against fall: 0.36 0.93, 0.69 0.86, 1.00 0.80: past the middle with the third, filled in the minute after it
    assert_eq!((first.2, first.4), (OPEN + 18, 206.0));
}

#[test]
fn with_steps_of_five_minutes_only_their_last_price_counts_and_a_minute_without_a_trade_is_no_obstacle() {
    let falling = |m: i64| 200.0 - ((m - OPEN) / 5) as f64;
    let whole = rsi(5, |m| Some(falling(m)));
    // the 15th step ends at 10:45
    assert_eq!(short(&whole)[0], (Side::Buy, 645, CLOSE, 185.0, falling(CLOSE - 1)));
    let noisy = rsi(5, |m| Some(falling(m) + if (m - OPEN) % 5 == 2 { 30.0 } else { 0.0 }));
    assert_eq!(noisy[0].opened, whole[0].opened);
    let gaps = rsi(5, |m| ((m - OPEN) % 5 != 4).then(|| falling(m)));
    assert_eq!(gaps[0].opened, whole[0].opened);
}

#[test]
fn what_comes_later_changes_no_order_before() {
    let path = |after: f64| move |m: i64| Some(if m < 600 { 200.0 - (m - OPEN) as f64 } else { after });
    let first = |t: Vec<Trip>| (t[0].opened, t[0].entry, t[0].shares, t[0].side);
    assert_eq!(first(rsi(1, path(10.0))), first(rsi(1, path(900.0))));
    assert_eq!(first(vwap(CLOSE, path(10.0))), first(vwap(CLOSE, path(900.0))));
}

/// As the paper trader: all that the book owns, today's gains included, in whole shares; given back in the minute that begins two before the close.
#[test]
fn a_book_like_the_paper_trader_trades_with_what_it_owns_and_leaves_two_minutes_before_the_close() {
    for close in [CLOSE, 780] {
        // long at 101 from 9:31, short at 110 from 11:00; the turn that the last minute before 15:58 asks for is none
        let price = move |m: i64| Some(if m == OPEN { 100.0 } else if m < 660 { 101.0 + (m - OPEN) as f64 / 100.0 } else if m < close - 3 { 90.0 } else { 200.0 });
        let paper = |day: Day| run(close, price, move |s| Box::new(VwapTrend::new(1e4, Days::as_paper(s, BTreeMap::from([(day, 5000.0)])))));
        let t = paper(DAY);
        assert_eq!(short(&t).iter().map(|t| (t.0, t.1, t.2)).collect::<Vec<_>>(), vec![(Side::Buy, 572, 661), (Side::Sell, 661, close - 2)]);
        // 5000 / 101.01, then what is left after the fall from 101.02 to 90
        assert_eq!((t[0].shares, t[1].shares), (49, ((5000.0 - 49.0 * (101.02 - 90.0)) / 90.0) as u32));
        assert_eq!(paper(Day(DAY.0 - 1)).len(), 0, "a day on which its worth is not known");
    }
}
