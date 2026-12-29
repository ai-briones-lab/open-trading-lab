//! The noise-area rules on made-up days.
use std::sync::Arc;
use tl_engine::calendar::{Day, Session, CLOSE, EARLY, OPEN};
use tl_engine::engine::*;
use tl_engine::feed::VecFeed;
use tl_engine::ideas::{trips, Trip};
use tl_engine::noise_area::*;
use tl_engine::types::*;

const FIRST: Day = Day(19_905); // 2024-07-01

/// Opens at 100 and stands at `price(minute)` from then on.
fn day(n: i32, close: i64, price: impl Fn(i64) -> f64) -> (Session, Vec<Event>) {
    let day = Day(FIRST.0 + n);
    let phase = |m, phase| Event::Phase { ts: day.at(m), phase };
    let mut out = vec![phase(EARLY, Phase::Day), phase(OPEN, Phase::Open), phase(close, Phase::Close)];
    for m in OPEN..close {
        let (open, close) = (if m == OPEN { 100.0 } else { price(m) }, price(m));
        out.push(Event::Bar(Bar { ts: day.at(m + 1) - 1, sym: 0, open, low: open.min(close), high: open.max(close), close, vwap: close, volume: 1e6 }));
    }
    (Session { day, close }, out)
}

fn run(days: Vec<(Session, Vec<Event>)>, exit: Exit) -> Vec<Trip> {
    run_with(days, Rules { exit, days: 14, every: 30, dollars: 1e4, steady: None })
}
fn run_with(days: Vec<(Session, Vec<Event>)>, rules: Rules) -> Vec<Trip> {
    let (sessions, events): (Vec<Session>, Vec<Vec<Event>>) = days.into_iter().unzip();
    let mut events = events.concat();
    events.sort_by_key(Event::key);
    let lane = Lane {
        name: "x".into(),
        delays: Delays { feed: 0, decide: 0, order: 0, report: 0 },
        rules: FillRules { market: MarketRule::RestUnfilled, limit: LimitRule::Middle, stale_after: None },
        strategy: Box::new(NoiseArea::new(rules, Arc::from(sessions))),
    };
    let names = [Name { symbol: "X".into(), t_active: 0 }];
    let rule = BarRule { market: Some(0.0), ..BarRule::both(1.0) };
    trips(&run_bars(&mut VecFeed::new(events), &names, vec![(lane, rule)], FIRST.at(0), Day(FIRST.0 + 60).at(0)).lanes[0].fills).unwrap()
}
/// `n` days that move 1% from the open and end where they began.
fn usual(n: i32) -> Vec<(Session, Vec<Event>)> {
    (0..n).map(|i| day(i, CLOSE, |m| if m < CLOSE - 1 { 101.0 } else { 100.0 })).collect()
}
fn at(n: i32, h: i64, m: i64) -> Ts {
    Day(FIRST.0 + n).at(h * 60 + m + 1) - 1
}

#[test]
fn it_goes_with_a_price_beyond_the_usual_move_and_leaves_at_the_close() {
    let jump = |m: i64| if m < 11 * 60 { 100.9 } else if m < CLOSE - 1 { 102.0 } else { 103.0 };
    let t = run([usual(10), vec![day(10, CLOSE, jump)]].concat(), Exit::Band);
    assert_eq!(t, vec![Trip { sym: 0, side: Side::Buy, shares: 98, opened: at(10, 11, 30), closed: Day(FIRST.0 + 10).at(CLOSE), entry: 102.0, exit: 103.0 }]);
    // one day less is not enough to know what is usual
    assert_eq!(run([usual(9), vec![day(9, CLOSE, jump)]].concat(), Exit::Band), vec![]);
}

#[test]
fn back_inside_it_leaves_and_on_the_other_side_it_turns() {
    let path = |m: i64| if m < 11 * 60 { 102.0 } else if m < 12 * 60 { 98.0 } else { 100.0 };
    let t = run([usual(12), vec![day(12, CLOSE, path)]].concat(), Exit::Band);
    let found: Vec<_> = t.iter().map(|t| (t.side, t.opened, t.closed, t.entry, t.exit)).collect();
    assert_eq!(found, vec![(Side::Buy, at(12, 10, 0), at(12, 11, 30), 102.0, 98.0), (Side::Sell, at(12, 11, 30), at(12, 12, 30), 98.0, 100.0)]);
}

#[test]
fn a_day_that_ends_early_is_closed_early_and_opens_nothing_in_its_last_half_hour() {
    let late = |m: i64| if m < 12 * 60 + 30 { 100.0 } else { 105.0 };
    assert_eq!(run([usual(10), vec![day(10, 780, late)]].concat(), Exit::Band), vec![]);
    let t = run([usual(10), vec![day(10, 780, |_| 105.0)]].concat(), Exit::Band);
    assert_eq!(t.iter().map(|t| (t.opened, t.closed)).collect::<Vec<_>>(), vec![(at(10, 10, 0), Day(FIRST.0 + 10).at(780))]);
}

#[test]
fn with_the_average_price_a_price_that_only_stands_still_is_not_enough() {
    let days = |last: f64| [usual(12), vec![day(12, CLOSE, move |m| if m < 595 { 102.0 } else { last })]].concat();
    assert_eq!(run(days(102.0), Exit::Vwap), vec![]);
    assert_eq!(run(days(102.5), Exit::Vwap).len(), 1);
}

#[test]
fn what_comes_later_changes_no_order_before() {
    let path = |after: f64| move |m: i64| if m < 11 * 60 { 102.0 } else { after };
    let opened = |after| run([usual(12), vec![day(12, CLOSE, path(after))]].concat(), Exit::Band)[0];
    let (a, b) = (opened(90.0), opened(110.0));
    assert_eq!((a.opened, a.entry, a.shares, a.side), (b.opened, b.entry, b.shares, b.side));
}

#[test]
fn it_looks_as_often_and_as_far_back_as_the_rules_say() {
    let rules = |days, every| Rules { exit: Exit::Band, days, every, dollars: 1e4, steady: None };
    let jump = |m: i64| if m < 602 { 100.0 } else { 105.0 };
    let days = |n| [usual(n), vec![day(n, CLOSE, jump)]].concat();
    assert_eq!(run_with(days(12), rules(14, 5))[0].opened, at(12, 10, 5));
    assert_eq!(run_with(days(12), rules(14, 30))[0].opened, at(12, 10, 30));
    // five sevenths of 7 days are 5
    assert_eq!((run_with(days(5), rules(7, 30)).len(), run_with(days(4), rules(7, 30)).len()), (1, 0));
    // days that moved 10% are forgotten after 7, not after 14
    let wild = |n: i32| (0..n).map(|i| day(i, CLOSE, |m| if m < CLOSE - 1 { 110.0 } else { 100.0 }));
    let then: Vec<_> = wild(5).chain((5..12).map(|i| day(i, CLOSE, |m| if m < CLOSE - 1 { 101.0 } else { 100.0 }))).chain([day(12, CLOSE, |_| 103.0)]).collect();
    let last = |r: Rules| run_with(then.clone(), r).iter().filter(|t| t.opened > Day(FIRST.0 + 12).at(0)).count();
    assert_eq!((last(rules(7, 30)), last(rules(14, 30))), (1, 0));
}
