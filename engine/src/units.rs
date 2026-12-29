//! Quantities that must not be mixed, each a type of its own.
//!
//! Prices as traded, dollars and shares are whole numbers, so sums are exact and two prices are equal or not. Prices and
//! shares on the scale of a stock's history are fractions: they only compare days on both sides of a split.
//! What is not defined here does not compile: a raw price against an adjusted one, dollars plus shares.
use std::iter::Sum;
use std::ops::{Add, AddAssign, Neg, Sub, SubAssign};

const MICRO: f64 = 1e6;

/// A price a share as it was traded or quoted that day, in millionths of a dollar.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Price(i64);

/// Dollars, in millionths. Negative: owed or paid.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Usd(i64);

/// Whole shares there were on that day.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Shares(u64);

/// A price on the scale of the stock's history: `Price` x `Scale`.
#[derive(Clone, Copy, Debug, PartialEq, PartialOrd)]
pub struct AdjPrice(f64);

/// Shares on the scale of the stock's history: the same number before and after a split.
#[derive(Clone, Copy, Debug, PartialEq, PartialOrd)]
pub struct AdjShares(f64);

/// What a raw price of one day is multiplied with to stand on the scale of the history. Changes on the day of a split.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Scale(f64);

/// One company over all its tickers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct StockId(pub u32);

impl Price {
    /// `None`: not a price (zero, negative, not a number, or beyond a billion dollars).
    pub fn new(dollars: f64) -> Option<Price> {
        let micro = (dollars * MICRO).round();
        ((1.0..1e15).contains(&micro)).then_some(Price(micro as i64))
    }
    pub fn dollars(self) -> f64 {
        self.0 as f64 / MICRO
    }
    /// The nearest price at or below this one that an order may carry: whole cents from $1, a hundredth of a cent below.
    /// `None` below $0.0001.
    pub fn tick_down(self) -> Option<Price> {
        let p = self.0 - self.0 % self.tick();
        (p > 0).then_some(Price(p))
    }
    /// The nearest price at or above this one that an order may carry.
    pub fn tick_up(self) -> Price {
        let t = self.tick();
        Price((self.0 + t - 1) / t * t)
    }
    fn tick(self) -> i64 {
        if self.0 >= 1_000_000 { 10_000 } else { 100 }
    }
    /// Halfway between the two, down to a millionth.
    pub fn middle(self, other: Price) -> Price {
        Price((self.0 + other.0) / 2)
    }
}

impl Usd {
    pub const ZERO: Usd = Usd(0);
    /// To the nearest millionth. Not for a number that is not finite: that is an error of the caller and stops the run.
    pub fn new(dollars: f64) -> Usd {
        let micro = (dollars * MICRO).round();
        assert!(micro.abs() < 9e18, "not an amount of money: {dollars}");
        Usd(micro as i64)
    }
    pub fn dollars(self) -> f64 {
        self.0 as f64 / MICRO
    }
    /// This part of the amount, for limits given as a share of the account.
    pub fn part(self, share: f64) -> Usd {
        Usd::new(self.dollars() * share)
    }
    /// The most whole shares the amount pays at this price; none when it is negative.
    pub fn buys(self, price: Price) -> Shares {
        Shares((self.0.max(0) / price.0) as u64)
    }
}

impl Shares {
    pub const ZERO: Shares = Shares(0);
    pub fn new(n: u64) -> Shares {
        Shares(n)
    }
    pub fn count(self) -> u64 {
        self.0
    }
    /// `None`: more taken away than there are.
    pub fn less(self, other: Shares) -> Option<Shares> {
        self.0.checked_sub(other.0).map(Shares)
    }
    pub fn at(self, price: Price) -> Usd {
        let micro = self.0 as i128 * price.0 as i128;
        Usd(i64::try_from(micro).expect("a position above nine trillion dollars is an error of the caller"))
    }
}

impl Scale {
    pub const ONE: Scale = Scale(1.0);
    /// `None`: not a scale (zero, negative, not finite).
    pub fn new(f: f64) -> Option<Scale> {
        (f.is_finite() && f > 0.0).then_some(Scale(f))
    }
    pub fn adjust(self, p: Price) -> AdjPrice {
        AdjPrice(p.dollars() * self.0)
    }
    /// The price of the history as it was traded on the day of this scale. `None`: too small to be a price.
    pub fn raw(self, p: AdjPrice) -> Option<Price> {
        Price::new(p.0 / self.0)
    }
    pub fn adjust_shares(self, n: Shares) -> AdjShares {
        AdjShares(n.0 as f64 / self.0)
    }
    /// Whole shares on the day of this scale, and the fraction of one that a reverse split leaves over (paid in cash).
    pub fn shares(self, n: AdjShares) -> (Shares, f64) {
        let x = n.0 * self.0;
        let near = x.round();
        let whole = if (x - near).abs() < 1e-6 { near } else { x.floor() };
        (Shares(whole as u64), (x - whole).max(0.0))
    }
}

