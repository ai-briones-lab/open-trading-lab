//! Tick engine: replays a day of trades and quotes as if it arrived live and simulates the fills.
//!
//! The meaning of time, event order, excluded prints and fills is fixed here and in `tests/rules.rs`.
//! Strategies see only what had reached them at their own clock; there is no wall clock on the event path.
//! No order gateway and no network code.
pub mod account;
pub mod barfeed;
pub mod batch;
pub mod broker;
pub mod builtin;
pub mod calendar;
pub mod config;
pub mod dayfeed;
pub mod daytrade;
pub mod engine;
pub mod feed;
pub mod fees;
pub mod history;
pub mod house;
pub mod ideas;
pub mod journal;
pub mod largest;
pub mod minute_days;
pub mod noise_area;
pub mod replay;
pub mod rsi_scalp;
pub mod scan;
pub mod sim;
pub mod strategy;
pub mod table;
pub mod types;
pub mod units;
pub mod vwap_trend;
