//! What a request is answered with when it fails.

use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::json;

#[derive(Debug)]
pub struct ApiError(pub StatusCode, pub &'static str);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "error": self.1 }))).into_response()
    }
}

pub type ApiResult<T> = Result<Json<T>, ApiError>;

pub(crate) fn internal(error: sqlx::Error) -> ApiError {
    eprintln!("database error: {error}");
    ApiError(
        StatusCode::INTERNAL_SERVER_ERROR,
        "The server had a database problem. Try again in a moment.",
    )
}
