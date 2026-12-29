//! What the broker charges for the fills of one order on one day.
//!
//! Interactive Brokers Pro in the US, by its commission page as captured on 2026-12-24. The least and the ceiling hold for an order and a day: an order left overnight is a new order the next day, one filled
//! in ten pieces is not ten orders. So the charge of a fill is what it adds to the charge of the order so far ([`Bill::add`]).
//!
//! No charge for splits and ticker changes. Not in here: borrow for shorts, interest, market data. The rebate for orders that
//! wait in the book is left out, so tiered prices are slightly too dear for them.
use crate::units::{Shares, Usd};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Plan {
    /// One price a share, everything included.
    Fixed,
    /// Lowest volume, routed by the broker: a lower price, and clearing and exchange fees on top.
    Tiered,
}

/// FINRA's fee on sales. The broker's page of 2026-12-24 charged none; the pause ends on 2026-12-31.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Finra {
    Paused,
    From2027,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Schedule {
    pub plan: Plan,
    pub finra: Finra,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trade {
    Buy,
    Sale,
}

/// Whether the order met one that was waiting, or waited itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Took,
    Waited,
}

const CEILING: f64 = 0.01;
const AUDIT_TRAIL: f64 = 0.000003;
const SEC: f64 = 20.60e-6;
const FINRA: f64 = 0.000195;
const FINRA_MOST: f64 = 9.79;
/// NYSE and FINRA pass-through, a share of the commission.
const PASSED_ON: f64 = 0.000175 + 0.00056;
const CLEARING: f64 = 0.0002;
const CLEARING_MOST: f64 = 0.005;
const TAKE_SHARE: f64 = 0.003;

/// The fills of one order on one day and what they have cost.
#[derive(Clone, Debug, PartialEq)]
pub struct Bill {
    schedule: Schedule,
    trade: Trade,
    shares: f64,
    dollars: f64,
    /// Exchange fees of the fills that took.
    taking: f64,
    charged: Usd,
}

impl Bill {
    pub fn new(schedule: Schedule, trade: Trade) -> Bill {
        Bill { schedule, trade, shares: 0.0, dollars: 0.0, taking: 0.0, charged: Usd::ZERO }
    }

    /// The charge that this fill adds.
    pub fn add(&mut self, shares: Shares, value: Usd, role: Role) -> Usd {
        let (n, v) = (shares.count() as f64, value.dollars());
        if n == 0.0 || v <= 0.0 {
            return Usd::ZERO;
        }
        self.shares += n;
        self.dollars += v;
        match (self.schedule.plan, role) {
            // from $1 a share a price a share, below it a part of the value
            (Plan::Tiered, Role::Took) => self.taking += TAKE_SHARE * if v / n >= 1.0 { n } else { v },
            (Plan::Tiered, Role::Waited) | (Plan::Fixed, Role::Took | Role::Waited) => {}
        }
        let all = Usd::new(self.total());
        let more = all - self.charged;
        self.charged = all;
        more
    }

    pub fn charged(&self) -> Usd {
        self.charged
    }

    fn total(&self) -> f64 {
        let (n, v) = (self.shares, self.dollars);
        let (a_share, least) = match self.schedule.plan {
            Plan::Fixed => (0.005, 1.0),
            Plan::Tiered => (0.0035, 0.35),
        };
        let commission = f64::min(f64::max(least, a_share * n), CEILING * v); // the ceiling beats the least
        let on_sales = match (self.trade, self.schedule.finra) {
            (Trade::Buy, Finra::Paused | Finra::From2027) => 0.0,
            (Trade::Sale, Finra::Paused) => SEC * v,
            (Trade::Sale, Finra::From2027) => SEC * v + f64::min(FINRA * n, FINRA_MOST),
        };
        let on_top = match self.schedule.plan {
            Plan::Fixed => 0.0,
            Plan::Tiered => commission * PASSED_ON + f64::min(CLEARING * n, CLEARING_MOST * v) + self.taking,
        };
        commission + AUDIT_TRAIL * n + on_sales + on_top
    }
}

