//! Which address gives what, and the files of the app.
use crate::http::Fail;
use crate::trades::{self, Backtests};
use crate::candles::Charts;
use crate::{chart, live, reports};
use axum::http::{header, HeaderValue, Uri};
use axum::routing::{get, post};
use axum::Router;
use std::path::Path;
use std::sync::Arc;
use tower_http::compression::CompressionLayer;
use tower_http::services::{ServeDir, ServeFile};
use tower_http::set_header::SetResponseHeaderLayer;

pub struct Lab {
    pub charts: Charts,
    pub backtests: Backtests,
    pub reports: reports::Reports,
    /// Whose books the page Live shows.
    pub trader: Option<live::Trader>,
}

async fn unknown(uri: Uri) -> Fail {
    Fail::Missing(format!("No such endpoint: {}.", uri.path()))
}

/// `web`: the folder of the built app. Any other address opens the app, which finds its page itself.
pub fn router(lab: Lab, web: &Path) -> Router {
    let api = Router::new()
        .route("/sources", get(trades::sources))
        .route("/explore", get(trades::explore))
        .route("/strategies", get(reports::strategies))
        .route("/reports", get(reports::list))
        .route("/reports/{*path}", get(reports::file))
        .route("/candles", get(chart::candles))
        .route("/symbols", get(chart::symbols))
        .route("/live", get(live::live))
        .route("/command", post(live::command))
        .fallback(unknown)
        .with_state(Arc::new(lab));
    let fresh = SetResponseHeaderLayer::if_not_present(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    Router::new()
        .nest("/api", api)
        .fallback_service(ServeDir::new(web).fallback(ServeFile::new(web.join("index.html"))))
        .layer(fresh)
        .layer(CompressionLayer::new())
}
