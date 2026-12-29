//! Days and minutes in New York, and the days on which the exchanges trade.
//!
//! No time zone library: summer time runs from the second Sunday of March to the first Sunday of November, 2:00 local (the rule since 2007).
use crate::types::{Ts, MINUTE};
use std::fmt;
use std::path::Path;

/// Minutes after midnight in New York: trading before the session begins, regular trading, all trading ends.
pub const EARLY: i64 = 240;
pub const OPEN: i64 = 570;
pub const CLOSE: i64 = 960;
pub const LATE: i64 = 1200;

/// A day in New York, counted from 1970-01-01.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Day(pub i32);

impl Day {
    pub fn civil(y: i32, m: u32, d: u32) -> Day {
        let y = if m <= 2 { y - 1 } else { y };
        let era = y.div_euclid(400);
        let yoe = y - era * 400;
        let doy = (153 * (if m > 2 { m as i32 - 3 } else { m as i32 + 9 }) + 2) / 5 + d as i32 - 1;
        Day(era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468)
    }

    /// `YYYY-MM-DD`; anything else, a 30th of February too, is an error.
    pub fn parse(s: &str) -> Result<Day, String> {
        let wrong = || format!("not a date YYYY-MM-DD: {s:?}");
        let p: Vec<u32> = s.split('-').map(|x| x.parse().map_err(|_| wrong())).collect::<Result<_, _>>()?;
        match p[..] {
            [y, m @ 1..=12, d @ 1..=31] if s.len() == 10 => {
                let day = Day::civil(y as i32, m, d);
                (day.ymd() == (y as i32, m, d)).then_some(day).ok_or_else(wrong)
            }
            _ => Err(wrong()),
        }
    }

    pub fn ymd(self) -> (i32, u32, u32) {
        let z = self.0 + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z - era * 146_097;
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let m = if mp < 10 { mp + 3 } else { mp - 9 };
        (yoe + era * 400 + (m <= 2) as i32, m as u32, (doy - (153 * mp + 2) / 5 + 1) as u32)
    }

    /// The month, `YYYY-MM`, as files are named.
    pub fn month(self) -> String {
        let (y, m, _) = self.ymd();
        format!("{y:04}-{m:02}")
    }

    /// UTC time of a minute after midnight of this day. For minutes from 3:00 on: the clock changes at 2:00.
    pub fn at(self, minute: i64) -> Ts {
        (self.0 as i64 * 1440 + minute + if self.summer() { 240 } else { 300 }) * MINUTE
    }

    /// From the second Sunday of March to the day before the first Sunday of November.
    fn summer(self) -> bool {
        let y = self.ymd().0;
        sunday_from(Day::civil(y, 3, 8)) <= self && self < sunday_from(Day::civil(y, 11, 1))
    }
}

impl fmt::Display for Day {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let (y, m, d) = self.ymd();
        write!(f, "{y:04}-{m:02}-{d:02}")
    }
}

/// First Sunday on or after a day; 1970-01-01 was a Thursday.
fn sunday_from(d: Day) -> Day {
    Day(d.0 + (3 - d.0).rem_euclid(7))
}

/// Turns UTC times into New York day and minute. Keeps the year's clock changes, so that times in order cost little.
#[derive(Default)]
pub struct NyClock {
    year: i32,
    /// UTC minutes of the clock changes.
    summer: (i64, i64),
}

impl NyClock {
    pub fn split(&mut self, ts: Ts) -> (Day, i64) {
        let minute = ts.div_euclid(MINUTE);
        let year = Day(minute.div_euclid(1440) as i32).ymd().0;
        if year != self.year {
            let change = |d: Day, m: i64| sunday_from(d).0 as i64 * 1440 + m;
            self.year = year;
            self.summer = (change(Day::civil(year, 3, 8), 7 * 60), change(Day::civil(year, 11, 1), 6 * 60));
        }
        let local = minute - if (self.summer.0..self.summer.1).contains(&minute) { 240 } else { 300 };
        (Day(local.div_euclid(1440) as i32), local.rem_euclid(1440))
    }
}

/// A day on which the exchanges trade, and the minute regular trading ends: 16:00, or 13:00 on a few days.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Session {
    pub day: Day,
    pub close: i64,
}

/// `date,open,close` a line, minutes after midnight, as `market start` (`tl-prices`) writes Alpaca's calendar.
pub fn read_sessions(path: &Path) -> Result<Vec<Session>, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    sessions(&text).map_err(|e| format!("{}: {e}", path.display()))
}

fn sessions(text: &str) -> Result<Vec<Session>, String> {
    let mut out: Vec<Session> = Vec::new();
    for line in text.lines().skip(1) {
        let wrong = || format!("not a trading day: {line:?}");
        let [date, open, close] = line.split(',').collect::<Vec<_>>()[..] else { return Err(wrong()) };
        let minute = |x: &str| x.parse::<i64>().map_err(|_| wrong());
        let s = Session { day: Day::parse(date)?, close: minute(close)? };
        if minute(open)? != OPEN || !(OPEN + 1..=CLOSE).contains(&s.close) || out.last().is_some_and(|p| p.day >= s.day) {
            return Err(wrong());
        }
        out.push(s);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_date_there_and_back() {
        for d in (0..40_000).map(Day) {
            assert_eq!(Day::parse(&d.to_string()), Ok(d));
        }
        assert_eq!(Day::civil(1970, 1, 1), Day(0));
        assert_eq!((Day::civil(2024, 2, 29).0 + 1, Day::civil(2024, 2, 29).month()), (Day::civil(2024, 3, 1).0, "2024-02".into()));
        for s in ["2024-02-30", "2024-13-01", "2024-1-01", "", "2024-01-01x", "20240101"] {
            assert!(Day::parse(s).is_err(), "{s}");
        }
    }

    #[test]
    fn both_ways_agree_on_the_clock_on_every_day() {
        let mut c = NyClock::default();
        for d in Day::civil(2016, 1, 1).0..Day::civil(2030, 1, 1).0 {
            for m in [EARLY, OPEN, LATE] {
                assert_eq!(c.split(Day(d).at(m) + 59), (Day(d), m));
            }
        }
        // 2024-07-01 04:00 New York is 08:00 UTC
        assert_eq!(Day::civil(2024, 7, 1).at(240), 1_719_820_800_000_000_000);
    }

    #[test]
    fn trading_days_are_read_in_order_or_refused() {
        let s = sessions("date,open,close\n2024-07-02,570,960\n2024-07-03,570,780\n").unwrap();
        assert_eq!(s, [Session { day: Day::civil(2024, 7, 2), close: 960 }, Session { day: Day::civil(2024, 7, 3), close: 780 }]);
        for bad in ["2024-07-03,570,780\n2024-07-02,570,960", "2024-07-02,600,960", "2024-07-02,570,1000", "2024-07-02,570"] {
            assert!(sessions(&format!("date,open,close\n{bad}")).is_err(), "{bad}");
        }
    }
}
