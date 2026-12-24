//! The list of people and channels, and making channels.

use crate::chat::chat;
use crate::error::ApiError;
use crate::error::ApiResult;
use crate::error::internal;
use crate::{AppState, accounts::AuthUser, db::now_ms};
use axum::{Json, extract::State, http::StatusCode};
use serde::Deserialize;
use serde_json::json;
use sqlx::Row;
use std::sync::Arc;

pub async fn users(State(state): State<Arc<AppState>>, user: AuthUser) -> ApiResult<serde_json::Value> {
    let chat = chat(&state);
    let rows = sqlx::query(
        "SELECT id, username, display_name, role, avatar_at, disabled_at, timeout_until, owner FROM users ORDER BY display_name COLLATE NOCASE",
    )
    .fetch_all(&chat.db)
    .await
    .map_err(internal)?;
    let online = chat.hub.online_ids();
    let users: Vec<_> = rows
        .iter()
        .map(|row| {
            let id = row.get::<i64, _>("id");
            json!({
                "id": id,
                "username": row.get::<String, _>("username"),
                "displayName": row.get::<String, _>("display_name"),
                "role": row.get::<String, _>("role"),
                "avatarAt": row.get::<Option<i64>, _>("avatar_at"),
                "disabled": row.get::<Option<i64>, _>("disabled_at").is_some(),
                "online": online.contains(&id),
                "status": chat.hub.status_of(id),
                "owner": row.get::<i64, _>("owner") != 0,
                "timeoutUntil": (user.role == "admin")
                    .then(|| row.get::<Option<i64>, _>("timeout_until"))
                    .flatten()
                    .filter(|until| *until > crate::db::now_ms()),
            })
        })
        .collect();
    Ok(Json(json!({ "users": users })))
}

pub async fn channels(State(state): State<Arc<AppState>>, user: AuthUser) -> ApiResult<serde_json::Value> {
    let chat = chat(&state);
    let rows = sqlx::query(
        "SELECT c.id, COALESCE(c.server_channel_name, c.name) AS name, c.server_id, c.topic, c.kind, c.private, c.readonly, c.dm, c.pins, \
           (SELECT cm.user_id FROM channel_members cm \
              WHERE cm.channel_id = c.id AND cm.user_id != ?1 LIMIT 1) AS peer_id, \
           (SELECT COUNT(*) FROM (SELECT 1 FROM messages m WHERE m.channel_id = c.id \
              AND m.deleted_at IS NULL AND m.user_id != ?1 \
              AND m.id > COALESCE((SELECT last_read_id FROM read_state r \
                                   WHERE r.user_id = ?1 AND r.channel_id = c.id), 0) LIMIT 1000)) AS unread, \
           COALESCE((SELECT MAX(id) FROM messages m \
                     WHERE m.channel_id = c.id AND m.deleted_at IS NULL), 0) AS last_id \
         FROM channels c \
         WHERE ((c.private = 0 AND c.dm = 0) OR EXISTS (SELECT 1 FROM server_members sm WHERE sm.server_id = c.server_id AND sm.user_id = ?1) \
            OR EXISTS (SELECT 1 FROM channel_members m WHERE m.channel_id = c.id AND m.user_id = ?1) \
            OR (c.dm = 0 AND ?2 = 1)) \
         AND (c.server_id IS NULL OR EXISTS (SELECT 1 FROM server_members sm WHERE sm.server_id = c.server_id AND sm.user_id = ?1)) \
         ORDER BY c.id",
    )
    .bind(user.id)
    .bind(i64::from(user.role == "admin"))
    .fetch_all(&chat.db)
    .await
    .map_err(internal)?;
    let channels: Vec<_> = rows
        .iter()
        .map(|row| {
            json!({
                "id": row.get::<i64, _>("id"),
                "serverId": row.get::<Option<i64>, _>("server_id"),
                "name": row.get::<String, _>("name"),
                "topic": row.get::<String, _>("topic"),
                "kind": row.get::<String, _>("kind"),
                "private": row.get::<i64, _>("private") != 0,
                "readonly": row.get::<i64, _>("readonly") != 0,
                "dm": row.get::<i64, _>("dm") != 0,
                "pins": row.get::<i64, _>("pins") != 0,
                "peerId": row.get::<Option<i64>, _>("peer_id"),
                "unread": row.get::<i64, _>("unread"),
                "lastMessageId": row.get::<i64, _>("last_id"),
            })
        })
        .collect();
    Ok(Json(json!({ "channels": channels })))
}

#[derive(Deserialize)]
pub struct NewChannel {
    name: String,
    topic: Option<String>,
    kind: Option<String>,
}

pub(crate) fn valid_channel_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphanumeric())
        && name.len() <= 32
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// Names the server gives channels of its own: `dm-1-2` for a direct message and
/// `server-3-name` for a channel in a server. Channel names are unique, so a
/// top-level channel called one of these would block that DM or server channel.
pub(crate) fn reserved_channel_name(name: &str) -> bool {
    let number = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    if let Some(rest) = name.strip_prefix("dm-") {
        return rest.split_once('-').is_some_and(|(a, b)| number(a) && number(b));
    }
    if let Some(rest) = name.strip_prefix("server-") {
        return rest.split_once('-').is_some_and(|(id, _)| number(id));
    }
    false
}

pub async fn create_channel(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Json(request): Json<NewChannel>,
) -> ApiResult<serde_json::Value> {
    let chat = chat(&state);
    if user.role != "admin" {
        return Err(ApiError(StatusCode::FORBIDDEN, "Only an admin can create channels."));
    }
    if !valid_channel_name(&request.name) {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "Channel names use lowercase letters, digits and dashes (up to 32).",
        ));
    }
    if reserved_channel_name(&request.name) {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "That name is kept for direct messages and servers. Choose another.",
        ));
    }
    let kind = request.kind.as_deref().unwrap_or("text");
    if !matches!(kind, "text" | "voice") {
        return Err(ApiError(StatusCode::BAD_REQUEST, "A channel is text or voice."));
    }
    let topic = request.topic.unwrap_or_default();
    if topic.chars().count() > 120 || topic.chars().any(char::is_control) {
        return Err(ApiError(StatusCode::BAD_REQUEST, "The topic is too long."));
    }
    let result = sqlx::query("INSERT INTO channels (name, topic, kind, created_at) VALUES (?, ?, ?, ?)")
        .bind(&request.name)
        .bind(&topic)
        .bind(kind)
        .bind(now_ms())
        .execute(&chat.db)
        .await;
    let id = match result {
        Ok(done) => done.last_insert_rowid(),
        Err(sqlx::Error::Database(error)) if error.is_unique_violation() => {
            return Err(ApiError(StatusCode::CONFLICT, "That channel already exists."));
        }
        Err(error) => return Err(internal(error)),
    };
    let channel = json!({
        "id": id, "name": request.name, "topic": topic, "kind": kind, "unread": 0, "lastMessageId": 0,
    });
    chat.hub.publish(json!({ "type": "channel", "channel": channel }));
    crate::moderation::audit(chat, user.id, "channel_create", None, &request.name).await;
    Ok(Json(channel))
}
