//! Emoji people made: a small picture with a name, for everyone on the server to use in messages and reactions.

use crate::{
    AppState,
    accounts::AuthUser,
    chat::chat,
    db::now_ms,
    error::{ApiError, ApiResult, internal},
};
use axum::{
    Json,
    body::Bytes,
    extract::{Path, Query, State},
    http::StatusCode,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;
use std::{sync::Arc, time::Duration};

pub const MAX_BYTES: usize = 256 * 1024;
const MAX_PER_PERSON: i64 = 100;

fn emoji_json(row: &sqlx::sqlite::SqliteRow) -> Value {
    json!({
        "id": row.get::<i64, _>("id"),
        "name": row.get::<String, _>("name"),
        "mediaId": row.get::<String, _>("media_id"),
        "createdBy": row.get::<i64, _>("created_by"),
    })
}

pub async fn list(State(state): State<Arc<AppState>>, _user: AuthUser) -> ApiResult<Value> {
    let rows = sqlx::query("SELECT id, name, media_id, created_by FROM emojis WHERE deleted_at IS NULL ORDER BY name")
        .fetch_all(&chat(&state).db)
        .await
        .map_err(internal)?;
    Ok(Json(
        json!({ "emojis": rows.iter().map(emoji_json).collect::<Vec<_>>() }),
    ))
}

#[derive(Deserialize)]
pub struct NewEmoji {
    name: String,
}

pub async fn create(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Query(query): Query<NewEmoji>,
    body: Bytes,
) -> ApiResult<Value> {
    crate::moderation::ensure_active(&user)?;
    let chat = chat(&state);
    let bad = |why| Err(ApiError(StatusCode::BAD_REQUEST, why));
    let name = query.name.trim().to_ascii_lowercase();
    if !(2..=32).contains(&name.len()) || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        return bad("An emoji's name is 2 to 32 letters, digits and underscores.");
    }
    if body.len() > MAX_BYTES {
        return Err(ApiError(
            StatusCode::PAYLOAD_TOO_LARGE,
            "That emoji is too big. 256 KB at most.",
        ));
    }
    let Some(mime) = crate::media::sniff(&body) else {
        return bad("Use a PNG, JPEG, WebP or GIF picture.");
    };
    if !chat.allow(&format!("emoji:{}", user.id), 20, Duration::from_secs(60)) {
        return Err(ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            "Slow down. Try again in a minute.",
        ));
    }
    crate::media::ensure_few_pictures(chat, user.id)?;
    let mine: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM emojis WHERE created_by = ? AND deleted_at IS NULL")
        .bind(user.id)
        .fetch_one(&chat.db)
        .await
        .map_err(internal)?;
    if mine >= MAX_PER_PERSON && user.role != "admin" {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "You have made as many emoji as you can. Delete one first.",
        ));
    }
    let taken = || ApiError(StatusCode::CONFLICT, "There already is an emoji with that name.");
    let known: Option<i64> = sqlx::query_scalar("SELECT id FROM emojis WHERE name = ? AND deleted_at IS NULL")
        .bind(&name)
        .fetch_optional(&chat.db)
        .await
        .map_err(internal)?;
    if known.is_some() {
        return Err(taken());
    }
    let media_id = crate::media::store(&chat.db, "sticker", mime, &body, user.id).await?;
    let row = sqlx::query("INSERT INTO emojis (name, media_id, created_by, created_at) VALUES (?, ?, ?, ?) RETURNING id, name, media_id, created_by")
        .bind(&name)
        .bind(&media_id)
        .bind(user.id)
        .bind(now_ms())
        .fetch_one(&chat.db)
        .await;
    let row = match row {
        Ok(row) => row,
        Err(error) => {
            // Someone else took the name just now, or it failed: the picture has no use either way
            let _ = sqlx::query("DELETE FROM media WHERE id = ?")
                .bind(&media_id)
                .execute(&chat.db)
                .await;
            return Err(if error.as_database_error().is_some_and(|e| e.is_unique_violation()) {
                taken()
            } else {
                internal(error)
            });
        }
    };
    let emoji = emoji_json(&row);
    chat.hub.publish(json!({ "type": "emoji", "emoji": emoji }));
    Ok(Json(emoji))
}

pub async fn remove(State(state): State<Arc<AppState>>, user: AuthUser, Path(id): Path<i64>) -> ApiResult<Value> {
    let chat = chat(&state);
    let maker: i64 = sqlx::query_scalar("SELECT created_by FROM emojis WHERE id = ? AND deleted_at IS NULL")
        .bind(id)
        .fetch_optional(&chat.db)
        .await
        .map_err(internal)?
        .ok_or(ApiError(StatusCode::NOT_FOUND, "No such emoji."))?;
    if maker != user.id && user.role != "admin" {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "Only the person who made it, or an admin, can delete an emoji.",
        ));
    }
    sqlx::query("UPDATE emojis SET deleted_at = ? WHERE id = ?")
        .bind(now_ms())
        .bind(id)
        .execute(&chat.db)
        .await
        .map_err(internal)?;
    chat.hub.publish(json!({ "type": "emoji_delete", "id": id }));
    Ok(Json(json!({ "ok": true })))
}
