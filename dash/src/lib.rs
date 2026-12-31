//! Web server of the dashboard.
//!
//! It answers the pages in `web/` with what the stored prices and the results of the engine hold. It never talks to a broker; the one
//! thing it can write is a command to a trader (`live`).
//!
//! Numbers go to a screen: rounding is the last step before the answer.
pub mod candles;
pub mod chart;
pub mod files;
pub mod http;
pub mod live;
pub mod reports;
pub mod runs;
pub mod server;
pub mod times;
pub mod trades;
