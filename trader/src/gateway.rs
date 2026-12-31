//! What the trader asks of a broker. `alpaca` answers for a real one, `tests/world` for a made-up one.
use crate::fact::{End, NewOrder, Said};
use crate::names::{OrderId, Ticker};
use crate::Res;
use std::collections::BTreeMap;
use tl_engine::types::Ts;
use tl_engine::units::{Price, Shares};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MarketHours {
    pub open: bool,
    /// Of the next session, or its end when it is open now.
    pub opens: Ts,
    pub closes: Ts,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Account {
    pub number: String,
    pub said: Said,
    /// The broker takes orders from it.
    pub may_trade: bool,
}

/// What became of sending an order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Sent {
    /// It is there, under this name of the broker.
    There(String),
    /// Refused for certain; nothing is there.
    Refused(String),
    /// No answer, or none that says it: the order can be there.
    Unknown(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Looked {
    pub broker: String,
    pub filled: Shares,
    /// `None`: it can still be filled.
    pub end: Option<End>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Execution {
    /// The broker's name of the fill, the same whenever it is asked.
    pub exec: String,
    /// The broker's name of the order.
    pub order: String,
    pub shares: Shares,
    pub price: Price,
    pub traded: Ts,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Offer {
    pub bid: Option<Price>,
    pub ask: Option<Price>,
    pub last: Option<Price>,
}

pub trait Gateway {
    fn hours(&self) -> Res<MarketHours>;
    fn account(&self) -> Res<Account>;
    /// Shares of the whole account, below nothing for a short. Fractions occur when somebody trades by hand.
    fn positions(&self) -> Res<BTreeMap<Ticker, f64>>;
    /// At the market, for today.
    fn send(&self, order: &NewOrder) -> Sent;
    /// `None`: the broker says that it does not know this order.
    fn look(&self, order: &OrderId) -> Res<Option<Looked>>;
    /// Asks for the end of an order by the broker's name; whether it ended so, `look` says.
    fn cancel(&self, broker: &str) -> Res<()>;
    /// All fills of the account since a moment, the oldest first.
    fn fills(&self, since: Ts) -> Res<Vec<Execution>>;
    fn offer(&self, t: &Ticker) -> Res<Offer>;
}
