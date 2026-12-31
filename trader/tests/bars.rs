//! Two sources of prices made into one.
use std::cell::RefCell;
use tl_engine::calendar::{Day, Session, OPEN};
use tl_engine::types::{Event, Ts, MINUTE};
use tl_trader::bars::{Change, Market, Minutes, Plan, Prices, Source, Traded};
use tl_trader::Res;

/// All exchanges trade 100 shares a minute at 10.0, iex 4 (today 5) at 10.1; what is not 15 minutes old is an error.
struct Free {
    now: RefCell<Ts>,
}

fn today() -> Day {
    Day::parse("2026-12-15").unwrap()
}

impl Market for Free {
    fn sessions(&self, _: Day, _: Day) -> Res<Vec<Session>> {
        Ok(vec![Session { day: Day(today().0 - 1), close: 780 }, Session { day: today(), close: 960 }])
    }
    fn minutes(&self, _: &str, from: Ts, to: Ts, source: Source) -> Res<Minutes> {
        assert!(source == Source::Iex || to <= *self.now.borrow() - 15 * MINUTE, "refused on the free plan");
        let (p, now) = (if source == Source::Iex { 10.1 } else { 10.0 }, *self.now.borrow());
        let volume = |t: Ts| if source == Source::AllExchanges { 100.0 } else if t < today().at(0) { 4.0 } else { 5.0 };
        let bar = |t: Ts| (t, Traded { open: p, high: p, low: p, close: p, volume: volume(t), vwap: p });
        let days = [Day(today().0 - 1), today()];
        Ok(days.iter().flat_map(|d| (OPEN..960).map(|m| d.at(m))).filter(|t| (from..to).contains(t) && *t < now).map(bar).collect())
    }
    fn changes(&self, _: &str, _: Day, _: Day) -> Res<Vec<(Day, Change)>> {
        Ok(vec![(today(), Change::Dividend(0.5))])
    }
}

#[test]
fn the_last_minutes_come_from_one_exchange_and_are_replaced_later() {
    let m = Free { now: RefCell::new(0) };
    let mut p = Prices::new(Plan::Free, vec!["SPY".into()]);
    // minute after the opening, and how many of today's bars are of one exchange
    for (minute, iex) in [(1, 1), (10, 10), (20, 16), (45, 16), (60, 16)] {
        let now = today().at(OPEN + minute);
        *m.now.borrow_mut() = now;
        assert_eq!(p.update(&m, now), []);
        let bars: Vec<_> = p.events("SPY").iter().filter_map(|e| if let Event::Bar(b) = e { Some(*b) } else { None }).collect();
        let new: Vec<_> = bars.iter().filter(|b| b.ts > today().at(0)).collect();
        assert_eq!(new.len() as i64, minute, "each minute once");
        assert_eq!(new.iter().filter(|b| b.close == 10.1).count(), iex);
        // 4 of 100 yesterday: times 25; today 5 of 100: times 20 once 30 minutes are known
        let scale = if minute - 16 >= 30 { 20.0 } else { 25.0 };
        assert_eq!(new.last().unwrap().volume, 5.0 * scale);
        assert!(p.events("SPY").windows(2).all(|w| w[0].key() <= w[1].key()));
        assert!(p.events("SPY").iter().any(|e| matches!(e, Event::Dividend { a_share, .. } if *a_share == 0.5)));
    }
}
