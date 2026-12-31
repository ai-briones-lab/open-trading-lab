//! Moments as text: `2026-12-30T14:31:00Z`, with a part of a second where there is one. Brokers write them with other offsets too.
use crate::Res;
use tl_engine::calendar::Day;
use tl_engine::types::{Ts, SEC};

/// An RFC 3339 time.
pub fn moment(s: &str) -> Res<Ts> {
    let wrong = || format!("not a time: {s:?}");
    let (day, rest) = s.split_once(['T', ' ']).ok_or_else(wrong)?;
    let cut = rest.find(['Z', '+', '-']).ok_or_else(wrong)?;
    let (clock, offset) = rest.split_at(cut);
    let (clock, part) = clock.split_once('.').unwrap_or((clock, ""));
    let two = |x: &str| x.parse::<i64>().ok().filter(|_| x.len() == 2 && x.bytes().all(|b| b.is_ascii_digit())).ok_or_else(wrong);
    let [h, m, sec] = clock.split(':').collect::<Vec<_>>()[..] else { return Err(wrong()) };
    let seconds = two(h)? * 3600 + two(m)? * 60 + two(sec)?;
    if part.len() > 9 || !part.bytes().all(|b| b.is_ascii_digit()) {
        return Err(wrong());
    }
    let nanos: i64 = format!("{part:0<9}").parse().map_err(|_| wrong())?;
    let offset = match offset.split_at(1) {
        ("Z", "") => 0,
        (sign, hm) => {
            let (h, m) = hm.split_once(':').ok_or_else(wrong)?;
            (two(h)? * 3600 + two(m)? * 60) * if sign == "-" { -1 } else { 1 }
        }
    };
    Ok((Day::parse(day)?.0 as i64 * 86_400 + seconds - offset) * SEC + nanos)
}

/// In UTC.
pub fn text(t: Ts) -> String {
    let (seconds, nanos) = (t.div_euclid(SEC), t.rem_euclid(SEC));
    let (day, s) = (Day(seconds.div_euclid(86_400) as i32), seconds.rem_euclid(86_400));
    let part = if nanos == 0 { String::new() } else { format!(".{nanos:09}").trim_end_matches('0').to_string() };
    format!("{day}T{:02}:{:02}:{:02}{part}Z", s / 3600, s / 60 % 60, s % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_broker_s_times_are_read_whatever_their_offset() {
        let t = moment("2026-12-30T14:30:00Z").unwrap();
        assert_eq!(moment("2026-12-30T09:30:00-05:00"), Ok(t));
        assert_eq!(moment("2026-12-30T09:30:00.123456789-05:00"), Ok(t + 123_456_789));
        assert_eq!((text(t), text(t + 120_000_000)), ("2026-12-30T14:30:00Z".into(), "2026-12-30T14:30:00.12Z".into()));
        assert_eq!(moment(&text(t + 7)), Ok(t + 7));
        for bad in ["", "2026-12-30", "2026-12-30T14:30:00", "2026-12-30T14:30Z", "2026-02-30T14:30:00Z", "2026-12-30T14:30:00+5"] {
            assert!(moment(bad).is_err(), "{bad}");
        }
    }
}