impl AdjPrice {
    /// This price moved by a share of itself: 0.03 is 3% above.
    pub fn moved(self, by: f64) -> AdjPrice {
        AdjPrice(self.0 * (1.0 + by))
    }
    pub fn max(self, other: AdjPrice) -> AdjPrice {
        AdjPrice(self.0.max(other.0))
    }
}

impl Add for Usd {
    type Output = Usd;
    fn add(self, o: Usd) -> Usd {
        Usd(self.0 + o.0)
    }
}
impl Sub for Usd {
    type Output = Usd;
    fn sub(self, o: Usd) -> Usd {
        Usd(self.0 - o.0)
    }
}
impl Neg for Usd {
    type Output = Usd;
    fn neg(self) -> Usd {
        Usd(-self.0)
    }
}
impl AddAssign for Usd {
    fn add_assign(&mut self, o: Usd) {
        self.0 += o.0;
    }
}
impl SubAssign for Usd {
    fn sub_assign(&mut self, o: Usd) {
        self.0 -= o.0;
    }
}
impl Sum for Usd {
    fn sum<I: Iterator<Item = Usd>>(i: I) -> Usd {
        i.fold(Usd::ZERO, Add::add)
    }
}
impl Add for Shares {
    type Output = Shares;
    fn add(self, o: Shares) -> Shares {
        Shares(self.0 + o.0)
    }
}
impl AddAssign for Shares {
    fn add_assign(&mut self, o: Shares) {
        self.0 += o.0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(x: f64) -> Price {
        Price::new(x).unwrap()
    }
    fn scale(f: f64) -> Scale {
        Scale::new(f).unwrap()
    }

    #[test]
    fn a_sum_of_cents_is_exact() {
        assert_eq!((0..10).map(|_| Usd::new(0.1)).sum::<Usd>(), Usd::new(1.0));
        assert_eq!(Shares::new(3).at(p(0.1)), Usd::new(0.3));
    }

    #[test]
    fn what_is_no_price_is_refused() {
        for x in [0.0, -1.0, f64::NAN, f64::INFINITY, 1e-9] {
            assert_eq!(Price::new(x), None, "{x}");
        }
        assert!(Scale::new(0.0).is_none() && Scale::new(f64::NAN).is_none());
    }

    #[test]
    fn an_order_price_has_cents_from_one_dollar_and_hundredths_of_a_cent_below() {
        assert_eq!(p(1.239).tick_down(), Some(p(1.23)));
        assert_eq!(p(1.231).tick_up(), p(1.24));
        assert_eq!(p(1.23).tick_up(), p(1.23));
        assert_eq!(p(0.12345).tick_down(), Some(p(0.1234)));
        assert_eq!(p(0.99999).tick_up(), p(1.0));
        assert_eq!(p(0.00005).tick_down(), None);
        assert_eq!(p(1.23).middle(p(1.24)), p(1.235));
    }

    #[test]
    fn money_buys_whole_shares_and_debt_buys_none() {
        assert_eq!(Usd::new(100.0).buys(p(33.34)), Shares::new(2));
        assert_eq!(Usd::new(0.3).buys(p(0.1)), Shares::new(3));
        assert_eq!(Usd::new(-5.0).buys(p(1.0)), Shares::ZERO);
    }

    #[test]
    fn a_reverse_split_keeps_the_value_and_leaves_a_fraction() {
        // 1 for 10: the history stands on today's scale, so yesterday's prices count ten times
        let (before, after) = (scale(10.0), scale(1.0));
        let held = before.adjust_shares(Shares::new(105));
        let (whole, left) = after.shares(held);
        assert_eq!(whole, Shares::new(10));
        assert!((left - 0.5).abs() < 1e-9);
        assert_eq!(after.raw(before.adjust(p(0.42))), Some(p(4.2)));
    }

    #[test]
    fn shares_come_back_whole_from_a_scale_that_is_no_round_number() {
        for (f, n) in [(1.0 / 3.0, 7), (0.123_456_789, 1_000_003), (1517.25, 1)] {
            let (whole, left) = scale(f).shares(scale(f).adjust_shares(Shares::new(n)));
            assert_eq!(whole, Shares::new(n));
            assert!(left < 1e-6);
        }
    }

    #[test]
    fn no_more_shares_leave_than_there_are() {
        assert_eq!(Shares::new(2).less(Shares::new(3)), None);
        assert_eq!(Shares::new(3).less(Shares::new(3)), Some(Shares::ZERO));
    }
}
