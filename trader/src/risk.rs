//! The limits of a book. An order that only gives back what is held always passes: a stopped book must be able to sell.
use crate::names::Held;
use serde::Deserialize;
use std::fmt;
use tl_engine::units::Usd;

/// Prices move between the decision and the check.
const SLACK: f64 = 0.01;

#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Limits {
    /// All that is held, long and short added up, as a multiple of what the book is worth.
    #[serde(default = "one")]
    pub most_held: f64,
    /// Of its worth at the end of the day before. From there on the book is sold out and paused.
    #[serde(default = "three")]
    pub daily_loss_percent: f64,
    #[serde(default = "two_hundred")]
    pub orders_a_day: u32,
}

fn one() -> f64 {
    1.0
}
fn three() -> f64 {
    3.0
}
fn two_hundred() -> u32 {
    200
}

impl Default for Limits {
    fn default() -> Limits {
        Limits { most_held: one(), daily_loss_percent: three(), orders_a_day: two_hundred() }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum No {
    Paused(String),
    /// The broker says that the account holds something else than the books do.
    BrokerDiffers,
    TooManyOrders(u32),
    DailyLoss(f64),
    TooMuch { held: Usd, most: Usd },
}

impl fmt::Display for No {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            No::Paused(why) => write!(f, "the book is paused: {why}"),
            No::BrokerDiffers => write!(f, "the broker holds something else in it than the books do"),
            No::TooManyOrders(n) => write!(f, "{n} orders today are the most it may send"),
            No::DailyLoss(p) => write!(f, "it has lost {p:.2}% today"),
            No::TooMuch { held, most } => write!(f, "it would hold ${:.0}, and ${:.0} is the most", held.dollars(), most.dollars()),
        }
    }
}

/// A book at the moment of an order.
pub struct Now {
    pub paused: Option<String>,
    pub differs: bool,
    pub orders_today: u32,
    pub worth: Usd,
    pub worth_before: Usd,
    /// In the stock of the order, with what is on its way.
    pub held: Held,
    /// In the stock after the order, and in all others, long and short added up.
    pub would_hold: Usd,
}

/// What a book has lost since the day before, in percent; below nothing for a gain.
pub fn lost(before: Usd, now: Usd) -> f64 {
    if before > Usd::ZERO { (before - now).dollars() / before.dollars() * 100.0 } else { 0.0 }
}

pub fn gives_back(held: Held, change: Held) -> bool {
    held.side() == -change.side() && change.shares() <= held.shares()
}

pub fn check(l: &Limits, now: &Now, change: Held) -> Result<(), No> {
    if gives_back(now.held, change) {
        return Ok(());
    }
    if let Some(why) = &now.paused {
        return Err(No::Paused(why.clone()));
    }
    if now.differs {
        return Err(No::BrokerDiffers);
    }
    if now.orders_today >= l.orders_a_day {
        return Err(No::TooManyOrders(now.orders_today));
    }
    let loss = lost(now.worth_before, now.worth);
    if loss >= l.daily_loss_percent {
        return Err(No::DailyLoss(loss));
    }
    let most = now.worth.max(Usd::ZERO).part(l.most_held);
    if now.would_hold > most.part(1.0 + SLACK) {
        return Err(No::TooMuch { held: now.would_hold, most });
    }
    Ok(())
}
