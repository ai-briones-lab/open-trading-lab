//! `/api/candles` and `/api/symbols`.
use crate::candles::{Answer as Candles, Asked, Stock, Width, Window};
use crate::http::{Answer, Ask, Fail};
use crate::server::Lab;
use crate::times::Unix;
use axum::extract::State;
use axum::Json;
use serde::Deserialize;
use std::sync::Arc;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Which {
    symbol: String,
    /// A backtest: its own bars, where it names them.
    source: Option<String>,
    tf: Width,
    /// The first candles from here on; without it, the last ones before `until`.
    from: Option<i64>,
    until: Option<i64>,
    n: Option<usize>,
    ext: Option<u8>,
    /// Prices in the shares of this moment; without it, of now.
    asof: Option<i64>,
}

/// Only what can be a ticker becomes part of a path.
fn is_symbol(s: &str) -> bool {
    (1..=16).contains(&s.len()) && !s.contains("..") && s.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'.' || b == b'-')
}

pub async fn candles(State(lab): State<Arc<Lab>>, Ask(q): Ask<Which>) -> Answer<Candles> {
    let symbol = q.symbol.trim().to_uppercase();
    let bars = q.source.as_deref().and_then(|s| lab.backtests.bars(s));
    let ticker = match (symbol.split_once('@'), &bars) {
        (Some((t, year)), Some(_)) if year.len() == 4 && year.bytes().all(|b| b.is_ascii_digit()) => t,
        _ => symbol.as_str(),
    };
    if !is_symbol(ticker) {
        return Err(Fail::Asked(format!("{symbol:?} is no ticker")));
    }
    let window = match (q.from, q.until) {
        (Some(_), Some(_)) => return Err(Fail::Asked("either from or until".into())),
        (Some(t), None) => Window::From(Unix(t)),
        (None, t) => Window::Until(t.map_or(Unix(Unix::now().0 + 86_400), Unix)),
    };
    let n = q.n.unwrap_or(1000).clamp(1, 20_000);
    // reading files would hold up the other requests
    let read = move || {
        let asof = q.asof.map_or(Unix::now(), Unix);
        lab.charts.candles(&Asked { symbol: &symbol, bars: bars.as_deref(), width: q.tf, window, n, extended: q.ext.unwrap_or(0) != 0, asof })
    };
    tokio::task::spawn_blocking(read).await.map_err(|e| Fail::Broken(e.to_string()))?.map(Json).map_err(Fail::Broken)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Typed {
    q: String,
}

pub async fn symbols(State(lab): State<Arc<Lab>>, Ask(t): Ask<Typed>) -> Json<Vec<Stock>> {
    Json(lab.charts.search(&t.q, 20))
}

#[cfg(test)]
mod tests {
    use super::is_symbol;

    #[test]
    fn a_ticker_cannot_leave_the_folder() {
        assert!(is_symbol("BRK.B") && is_symbol("SPY"));
        for bad in ["", "..", "../x", "A/B", "spy", "A..B", "AVERYLONGTICKERNAME"] {
            assert!(!is_symbol(bad), "{bad}");
        }
    }
}
