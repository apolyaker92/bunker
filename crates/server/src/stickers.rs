//! Stickers: small pictures with a name, for everyone.

use crate::media::sniff;
use crate::media::store;
use crate::media::too_fast;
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

pub const MAX_STICKER_BYTES: usize = 512 * 1024;

pub const STICKER_BODY_LIMIT: usize = MAX_STICKER_BYTES + 4096;

const MAX_STICKERS_PER_PERSON: i64 = 40;

fn sticker_json(row: &sqlx::sqlite::SqliteRow) -> Value {
    json!({
        "id": row.get::<i64, _>("id"),
        "name": row.get::<String, _>("name"),
        "mediaId": row.get::<String, _>("media_id"),
        "createdBy": row.get::<i64, _>("created_by"),
    })
}

const STICKER_SELECT: &str = "SELECT id, name, media_id, created_by FROM stickers";

pub async fn list_stickers(State(state): State<Arc<AppState>>, _user: AuthUser) -> ApiResult<Value> {
    let chat = chat(&state);
    let rows = sqlx::query(&format!("{STICKER_SELECT} WHERE deleted_at IS NULL ORDER BY id"))
        .fetch_all(&chat.db)
        .await
        .map_err(internal)?;
    let stickers: Vec<_> = rows.iter().map(sticker_json).collect();
    Ok(Json(json!({ "stickers": stickers })))
}

#[derive(Deserialize)]
pub struct StickerQuery {
    name: String,
}

pub async fn create_sticker(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Query(query): Query<StickerQuery>,
    body: Bytes,
) -> ApiResult<Value> {
    crate::moderation::ensure_active(&user)?;
    let chat = chat(&state);
    let name = query.name.trim();
    if name.is_empty() || name.chars().count() > 32 || name.chars().any(char::is_control) {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "A sticker name is 1 to 32 characters.",
        ));
    }
    if body.len() > MAX_STICKER_BYTES {
        return Err(ApiError(
            StatusCode::PAYLOAD_TOO_LARGE,
            "That sticker is too big. 512 KB at most.",
        ));
    }
    let Some(mime) = sniff(&body) else {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "Use a PNG, JPEG, WebP or GIF picture.",
        ));
    };
    if !chat.allow(&format!("sticker:{}", user.id), 10, Duration::from_secs(60)) {
        return Err(too_fast());
    }
    crate::media::ensure_few_pictures(chat, user.id)?;
    let mine = sqlx::query("SELECT COUNT(*) AS n FROM stickers WHERE created_by = ? AND deleted_at IS NULL")
        .bind(user.id)
        .fetch_one(&chat.db)
        .await
        .map_err(internal)?
        .get::<i64, _>("n");
    if mine >= MAX_STICKERS_PER_PERSON && user.role != "admin" {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "You have made as many stickers as you can. Delete one first.",
        ));
    }
    let media_id = store(&chat.db, "sticker", mime, &body, user.id).await?;
    let done = sqlx::query("INSERT INTO stickers (name, media_id, created_by, created_at) VALUES (?, ?, ?, ?)")
        .bind(name)
        .bind(&media_id)
        .bind(user.id)
        .bind(now_ms())
        .execute(&chat.db)
        .await
        .map_err(internal)?;
    let row = sqlx::query(&format!("{STICKER_SELECT} WHERE id = ?"))
        .bind(done.last_insert_rowid())
        .fetch_one(&chat.db)
        .await
        .map_err(internal)?;
    let sticker = sticker_json(&row);
    chat.hub.publish(json!({ "type": "sticker", "sticker": sticker }));
    Ok(Json(sticker))
}

pub async fn delete_sticker(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(id): Path<i64>,
) -> ApiResult<Value> {
    let chat = chat(&state);
    let found = sqlx::query("SELECT created_by FROM stickers WHERE id = ? AND deleted_at IS NULL")
        .bind(id)
        .fetch_optional(&chat.db)
        .await
        .map_err(internal)?
        .ok_or(ApiError(StatusCode::NOT_FOUND, "No such sticker."))?;
    if found.get::<i64, _>("created_by") != user.id && user.role != "admin" {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "Only the person who made it, or an admin, can delete a sticker.",
        ));
    }
    sqlx::query("UPDATE stickers SET deleted_at = ? WHERE id = ?")
        .bind(now_ms())
        .bind(id)
        .execute(&chat.db)
        .await
        .map_err(internal)?;
    chat.hub.publish(json!({ "type": "sticker_delete", "id": id }));
    Ok(Json(json!({ "ok": true })))
}