/// The most that an order can cost when it may be filled on `days` days: what is set aside with its money. The least
/// counts once a day; everything else grows with the shares, however they are spread.
pub fn at_most(schedule: Schedule, trade: Trade, shares: Shares, value: Usd, days: u32) -> Usd {
    (0..days).map(|_| Bill::new(schedule, trade).add(shares, value, Role::Took)).sum()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::units::Price;

    fn bill(plan: Plan, finra: Finra, trade: Trade, n: u64, price: f64, role: Role) -> f64 {
        let n = Shares::new(n);
        Bill::new(Schedule { plan, finra }, trade).add(n, n.at(Price::new(price).unwrap()), role).dollars()
    }

    /// Worked out a second time, by another program, to a millionth of a dollar.
    #[test]
    fn single_orders_cost_what_a_second_program_says() {
        use {Finra::*, Plan::*, Role::*, Trade::*};
        for (plan, finra, trade, n, price, role, want) in [
            (Fixed, Paused, Sale, 1, 0.0871, Took, 0.000875794),
            (Fixed, Paused, Sale, 1, 0.0871, Waited, 0.000875794),
            (Fixed, Paused, Sale, 37, 2.71, Took, 1.002176562),
            (Fixed, Paused, Sale, 37, 2.71, Waited, 1.002176562),
            (Fixed, Paused, Sale, 250, 0.4, Took, 1.002810000),
            (Fixed, Paused, Sale, 250, 0.4, Waited, 1.002810000),
            (Fixed, Paused, Sale, 900, 11.13, Took, 4.709050200),
            (Fixed, Paused, Sale, 900, 11.13, Waited, 4.709050200),
            (Fixed, Paused, Sale, 80000, 1.0, Took, 401.888000000),
            (Fixed, Paused, Sale, 80000, 1.0, Waited, 401.888000000),
            (Fixed, From2027, Buy, 1, 0.0871, Took, 0.000874000),
            (Fixed, From2027, Buy, 1, 0.0871, Waited, 0.000874000),
            (Fixed, From2027, Buy, 37, 2.71, Took, 1.000111000),
            (Fixed, From2027, Buy, 37, 2.71, Waited, 1.000111000),
            (Fixed, From2027, Buy, 250, 0.4, Took, 1.000750000),
            (Fixed, From2027, Buy, 250, 0.4, Waited, 1.000750000),
            (Fixed, From2027, Buy, 900, 11.13, Took, 4.502700000),
            (Fixed, From2027, Buy, 900, 11.13, Waited, 4.502700000),
            (Fixed, From2027, Buy, 80000, 1.0, Took, 400.240000000),
            (Fixed, From2027, Buy, 80000, 1.0, Waited, 400.240000000),
            (Fixed, From2027, Sale, 1, 0.0871, Took, 0.001070794),
            (Fixed, From2027, Sale, 1, 0.0871, Waited, 0.001070794),
            (Fixed, From2027, Sale, 37, 2.71, Took, 1.009391562),
            (Fixed, From2027, Sale, 37, 2.71, Waited, 1.009391562),
            (Fixed, From2027, Sale, 250, 0.4, Took, 1.051560000),
            (Fixed, From2027, Sale, 250, 0.4, Waited, 1.051560000),
            (Fixed, From2027, Sale, 900, 11.13, Took, 4.884550200),
            (Fixed, From2027, Sale, 900, 11.13, Waited, 4.884550200),
            (Fixed, From2027, Sale, 80000, 1.0, Took, 411.678000000),
            (Fixed, From2027, Sale, 80000, 1.0, Waited, 411.678000000),
            (Tiered, Paused, Sale, 1, 0.0871, Took, 0.001337734),
            (Tiered, Paused, Sale, 1, 0.0871, Waited, 0.001076434),
            (Tiered, Paused, Sale, 37, 2.71, Took, 0.470833812),
            (Tiered, Paused, Sale, 37, 2.71, Waited, 0.359833812),
            (Tiered, Paused, Sale, 250, 0.4, Took, 1.228453125),
            (Tiered, Paused, Sale, 250, 0.4, Waited, 0.928453125),
            (Tiered, Paused, Sale, 900, 11.13, Took, 6.241365450),
            (Tiered, Paused, Sale, 900, 11.13, Waited, 3.541365450),
            (Tiered, Paused, Sale, 80000, 1.0, Took, 538.093800000),
            (Tiered, Paused, Sale, 80000, 1.0, Waited, 298.093800000),
            (Tiered, From2027, Buy, 1, 0.0871, Took, 0.001335940),
            (Tiered, From2027, Buy, 1, 0.0871, Waited, 0.001074640),
            (Tiered, From2027, Buy, 37, 2.71, Took, 0.468768250),
            (Tiered, From2027, Buy, 37, 2.71, Waited, 0.357768250),
            (Tiered, From2027, Buy, 250, 0.4, Took, 1.226393125),
            (Tiered, From2027, Buy, 250, 0.4, Waited, 0.926393125),
            (Tiered, From2027, Buy, 900, 11.13, Took, 6.035015250),
            (Tiered, From2027, Buy, 900, 11.13, Waited, 3.335015250),
            (Tiered, From2027, Buy, 80000, 1.0, Took, 536.445800000),
            (Tiered, From2027, Buy, 80000, 1.0, Waited, 296.445800000),
            (Tiered, From2027, Sale, 1, 0.0871, Took, 0.001532734),
            (Tiered, From2027, Sale, 1, 0.0871, Waited, 0.001271434),
            (Tiered, From2027, Sale, 37, 2.71, Took, 0.478048812),
            (Tiered, From2027, Sale, 37, 2.71, Waited, 0.367048812),
            (Tiered, From2027, Sale, 250, 0.4, Took, 1.277203125),
            (Tiered, From2027, Sale, 250, 0.4, Waited, 0.977203125),
            (Tiered, From2027, Sale, 900, 11.13, Took, 6.416865450),
            (Tiered, From2027, Sale, 900, 11.13, Waited, 3.716865450),
            (Tiered, From2027, Sale, 80000, 1.0, Took, 547.883800000),
            (Tiered, From2027, Sale, 80000, 1.0, Waited, 307.883800000),
        ] {
            let got = bill(plan, finra, trade, n, price, role);
            assert!((got - want).abs() < 1.1e-6, "{plan:?} {finra:?} {trade:?} {n} at {price} {role:?}: {got}, not {want}");
        }
    }

    #[test]
    fn the_least_is_charged_once_for_an_order_filled_in_pieces() {
        let s = Schedule { plan: Plan::Tiered, finra: Finra::From2027 };
        let p = Price::new(4.0).unwrap();
        let mut whole = Bill::new(s, Trade::Buy);
        whole.add(Shares::new(100), Shares::new(100).at(p), Role::Waited);
        let mut pieces = Bill::new(s, Trade::Buy);
        let sum: Usd = (0..10).map(|_| pieces.add(Shares::new(10), Shares::new(10).at(p), Role::Waited)).sum();
        assert_eq!((sum, pieces.charged()), (whole.charged(), whole.charged()));
    }

    #[test]
    fn only_the_part_that_took_pays_the_exchange() {
        let s = Schedule { plan: Plan::Tiered, finra: Finra::Paused };
        let half = Shares::new(500).at(Price::new(2.0).unwrap());
        let cost = |a, b| {
            let mut x = Bill::new(s, Trade::Sale);
            (x.add(Shares::new(500), half, a) + x.add(Shares::new(500), half, b)).dollars()
        };
        assert!((cost(Role::Took, Role::Waited) - cost(Role::Waited, Role::Waited) - 1.5).abs() < 1e-5);
    }

    #[test]
    fn nothing_filled_costs_nothing() {
        let mut b = Bill::new(Schedule { plan: Plan::Fixed, finra: Finra::Paused }, Trade::Buy);
        assert_eq!(b.add(Shares::ZERO, Usd::ZERO, Role::Took), Usd::ZERO);
    }

    #[test]
    fn what_is_set_aside_covers_every_way_an_order_can_be_filled() {
        let p = Price::new(0.37).unwrap();
        for plan in [Plan::Fixed, Plan::Tiered] {
            let s = Schedule { plan, finra: Finra::From2027 };
            for first in [0, 1, 40, 135, 269, 270] {
                let (a, b) = (Shares::new(first), Shares::new(270 - first));
                let paid = Bill::new(s, Trade::Buy).add(a, a.at(p), Role::Took) + Bill::new(s, Trade::Buy).add(b, b.at(p), Role::Took);
                assert!(paid <= at_most(s, Trade::Buy, Shares::new(270), Shares::new(270).at(p), 2));
            }
        }
    }
}
