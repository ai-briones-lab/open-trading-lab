//! What every answer has in common: errors as `{"detail": ...}`, and settings of a request that must be known ones.
use axum::extract::{FromRequestParts, Json, Path, Query};
use axum::http::{request::Parts, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::de::DeserializeOwned;

#[derive(Debug)]
pub enum Fail {
    /// The request asks for something that makes no sense.
    Asked(String),
    /// Nothing under this name.
    Missing(String),
    /// A file or a program error: the cause is logged and shown.
    Broken(String),
}

pub type Answer<T> = Result<Json<T>, Fail>;

impl IntoResponse for Fail {
    fn into_response(self) -> Response {
        let (code, detail) = match self {
            Fail::Asked(m) => (StatusCode::BAD_REQUEST, m),
            Fail::Missing(m) => (StatusCode::NOT_FOUND, m),
            Fail::Broken(m) => {
                eprintln!("error: {m}");
                (StatusCode::INTERNAL_SERVER_ERROR, m)
            }
        };
        (code, Json(serde_json::json!({ "detail": detail }))).into_response()
    }
}

/// The settings after `?`.
pub struct Ask<T>(pub T);

impl<T: DeserializeOwned, S: Send + Sync> FromRequestParts<S> for Ask<T> {
    type Rejection = Fail;
    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Fail> {
        let Query(t) = Query::from_request_parts(parts, state).await.map_err(|e| Fail::Asked(e.body_text()))?;
        Ok(Ask(t))
    }
}

/// The name in the address.
pub struct Name(pub String);

impl<S: Send + Sync> FromRequestParts<S> for Name {
    type Rejection = Fail;
    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Fail> {
        let Path(t) = Path::from_request_parts(parts, state).await.map_err(|e| Fail::Asked(e.body_text()))?;
        Ok(Name(t))
    }
}

/// Rounded for the screen, half to even on the exact value; what is no number becomes empty.
pub fn round(v: f64, digits: usize) -> Option<f64> {
    v.is_finite().then(|| format!("{v:.digits$}").parse().ok()).flatten()
}

#[cfg(test)]
mod tests {
    use super::round;

    #[test]
    fn rounds_the_exact_value_and_drops_what_is_no_number() {
        assert_eq!(round(2.675, 2), Some(2.67)); // 2.675 is stored a little below
        assert_eq!(round(0.125, 2), Some(0.12));
        assert_eq!(round(-1.005, 1), Some(-1.0));
        assert_eq!(round(f64::NAN, 2), None);
        assert_eq!(round(f64::INFINITY, 2), None);
    }
}
