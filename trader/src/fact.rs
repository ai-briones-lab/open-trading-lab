//! What has happened, one [`Fact`] a line of the record. The state of all books follows from the facts alone (`state`), so nothing is kept twice.
use crate::names::{plain, BookId, Held, OrderId, Ticker};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use tl_engine::types::{Side, Ts};
use tl_engine::units::{Price, Shares, Usd};

/// Where the orders of a book go.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Orders {
    /// Nowhere: each is filled in the record at the price quoted at that moment.
    Shadow,
    /// To the broker's account of the setup, paper or real.
    Broker,
}

/// Why an order is over.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum End {
    Filled,
    Cancelled,
    Expired,
    /// By the broker, at once or later.
    Rejected,
    /// The broker does not know it: it never arrived.
    NeverArrived,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct NewOrder {
    pub id: OrderId,
    pub book: BookId,
    pub ticker: Ticker,
    #[serde(with = "plain::side")]
    pub side: Side,
    #[serde(with = "plain::shares")]
    pub shares: Shares,
    /// The price at which it was decided, and the quote when it left: what the way to the market costs is measured from these.
    #[serde(with = "plain::price")]
    pub decided: Price,
    #[serde(with = "plain::maybe_price")]
    pub bid: Option<Price>,
    #[serde(with = "plain::maybe_price")]
    pub ask: Option<Price>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Fact {
    /// The program has started, on this account of the broker.
    Started { program: String, account: String },
    /// A new book.
    Opened {
        book: BookId,
        #[serde(with = "plain::usd")]
        money: Usd,
        orders: Orders,
    },
    /// A strategy wants another side than its book holds.
    Decided {
        book: BookId,
        ticker: Ticker,
        /// The minute that ended then was the last it saw.
        #[serde(with = "plain::time")]
        seen: Ts,
        #[serde(with = "plain::price")]
        price: Price,
        target: Held,
    },
    /// On file before it leaves.
    Order(NewOrder),
    /// Our own limits refused what a strategy wanted.
    Refused { book: BookId, ticker: Ticker, wanted: Held, why: String },
    /// The broker has it, under a name of its own.
    Arrived { order: OrderId, broker: String },
    /// Sent, and no answer: it can be there or not.
    Unanswered { order: OrderId, why: String },
    CancelAsked { order: OrderId },
    Fill {
        order: OrderId,
        /// The broker's name of this fill, or ours in a shadow book. Booked once only.
        exec: String,
        #[serde(with = "plain::shares")]
        shares: Shares,
        #[serde(with = "plain::price")]
        price: Price,
        /// At the market.
        #[serde(with = "plain::time")]
        traded: Ts,
    },
    /// After its last fill.
    Ended { order: OrderId, end: End, why: Option<String> },
    /// The book opens nothing new; what it holds stays until something sells it.
    Paused { book: BookId, why: String },
    Resumed { book: BookId },
    /// A command was carried out, or could not be.
    Command { file: String, what: String, error: Option<String> },
    /// All books have acted on this minute.
    Minute {
        #[serde(with = "plain::time")]
        minute: Ts,
        /// Dollars of each book, its shares at the last prices.
        worth: BTreeMap<BookId, f64>,
        prices: BTreeMap<Ticker, f64>,
        /// The broker's own numbers for the whole account.
        account: Option<Said>,
    },
    Alert { book: Option<BookId>, text: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Said {
    #[serde(with = "plain::usd")]
    pub worth: Usd,
    #[serde(with = "plain::usd")]
    pub cash: Usd,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    #[serde(with = "plain::time")]
    pub at: Ts,
    pub fact: Fact,
}
