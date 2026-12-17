//! Tick engine: replays a day of trades and quotes as if it arrived live and simulates the fills.
//!
//! The meaning of time, event order, excluded prints and fills is fixed here and in `tests/rules.rs`.
//! Strategies see only what had reached them at their own clock; there is no wall clock on the event path.
//! No order gateway and no network code.
pub mod engine;
pub mod batch;
pub mod builtin;
pub mod feed;
pub mod replay;
pub mod strategy;
pub mod types;
