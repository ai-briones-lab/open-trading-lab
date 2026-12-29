//! All accounts of a run, and the few rules that hold over them.
//!
//! Each account has its own money, strategies, limits and stops (`account`); a stop or a mistake in one leaves the others alone. Here:
//! - an order that could trade with a resting order of our own is refused, in whichever account that order is: trading with oneself can
//!   count as a wash trade. A stop is looked at when it is sent, not again when it is triggered;
//! - optionally, the dollars of all accounts together in one stock stay under a share of what it usually trades a day;
//! - missing prices stop the purchases of every account, since they share the feed.
//!
//! The setup check names strategies that could take opposite sides within one account ([`collisions`]). It is a warning: at the order the
//! account itself refuses.
pub use crate::account::Direction;
use crate::account::{Account, Alert, Ask, Booked, Difference, Mismatch, Paid, Refusal, Statement, Stop, StrategyId, Ticket};
use crate::fees::Role;
use crate::types::{Side, Ts};
use crate::units::{Price, Scale, Shares, StockId, Usd};
use std::collections::BTreeMap;

/// Also the order in which accounts come at the same moment.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AccountId(pub u16);

/// An order of one account. Every account counts its own tickets.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Placed {
    pub account: AccountId,
    pub ticket: Ticket,
}

impl Direction {
    fn may_oppose(self, other: Direction) -> bool {
        match (self, other) {
            (Direction::Long, Direction::Long) | (Direction::Short, Direction::Short) => false,
            (Direction::Both, _) | (_, Direction::Both) => true,
            (Direction::Long, Direction::Short) | (Direction::Short, Direction::Long) => true,
        }
    }
}

/// Pairs of strategies in one account that could want opposite sides of the same stock.
pub fn collisions(setup: &[(AccountId, StrategyId, Direction)]) -> Vec<(AccountId, StrategyId, StrategyId)> {
    let pairs = setup.iter().enumerate().flat_map(|(i, a)| setup[i + 1..].iter().map(move |b| (a, b)));
    pairs.filter(|(a, b)| a.0 == b.0 && a.2.may_oppose(b.2)).map(|(a, b)| (a.0, a.1, b.1)).collect()
}

pub struct House {
    accounts: BTreeMap<AccountId, Account>,
    /// Most of a stock over all accounts, as a share of its usual dollars a day. `None`: no such limit.
    of_volume: Option<f64>,
    /// Usual dollars a day. A stock without a number counts as trading nothing when the limit is on.
    usual: BTreeMap<StockId, Usd>,
}

impl House {
    pub fn new(accounts: BTreeMap<AccountId, Account>, of_volume: Option<f64>) -> House {
        House { accounts, of_volume, usual: BTreeMap::new() }
    }

    pub fn account(&self, id: AccountId) -> Option<&Account> {
        self.accounts.get(&id)
    }

    pub fn usually_trades(&mut self, stock: StockId, dollars: Usd) {
        self.usual.insert(stock, dollars);
    }

    /// Strategies of one account that could want opposite sides ([`collisions`]).
    pub fn could_collide(&self) -> Vec<(AccountId, StrategyId, StrategyId)> {
        let all = self.accounts.iter().flat_map(|(&id, a)| a.directions().map(move |(s, d)| (id, s, d)));
        collisions(&all.collect::<Vec<_>>())
    }

    pub fn see(&mut self, stock: StockId, price: Price) {
        self.see_quote(stock, price, price);
    }

    pub fn see_quote(&mut self, stock: StockId, bid: Price, ask: Price) {
        for a in self.accounts.values_mut() {
            a.see_quote(stock, bid, ask);
        }
    }

    pub fn new_day(&mut self) -> Vec<(AccountId, Paid)> {
        self.paid(|a| a.new_day())
    }

    /// Stops the purchases of one account, or of all.
    pub fn stop(&mut self, which: Option<AccountId>, why: Stop) {
        self.each(which, |a| a.stop(why));
    }

    pub fn resume(&mut self, which: Option<AccountId>, why: Stop) {
        self.each(which, |a| a.resume(why));
    }

