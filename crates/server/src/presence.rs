//! Away and Do not disturb. The status lives only in memory (it is gone when the
//! person disconnects), and each app re-sends the one its owner last chose.

use std::{sync::Arc, time::Duration};

use axum::{Json, extract::State, http::StatusCode};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    accounts::AuthUser,
    chat::{ApiError, ApiResult, chat},
    AppState,
};

#[derive(Deserialize)]
pub struct StatusRequest {
    status: String,
}

/// `PUT /api/users/me/status`: online, away or dnd.
pub async fn set_status(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Json(request): Json<StatusRequest>,
) -> ApiResult<Value> {
    let chat = chat(&state);
    if !matches!(request.status.as_str(), "online" | "away" | "dnd") {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "A status is online, away or dnd.",
        ));
    }
    if !chat.allow(&format!("status:{}", user.session), 30, Duration::from_secs(60)) {
        return Err(ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            "Slow down. Try again in a minute.",
        ));
    }
    chat.hub.set_status(user.id, &user.session, &request.status);
    Ok(Json(json!({ "ok": true })))
}
