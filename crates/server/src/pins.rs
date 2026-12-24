//! The permanent "pinned" channel. Pinning copies a message into it, so the pin
//! stays when the original is edited, deleted or old enough to be cleared.
//! Only admins can change anything in it.

use std::sync::Arc;

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use serde_json::{Value, json};
use sqlx::Row;

use crate::{
    access::ChannelInfo,
    accounts::AuthUser,
    chat::{ApiError, ApiResult, chat, internal},
    AppState,
};

/// Refuses anyone but an admin in the pinned channel.
pub fn ensure_may_touch(channel: &ChannelInfo, user: &AuthUser) -> Result<(), ApiError> {
    if channel.pins && user.role != "admin" {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "Only admins can change the pinned channel.",
        ));
    }
    Ok(())
}

/// `POST /api/messages/{id}/pin` (admin). Unpinning is deleting the copy.
pub async fn pin(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(message_id): Path<i64>,
) -> ApiResult<Value> {
    let chat = chat(&state);
    if user.role != "admin" {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "Only an admin can pin messages.",
        ));
    }
    let source = sqlx::query(
        "SELECT c.private, c.dm, c.pins, c.server_id FROM messages m \
         JOIN channels c ON c.id = m.channel_id WHERE m.id = ? AND m.deleted_at IS NULL",
    )
    .bind(message_id)
    .fetch_optional(&chat.db)
    .await
    .map_err(internal)?
    .ok_or(ApiError(StatusCode::NOT_FOUND, "No such message."))?;
    // Everyone reads the pinned channel, so only what everyone can read goes in.
    if source.get::<i64, _>("private") != 0
        || source.get::<i64, _>("dm") != 0
        || source.get::<Option<i64>, _>("server_id").is_some()
    {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "Everyone can read pinned messages, so private ones cannot be pinned.",
        ));
    }
    if source.get::<i64, _>("pins") != 0 {
        return Err(ApiError(StatusCode::BAD_REQUEST, "That is already pinned."));
    }
    let pins: i64 = sqlx::query_scalar("SELECT id FROM channels WHERE pins = 1")
        .fetch_one(&chat.db)
        .await
        .map_err(internal)?;
    let mut tx = chat.db.begin().await.map_err(internal)?;
    // The check is part of the insert, so two admins cannot pin it twice.
    let done = sqlx::query(
        "INSERT INTO messages (channel_id, user_id, content, created_at, sticker_id, \
           attachment_id, edited_at, pinned_from) \
         SELECT ?1, user_id, content, created_at, sticker_id, attachment_id, edited_at, id \
         FROM messages WHERE id = ?2 AND NOT EXISTS (SELECT 1 FROM messages \
           WHERE channel_id = ?1 AND pinned_from = ?2 AND deleted_at IS NULL)",
    )
    .bind(pins)
    .bind(message_id)
    .execute(&mut *tx)
    .await
    .map_err(internal)?;
    if done.rows_affected() == 0 {
        return Err(ApiError(StatusCode::CONFLICT, "That is already pinned."));
    }
    let copy = done.last_insert_rowid();
    // A poll is pinned as it stands.
    for sql in [
        "INSERT INTO polls (message_id, options, multiple) \
         SELECT ?1, options, multiple FROM polls WHERE message_id = ?2",
        "INSERT INTO poll_votes (message_id, choice, user_id) \
         SELECT ?1, choice, user_id FROM poll_votes WHERE message_id = ?2",
    ] {
        sqlx::query(sql)
            .bind(copy)
            .bind(message_id)
            .execute(&mut *tx)
            .await
            .map_err(internal)?;
    }
    tx.commit().await.map_err(internal)?;
    let message = crate::chat::load_message(&chat.db, copy).await?;
    crate::access::publish(chat, pins, json!({ "type": "message", "message": message })).await;
    crate::moderation::audit(chat, user.id, "message_pin", None, &message_id.to_string()).await;
    Ok(Json(message))
}
