//! What the books hold and have earned, as text for a terminal.
use crate::fact::Orders;
use crate::names::plain;
use crate::state::State;
use crate::times::text;
use std::fmt::Write;
use tl_engine::calendar::NyClock;
use tl_engine::types::Ts;
use tl_engine::units::Usd;

fn dollars(u: Usd) -> String {
    format!("{:+.2}", u.dollars())
}

pub fn status(s: &State, now: Ts) -> String {
    let mut out = String::new();
    let today = NyClock::default().split(now).0;
    let mut line = |x: String| writeln!(out, "{x}").expect("text in memory takes everything");
    line(format!("account {}   last minute {}", s.on.as_deref().unwrap_or("none yet"), s.minute.map_or("none yet".into(), text)));
    if let Some((_, a)) = s.account {
        line(format!("the broker says: worth ${:.2}, cash ${:.2}", a.worth.dollars(), a.cash.dollars()));
    }
    for (id, b) in &s.books {
        let worth = b.worth(&s.prices);
        let kind = match b.orders {
            Orders::Broker => "",
            Orders::Shadow => "  (shadow: no orders)",
        };
        line(format!(
            "\n{id}{kind}  ${:.2}   today {}   since it began {}", worth.dollars(), dollars(worth - b.worth_before(today)), dollars(worth - b.began_with)
        ));
        if let Some(why) = &b.paused {
            line(format!("  PAUSED: {why}"));
        }
        for (t, p) in &b.holds {
            let last = s.prices.get(t).map_or(String::new(), |x| format!(", now {}: {}", x.dollars(), dollars(p.held.worth(*x) - p.price().map_or(Usd::ZERO, |c| p.held.worth(c)))));
            line(format!("  holds {} {t} at {:.4}{last}", p.held.0, p.price().map_or(0.0, |x| x.dollars())));
        }
        for o in s.open_orders().filter(|o| o.new.book == *id) {
            line(format!("  open order {}: {} {} {}, {} filled", o.new.id, plain::word(o.new.side), o.new.shares.count(), o.new.ticker, o.filled.count()));
        }
        let gains: Vec<Usd> = b.trips.iter().filter(|t| t.ended.is_some_and(|e| NyClock::default().split(e).0 == today)).filter_map(|t| t.gain()).collect();
        line(format!("  round trips: {} today, {}; {} in all", gains.len(), dollars(gains.iter().copied().sum()), b.trips.iter().filter(|t| t.ended.is_some()).count()));
    }
    if !s.alerts.is_empty() {
        line("\nlast alerts:".into());
    }
    for (at, book, what) in s.alerts.iter().rev().take(10) {
        line(format!("  {} {}{what}", text(*at), book.as_ref().map_or(String::new(), |b| format!("{b}: "))));
    }
    out
}