    /// The stops that began or ended in any account since the last call.
    pub fn alerts(&mut self) -> impl Iterator<Item = (AccountId, Alert)> + '_ {
        self.accounts.iter_mut().flat_map(|(&id, a)| a.alerts().into_iter().map(move |x| (id, x)))
    }

    /// Where the broker's statement cannot be that of this account (`Account::differences`). Whoever asked the broker stops it then: `Event::Stop` with `BrokerDiffers`.
    pub fn differences(&self, account: AccountId, said: &Statement) -> Result<Vec<Difference>, Refusal> {
        self.accounts.get(&account).map(|a| a.differences(said)).ok_or(Refusal::UnknownAccount)
    }

    fn each(&mut self, which: Option<AccountId>, f: impl Fn(&mut Account)) {
        for (_, a) in self.accounts.iter_mut().filter(|(id, _)| which.is_none_or(|w| w == **id)) {
            f(a);
        }
    }

    pub fn ask(&mut self, account: AccountId, ask: Ask, now: Ts) -> Result<Placed, Refusal> {
        if self.meets_own(account, &ask) {
            return Err(Refusal::MeetsOwnOrder);
        }
        let a = self.accounts.get(&account).ok_or(Refusal::UnknownAccount)?;
        if let (Some(share), true) = (self.of_volume, a.opens(&ask)) {
            let all: Usd = self.accounts.values().map(|a| a.in_stock(ask.stock)).sum();
            let most = self.usual.get(&ask.stock).map_or(Usd::ZERO, |v| v.part(share));
            if a.reaches(&ask).is_none_or(|p| all + ask.shares.at(p) > most) {
                return Err(Refusal::AllAccountsFull);
            }
        }
        let a = self.accounts.get_mut(&account).ok_or(Refusal::UnknownAccount)?;
        a.ask(ask, now).map(|ticket| Placed { account, ticket })
    }

    fn meets_own(&self, account: AccountId, ask: &Ask) -> bool {
        let Some(reach) = self.accounts.get(&account).and_then(|a| a.reaches(ask)) else { return false };
        // an exit does not meet the order that it closes
        self.accounts.iter().any(|(&id, a)| {
            let but = ask.closes.filter(|_| id == account);
            match ask.side {
                Side::Buy => a.best(ask.stock, Side::Sell, but).is_some_and(|x| x <= reach),
                Side::Sell => a.best(ask.stock, Side::Buy, but).is_some_and(|x| x >= reach),
            }
        })
    }

    /// A report that does not fit the books stops that account.
    pub fn fill(&mut self, order: Placed, shares: Shares, price: Price, role: Role) -> Result<Booked, Mismatch> {
        self.tell(order, |a| a.fill(order.ticket, shares, price, role))
    }

    pub fn end(&mut self, order: Placed) -> Result<Shares, Mismatch> {
        self.tell(order, |a| a.end(order.ticket))
    }

    /// The broker removed the order because of a split or the end of the stock. The account may know already.
    pub fn removed(&mut self, order: Placed) {
        if let Some(a) = self.accounts.get_mut(&order.account) {
            a.end(order.ticket).ok();
        }
    }

    pub fn split(&mut self, stock: StockId, before: Scale, after: Scale) -> Vec<(AccountId, Paid)> {
        self.paid(|a| a.split(stock, before, after))
    }

    pub fn dividend(&mut self, stock: StockId, a_share: Usd) -> Vec<(AccountId, Paid)> {
        self.paid(|a| a.dividend(stock, a_share))
    }

    pub fn ended(&mut self, stock: StockId, a_share: Usd) -> Vec<(AccountId, Paid)> {
        self.paid(|a| a.ended(stock, a_share))
    }

    fn paid(&mut self, f: impl Fn(&mut Account) -> Vec<Paid>) -> Vec<(AccountId, Paid)> {
        self.accounts.iter_mut().flat_map(|(&id, a)| f(a).into_iter().map(move |p| (id, p))).collect()
    }

    fn tell<T>(&mut self, order: Placed, f: impl FnOnce(&mut Account) -> Result<T, Mismatch>) -> Result<T, Mismatch> {
        let a = self.accounts.get_mut(&order.account).ok_or(Mismatch::UnknownTicket(order.ticket))?;
        let r = f(a);
        if r.is_err() {
            a.stop(Stop::BrokerDiffers);
        }
        r
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::account::{At, Limits};
    use crate::fees::{Finra, Plan, Schedule};

    const ONE: AccountId = AccountId(1);
    const TWO: AccountId = AccountId(2);
    const S: StrategyId = StrategyId(1);
    const X: StockId = StockId(10);

    fn p(x: f64) -> Price {
        Price::new(x).unwrap()
    }
    fn house(of_volume: Option<f64>) -> House {
        let account = || {
            let limits = Limits { order: 1.0, stock: 2.0, from_price: 0.5, orders_a_minute: 100, market_room: None, day_loss: None };
            Account::new(Usd::new(1000.0), Schedule { plan: Plan::Tiered, finra: Finra::Paused }, limits, BTreeMap::from([(S, 2.0)]))
        };
        let mut h = House::new(BTreeMap::from([(ONE, account()), (TWO, account())]), of_volume);
        h.see(X, p(10.0));
        h
    }
    fn order(side: Side, shares: u64, limit: f64) -> Ask {
        Ask { strategy: S, stock: X, side, shares: Shares::new(shares), at: At::Limit(p(limit)), days: 1, closes: None }
    }
    fn hold(h: &mut House, account: AccountId, shares: u64) {
        let t = h.ask(account, order(Side::Buy, shares, 10.0), 0).unwrap();
        h.fill(t, Shares::new(shares), p(10.0), Role::Took).unwrap();
    }

    #[test]
    fn our_accounts_never_trade_with_each_other() {
        let mut h = house(None);
        hold(&mut h, ONE, 10);
        hold(&mut h, TWO, 10);
        let sale = h.ask(ONE, order(Side::Sell, 10, 12.0), 0).unwrap();
        assert_eq!(h.ask(TWO, order(Side::Buy, 1, 12.0), 0), Err(Refusal::MeetsOwnOrder));
        let buy = h.ask(TWO, order(Side::Buy, 1, 11.99), 0).unwrap();
        h.end(sale).unwrap();
        assert_eq!(h.ask(ONE, order(Side::Sell, 10, 11.0), 0), Err(Refusal::MeetsOwnOrder));
        h.end(buy).unwrap();
        h.ask(ONE, order(Side::Sell, 10, 11.0), 0).unwrap();
    }

    #[test]
    fn a_stock_has_one_limit_over_all_accounts() {
        let mut h = house(Some(0.01));
        assert_eq!(h.ask(ONE, order(Side::Buy, 1, 10.0), 0), Err(Refusal::AllAccountsFull)); // volume not known
        h.usually_trades(X, Usd::new(100_000.0));
        hold(&mut h, ONE, 60);
        assert_eq!(h.ask(TWO, order(Side::Buy, 41, 10.0), 0), Err(Refusal::AllAccountsFull));
        hold(&mut h, TWO, 40);
        h.ask(TWO, order(Side::Sell, 40, 10.0), 0).unwrap(); // sales always pass
    }

    #[test]
    fn a_wrong_report_stops_its_account_and_missing_prices_stop_all() {
        let mut h = house(None);
        let unknown = Placed { account: ONE, ticket: Ticket(9) };
        assert_eq!(h.end(unknown), Err(Mismatch::UnknownTicket(Ticket(9))));
        assert_eq!(h.ask(ONE, order(Side::Buy, 1, 10.0), 0), Err(Refusal::Stopped(Stop::BrokerDiffers)));
        hold(&mut h, TWO, 5);
        h.stop(None, Stop::NoPrices);
        assert_eq!(h.ask(TWO, order(Side::Buy, 1, 10.0), 0), Err(Refusal::Stopped(Stop::NoPrices)));
        h.ask(TWO, order(Side::Sell, 5, 10.0), 0).unwrap();
        h.resume(None, Stop::NoPrices);
        assert_eq!(h.ask(ONE, order(Side::Buy, 1, 9.0), 0), Err(Refusal::Stopped(Stop::BrokerDiffers)));
    }

    #[test]
    fn accounts_have_their_own_money() {
        let mut h = house(None);
        hold(&mut h, ONE, 99);
        assert_eq!(h.ask(ONE, order(Side::Buy, 1, 10.0), 0), Err(Refusal::NoCash));
        hold(&mut h, TWO, 99);
        assert_eq!(h.ask(AccountId(3), order(Side::Buy, 1, 10.0), 0), Err(Refusal::UnknownAccount));
    }

    #[test]
    fn the_setup_names_strategies_that_could_collide() {
        use Direction::*;
        let (a, b, c) = (StrategyId(1), StrategyId(2), StrategyId(3));
        assert_eq!(collisions(&[(ONE, a, Long), (ONE, b, Long), (ONE, c, Short)]), vec![(ONE, a, c), (ONE, b, c)]);
        assert_eq!(collisions(&[(ONE, a, Both), (ONE, b, Long)]), vec![(ONE, a, b)]);
        assert_eq!(collisions(&[(ONE, a, Long), (TWO, c, Short)]), vec![]);
    }
}
