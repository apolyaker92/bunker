//! Profile pictures, kept in the database.

use crate::chat::Chat;
use crate::chat::chat;
use crate::error::ApiError;
use crate::error::ApiResult;
use crate::error::internal;
use crate::{AppState, accounts::AuthUser, db::now_ms};
use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use serde_json::json;
use sqlx::Row;
use std::{sync::Arc, time::Duration};

const MAX_AVATAR_BYTES: usize = 200 * 1024;

pub const AVATAR_BODY_LIMIT: usize = MAX_AVATAR_BYTES + 1024;

/// The picture's type from its first bytes, so a wrong label cannot pass.
fn image_type(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]) {
        Some("image/png")
    } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        Some("image/jpeg")
    } else if bytes.len() > 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

pub async fn set_avatar(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    body: axum::body::Bytes,
) -> ApiResult<serde_json::Value> {
    let chat = chat(&state);
    if body.len() > MAX_AVATAR_BYTES {
        return Err(ApiError(
            StatusCode::PAYLOAD_TOO_LARGE,
            "That picture is too big. 200 KB at most.",
        ));
    }
    if image_type(&body).is_none() {
        return Err(ApiError(StatusCode::BAD_REQUEST, "Use a PNG, JPEG or WebP picture."));
    }
    if !chat.allow(&format!("avatar:{}", user.id), 6, Duration::from_secs(60)) {
        return Err(ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            "Slow down. Try again in a minute.",
        ));
    }
    store_avatar(chat, user.id, Some(&body)).await
}

pub async fn delete_avatar(State(state): State<Arc<AppState>>, user: AuthUser) -> ApiResult<serde_json::Value> {
    store_avatar(chat(&state), user.id, None).await
}

async fn store_avatar(chat: &Chat, user_id: i64, bytes: Option<&[u8]>) -> ApiResult<serde_json::Value> {
    let at = bytes.map(|_| now_ms());
    sqlx::query("UPDATE users SET avatar = ?, avatar_at = ? WHERE id = ?")
        .bind(bytes)
        .bind(at)
        .bind(user_id)
        .execute(&chat.db)
        .await
        .map_err(internal)?;
    chat.hub.publish(json!({
        "type": "profile", "userId": user_id, "avatarAt": at,
    }));
    Ok(Json(json!({ "avatarAt": at })))
}

pub async fn get_avatar(
    State(state): State<Arc<AppState>>,
    _user: AuthUser,
    Path(user_id): Path<i64>,
) -> Result<axum::response::Response, ApiError> {
    use axum::{http::header, response::IntoResponse};
    let chat = chat(&state);
    let row = sqlx::query("SELECT avatar FROM users WHERE id = ?")
        .bind(user_id)
        .fetch_optional(&chat.db)
        .await
        .map_err(internal)?;
    let bytes = row
        .and_then(|row| row.get::<Option<Vec<u8>>, _>("avatar"))
        .ok_or(ApiError(StatusCode::NOT_FOUND, "No picture."))?;
    let kind = image_type(&bytes).unwrap_or("application/octet-stream");
    Ok((
        [
            (header::CONTENT_TYPE, kind),
            (header::CACHE_CONTROL, "private, max-age=86400"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        bytes,
    )
        .into_response())
}
