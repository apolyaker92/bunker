//! Reactions: emoji, GIFs, stickers and custom emoji under a message.

use crate::{
    AppState,
    accounts::AuthUser,
    chat::chat,
    db::now_ms,
    error::{ApiError, ApiResult, internal},
};
use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Row, SqlitePool};
use std::{collections::HashMap, sync::Arc, time::Duration};

const MAX_REACTIONS_PER_MESSAGE: i64 = 20;

/// An emoji: a few symbol characters, nothing that is a letter, digit,
/// space or control character.
fn valid_emoji(emoji: &str) -> bool {
    let count = emoji.chars().count();
    (1..=8).contains(&count)
        && emoji.len() <= 32
        && emoji
            .chars()
            .all(|c| !c.is_ascii_alphanumeric() && !c.is_whitespace() && !c.is_control())
}

pub(crate) fn gif_reaction_id(emoji: &str) -> Option<&str> {
    media_reaction_id(emoji, "gif:")
}

/// `stk:<id>` reacts with a sticker, by its picture's media id, so the reaction
/// keeps showing if the sticker is deleted later.
fn sticker_reaction_id(emoji: &str) -> Option<&str> {
    media_reaction_id(emoji, "stk:")
}

fn custom_reaction_id(emoji: &str) -> Option<&str> {
    media_reaction_id(emoji, "emo:")
}

fn media_reaction_id<'a>(emoji: &'a str, prefix: &str) -> Option<&'a str> {
    let id = emoji.strip_prefix(prefix)?;
    (id.len() == 32 && id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))).then_some(id)
}

#[derive(Deserialize)]
pub struct ReactionRequest {
    emoji: String,
    on: bool,
}

pub async fn react(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(message_id): Path<i64>,
    Json(request): Json<ReactionRequest>,
) -> ApiResult<Value> {
    crate::moderation::ensure_active(&user)?;
    let chat = chat(&state);
    let gif = gif_reaction_id(&request.emoji);
    let sticker = sticker_reaction_id(&request.emoji);
    let custom = custom_reaction_id(&request.emoji);
    if gif.is_none() && sticker.is_none() && custom.is_none() && !valid_emoji(&request.emoji) {
        return Err(ApiError(StatusCode::BAD_REQUEST, "That is not an emoji."));
    }
    if !chat.allow(&format!("react:{}", user.id), 30, Duration::from_secs(10)) {
        return Err(ApiError(StatusCode::TOO_MANY_REQUESTS, "You are reacting too fast."));
    }
    let message = sqlx::query("SELECT channel_id FROM messages WHERE id = ? AND deleted_at IS NULL")
        .bind(message_id)
        .fetch_optional(&chat.db)
        .await
        .map_err(internal)?
        .ok_or(ApiError(StatusCode::NOT_FOUND, "No such message."))?;
    let channel_id = message.get::<i64, _>("channel_id");
    let channel = crate::access::ensure_read(chat, &user, channel_id).await?;
    crate::pins::ensure_may_touch(&channel, &user)?;

    if let (Some(media_id), true) = (gif, request.on) {
        let gif = sqlx::query("SELECT 1 FROM media WHERE id = ? AND kind = 'attachment' AND mime = 'image/gif'")
            .bind(media_id)
            .fetch_optional(&chat.db)
            .await
            .map_err(internal)?;
        if gif.is_none() || !crate::access::may_open(chat, &user, media_id).await? {
            return Err(ApiError(StatusCode::BAD_REQUEST, "No such GIF."));
        }
    }
    // A sticker reaction needs a sticker that is still in the picker. Taking it
    // back never checks, so it can always be removed.
    if let (Some(media_id), true) = (sticker, request.on) {
        sqlx::query("SELECT 1 FROM stickers WHERE media_id = ? AND deleted_at IS NULL")
            .bind(media_id)
            .fetch_optional(&chat.db)
            .await
            .map_err(internal)?
            .ok_or(ApiError(StatusCode::BAD_REQUEST, "No such sticker."))?;
    }
    if let (Some(media_id), true) = (custom, request.on) {
        sqlx::query("SELECT 1 FROM emojis WHERE media_id = ? AND deleted_at IS NULL")
            .bind(media_id)
            .fetch_optional(&chat.db)
            .await
            .map_err(internal)?
            .ok_or(ApiError(StatusCode::BAD_REQUEST, "No such emoji."))?;
    }

    let changed = if request.on {
        let kinds = sqlx::query("SELECT COUNT(DISTINCT emoji) AS n FROM reactions WHERE message_id = ? AND emoji != ?")
            .bind(message_id)
            .bind(&request.emoji)
            .fetch_one(&chat.db)
            .await
            .map_err(internal)?
            .get::<i64, _>("n");
        if kinds >= MAX_REACTIONS_PER_MESSAGE {
            return Err(ApiError(
                StatusCode::BAD_REQUEST,
                "That message has as many different reactions as it can hold.",
            ));
        }
        sqlx::query(
            "INSERT OR IGNORE INTO reactions (message_id, user_id, emoji, created_at) \
             VALUES (?, ?, ?, ?)",
        )
        .bind(message_id)
        .bind(user.id)
        .bind(&request.emoji)
        .bind(now_ms())
        .execute(&chat.db)
        .await
        .map_err(internal)?
        .rows_affected()
            > 0
    } else {
        sqlx::query("DELETE FROM reactions WHERE message_id = ? AND user_id = ? AND emoji = ?")
            .bind(message_id)
            .bind(user.id)
            .bind(&request.emoji)
            .execute(&chat.db)
            .await
            .map_err(internal)?
            .rows_affected()
            > 0
    };
    if changed {
        crate::access::publish(
            chat,
            channel_id,
            json!({
                "type": "reaction",
                "messageId": message_id,
                "channelId": channel_id,
                "userId": user.id,
                "emoji": request.emoji,
                "on": request.on,
            }),
        )
        .await;
    }
    Ok(Json(json!({ "ok": true })))
}

pub async fn attach_reactions(db: &SqlitePool, messages: &mut [Value]) -> Result<(), ApiError> {
    let ids: Vec<i64> = messages.iter().filter_map(|m| m["id"].as_i64()).collect();
    if ids.is_empty() {
        return Ok(());
    }
    let marks = vec!["?"; ids.len()].join(",");
    let sql = format!(
        "SELECT message_id, emoji, user_id FROM reactions WHERE message_id IN ({marks}) \
         ORDER BY created_at, rowid"
    );
    let mut query = sqlx::query(&sql);
    for id in &ids {
        query = query.bind(id);
    }
    let rows = query.fetch_all(db).await.map_err(internal)?;

    let mut grouped: HashMap<i64, Vec<(String, Vec<i64>)>> = HashMap::new();
    for row in rows {
        let list = grouped.entry(row.get("message_id")).or_default();
        let emoji: String = row.get("emoji");
        let user: i64 = row.get("user_id");
        match list.iter_mut().find(|(known, _)| *known == emoji) {
            Some((_, users)) => users.push(user),
            None => list.push((emoji, vec![user])),
        }
    }
    for message in messages {
        let Some(id) = message["id"].as_i64() else {
            continue;
        };
        let reactions: Vec<Value> = grouped
            .remove(&id)
            .unwrap_or_default()
            .into_iter()
            .map(|(emoji, users)| json!({ "emoji": emoji, "userIds": users }))
            .collect();
        message["reactions"] = Value::Array(reactions);
    }
    Ok(())
}
