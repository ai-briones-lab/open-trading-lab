//! Times to the second, as text (`2026-12-08T14:31:00Z`) and as New York days.
use serde::Serialize;
use std::time::{SystemTime, UNIX_EPOCH};
use tl_engine::calendar::{Day, NyClock};
use tl_engine::types::{MINUTE, SEC};

/// Whole seconds since 1970, UTC.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
pub struct Unix(pub i64);

impl Unix {
    pub fn now() -> Unix {
        // a clock before 1970 is no clock: every age on the page would be wrong, and is then shown as such
        Unix(SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64))
    }

    /// `2026-12-08T14:31:00`, with or without parts of a second (dropped) and `Z`. Another time zone is an error.
    pub fn parse(s: &str) -> Result<Unix, String> {
        let wrong = || format!("not a UTC time: {s:?}");
        let (date, time) = s.split_once(['T', ' ']).ok_or_else(wrong)?;
        let time = time.strip_suffix('Z').or(time.strip_suffix("+00:00")).unwrap_or(time);
        let (clock, part) = time.split_once('.').unwrap_or((time, "0"));
        let p: Vec<&str> = clock.split(':').collect();
        let two = |x: &str| if x.len() == 2 { x.parse::<u8>().ok() } else { None }.map(i64::from).ok_or_else(wrong);
        let (h, m, sec) = match p[..] {
            [h, m] => (two(h)?, two(m)?, 0),
            [h, m, sec] => (two(h)?, two(m)?, two(sec)?),
            _ => return Err(wrong()),
        };
        if h > 23 || m > 59 || sec > 59 || part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
            return Err(wrong());
        }
        Ok(Unix(Day::parse(date)?.0 as i64 * 86_400 + h * 3600 + m * 60 + sec))
    }

    /// The day it falls on in UTC: for stored days, which are midnights without a time zone.
    pub fn utc_day(self) -> Day {
        Day(self.0.div_euclid(86_400) as i32)
    }

    /// As the pages read it.
    pub fn iso(self) -> String {
        let s = self.0.rem_euclid(86_400);
        format!("{}T{:02}:{:02}:{:02}Z", self.utc_day(), s / 3600, s / 60 % 60, s % 60)
    }

    /// Day and minute after midnight in New York.
    pub fn new_york(self) -> (Day, i64) {
        NyClock::default().split(self.0 * SEC)
    }
}

/// Midnight in New York at the start of a day. `Day::at` counts with the day's summer time, which on the two Sundays of
/// the clock change begins or ends only at 2:00.
pub fn midnight(day: Day) -> Unix {
    let t = day.at(0);
    let hour = 60 * MINUTE;
    let found = [t, t + hour, t - hour].into_iter().find(|&t| NyClock::default().split(t) == (day, 0));
    Unix(found.unwrap_or(t) / SEC)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn iso(s: &str) -> Unix {
        Unix::parse(s).unwrap()
    }

    #[test]
    fn reads_both_kinds_of_stored_time() {
        assert_eq!(iso("2026-12-28T20:58:02.970539Z"), iso("2026-12-28T20:58:02Z"));
        assert_eq!(iso("2026-12-28T20:58:02Z").iso(), "2026-12-28T20:58:02Z");
        for bad in ["2026-12-28", "2026-12-28T25:00:00Z", "2026-12-28T20:58:02+01:00", "2026-02-30T00:00:00Z", "2026-12-28T20:58:02.Z"] {
            assert!(Unix::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn midnight_in_new_york_also_on_the_days_the_clock_changes() {
        for (d, t) in [("2026-12-28", "2026-12-28T05:00:00Z"), ("2026-07-01", "2026-07-01T04:00:00Z"), ("2026-03-08", "2026-03-08T05:00:00Z"),
                       ("2026-03-09", "2026-03-09T04:00:00Z"), ("2026-11-01", "2026-11-01T04:00:00Z"), ("2026-11-02", "2026-11-02T05:00:00Z")] {
            assert_eq!(midnight(Day::parse(d).unwrap()).iso(), t, "{d}");
        }
    }
}
