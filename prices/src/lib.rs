//! All market data: the nightly download (`nightly`, `download`), what is recorded during the day (`record`), and the daily price history of every US stock,
//! corrected and adjusted, from raw daily bars.
//!
//! Order of a build of the history (`build`): raw bars and corporate actions are read (`store`, `actions`); bars become listings, one
//! per company and ticker (`securities`); tickers of one company are joined (`fold`); each stock's splits, payments and
//! spin-offs are found through the ticker of the day (`match_actions`, `tickers`) and proven where nothing is listed
//! (`evidence`); prices are adjusted (`adjust`); endings and kinds of paper are settled (`listings`, `otc`, `kinds`).
//! What was entered by hand, always with its source, is in `entries/` (`hand`).
//!
//! Held whole in memory: the raw bars (about 48 bytes a row, 30 million rows). All else refers to them by row number.
pub mod actions;
pub mod adjust;
pub mod alpaca;
pub mod build;
pub mod check;
pub mod columns;
pub mod demo;
pub mod download;
pub mod evidence;
pub mod files;
pub mod fold;
pub mod hand;
pub mod kinds;
pub mod listings;
pub mod loose;
pub mod match_actions;
pub mod nightly;
pub mod otc;
pub mod record;
pub mod store;
pub mod tickers;
pub mod securities;
pub mod write;

pub type Res<T> = Result<T, String>;
/// A ticker as printed on that day, or the name TICKER@YEAR under which an as-of stretch is filed.
pub type Ticker = std::sync::Arc<str>;
/// The id of a company's listing: TICKER, or TICKER@YEAR when the ticker had several owners.
pub type Sid = std::sync::Arc<str>;

/// The ticker of a listing's id.
pub fn base(sid: &str) -> &str {
    sid.split('@').next().unwrap_or(sid)
}
