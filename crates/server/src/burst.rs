//! A circuit breaker for uploads. If too much data is uploaded in a short time
//! (10 GB in an hour by default), every upload stops until an admin has looked
//! at the upload history and switched uploads back on.
//!
//! Admins' own uploads and files an admin approved do not count toward the
//! total; they are still in the history.

use std::sync::Arc;

use axum::{
    Json,
    extract::{Query, State},
    http::StatusCode,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;

use crate::{
    accounts::AuthUser,
    chat::{ApiError, ApiResult, Chat, chat, internal},
    db::now_ms,
    AppState,
};

pub const LOG_KEEP_MS: i64 = 90 * 24 * 60 * 60 * 1000;

fn require_admin(user: &AuthUser) -> Result<(), ApiError> {
    if user.role == "admin" {
        Ok(())
    } else {
        Err(ApiError(
            StatusCode::FORBIDDEN,
            "Only an admin can do that.",
        ))
    }
}

pub fn paused_error() -> ApiError {
    ApiError(
        StatusCode::LOCKED,
        "Uploads are paused until an admin reviews the recent uploads.",
    )
}

async fn is_paused(chat: &Chat) -> Result<bool, ApiError> {
    Ok(sqlx::query("SELECT paused FROM upload_state WHERE id = 1")
        .fetch_one(&chat.db)
        .await
        .map_err(internal)?
        .get::<i64, _>("paused")
        != 0)
}

/// Refuses the upload when uploads are paused.
pub async fn ensure_open(chat: &Chat) -> Result<(), ApiError> {
    if is_paused(chat).await? {
        Err(paused_error())
    } else {
        Ok(())
    }
}

/// How much counted data was uploaded in the current window: the last
/// `burst_window_ms`, but never before the moment uploads were last resumed.
pub async fn recent_counted(chat: &Chat) -> Result<u64, ApiError> {
    let resumed: i64 =
        sqlx::query("SELECT COALESCE(resumed_at, 0) AS at FROM upload_state WHERE id = 1")
            .fetch_one(&chat.db)
            .await
            .map_err(internal)?
            .get("at");
    let since = (now_ms() - chat.settings().burst_window_ms).max(resumed);
    let total: i64 = sqlx::query(
        "SELECT COALESCE(SUM(size), 0) AS total FROM upload_log WHERE counted = 1 AND created_at > ?",
    )
    .bind(since)
    .fetch_one(&chat.db)
    .await
    .map_err(internal)?
    .get("total");
    Ok(total.max(0) as u64)
}

/// Stops all uploads and tells everyone (admins act on it).
pub async fn trip(chat: &Chat, reason: &str) {
    let changed = sqlx::query(
        "UPDATE upload_state SET paused = 1, reason = ?, paused_at = ? WHERE id = 1 AND paused = 0",
    )
    .bind(reason)
    .bind(now_ms())
    .execute(&chat.db)
    .await
    .map(|done| done.rows_affected() > 0)
    .unwrap_or(false);
    if changed {
        chat.hub
            .publish(json!({ "type": "uploads_state", "paused": true }));
    }
}

/// Adds an upload to the history, and trips the breaker if it tipped the total over.
pub async fn record_upload(
    chat: &Chat,
    user: &AuthUser,
    name: &str,
    size: u64,
    counted: bool,
    approved: bool,
    baseline: u64,
) {
    let _ = sqlx::query(
        "INSERT INTO upload_log (user_id, name, size, counted, approved, by_admin, created_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(user.id)
    .bind(name)
    .bind(size as i64)
    .bind(counted)
    .bind(approved)
    .bind(user.role == "admin")
    .bind(now_ms())
    .execute(&chat.db)
    .await;
    if counted && chat.settings().burst_bytes > 0 && baseline + size >= chat.settings().burst_bytes {
        trip(chat, &burst_reason(chat)).await;
    }
}

pub fn burst_reason(chat: &Chat) -> String {
    const GB: u64 = 1024 * 1024 * 1024;
    let amount = if chat.settings().burst_bytes >= GB {
        format!("{} GB", chat.settings().burst_bytes / GB)
    } else {
        format!("{} MB", chat.settings().burst_bytes / (1024 * 1024))
    };
    format!(
        "{amount} or more was uploaded in {} minutes.",
        chat.settings().burst_window_ms / 60_000
    )
}

/// `GET /api/uploads/state`: whether uploads are on. Everyone may ask; admins also
/// get the reason and the running total.
pub async fn get_state(State(state): State<Arc<AppState>>, user: AuthUser) -> ApiResult<Value> {
    let chat = chat(&state);
    let row = sqlx::query("SELECT paused, reason, paused_at FROM upload_state WHERE id = 1")
        .fetch_one(&chat.db)
        .await
        .map_err(internal)?;
    let paused = row.get::<i64, _>("paused") != 0;
    if user.role != "admin" {
        return Ok(Json(json!({ "paused": paused })));
    }
    Ok(Json(json!({
        "paused": paused,
        "reason": row.get::<Option<String>, _>("reason"),
        "pausedAt": row.get::<Option<i64>, _>("paused_at"),
        "windowBytes": recent_counted(chat).await?,
        "limitBytes": chat.settings().burst_bytes,
        "windowMinutes": chat.settings().burst_window_ms / 60_000,
    })))
}

#[derive(Deserialize)]
pub struct HistoryQuery {
    limit: Option<i64>,
}

/// `GET /api/uploads/history`: recent uploads and who sent how much lately (admins).
pub async fn history(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Query(query): Query<HistoryQuery>,
) -> ApiResult<Value> {
    require_admin(&user)?;
    let chat = chat(&state);
    let rows = sqlx::query(
        "SELECT l.id, l.user_id, u.display_name, u.username, l.name, l.size, l.counted, \
         l.approved, l.by_admin, l.created_at \
         FROM upload_log l JOIN users u ON u.id = l.user_id ORDER BY l.id DESC LIMIT ?",
    )
    .bind(query.limit.unwrap_or(100).clamp(1, 500))
    .fetch_all(&chat.db)
    .await
    .map_err(internal)?;
    let uploads: Vec<_> = rows
        .iter()
        .map(|row| {
            json!({
                "id": row.get::<i64, _>("id"),
                "userId": row.get::<i64, _>("user_id"),
                "by": row.get::<String, _>("display_name"),
                "username": row.get::<String, _>("username"),
                "name": row.get::<String, _>("name"),
                "size": row.get::<i64, _>("size"),
                "counted": row.get::<i64, _>("counted") != 0,
                "approved": row.get::<i64, _>("approved") != 0,
                "byAdmin": row.get::<i64, _>("by_admin") != 0,
                "createdAt": row.get::<i64, _>("created_at"),
            })
        })
        .collect();
    // Who sent how much in the current window.
    let since = now_ms() - chat.settings().burst_window_ms;
    let totals = sqlx::query(
        "SELECT l.user_id, u.display_name, COUNT(*) AS files, SUM(l.size) AS bytes \
         FROM upload_log l JOIN users u ON u.id = l.user_id \
         WHERE l.created_at > ? GROUP BY l.user_id ORDER BY bytes DESC",
    )
    .bind(since)
    .fetch_all(&chat.db)
    .await
    .map_err(internal)?;
    let by_person: Vec<_> = totals
        .iter()
        .map(|row| {
            json!({
                "userId": row.get::<i64, _>("user_id"),
                "by": row.get::<String, _>("display_name"),
                "files": row.get::<i64, _>("files"),
                "bytes": row.get::<i64, _>("bytes"),
            })
        })
        .collect();
    Ok(Json(json!({ "uploads": uploads, "byPerson": by_person })))
}

/// `POST /api/uploads/resume`: an admin, having looked at the history, turns
/// uploads back on. What was counted before does not count again.
pub async fn resume(State(state): State<Arc<AppState>>, user: AuthUser) -> ApiResult<Value> {
    require_admin(&user)?;
    let chat = chat(&state);
    sqlx::query(
        "UPDATE upload_state SET paused = 0, reason = NULL, resumed_by = ?, resumed_at = ? WHERE id = 1",
    )
    .bind(user.id)
    .bind(now_ms())
    .execute(&chat.db)
    .await
    .map_err(internal)?;
    chat.hub
        .publish(json!({ "type": "uploads_state", "paused": false }));
    crate::moderation::audit(chat, user.id, "uploads_resume", None, "").await;
    Ok(Json(json!({ "ok": true })))
}

/// `POST /api/uploads/pause`: an admin stops uploads by hand.
pub async fn pause(State(state): State<Arc<AppState>>, user: AuthUser) -> ApiResult<Value> {
    require_admin(&user)?;
    let chat = chat(&state);
    trip(chat, "An admin paused uploads.").await;
    crate::moderation::audit(chat, user.id, "uploads_pause", None, "").await;
    Ok(Json(json!({ "ok": true })))
}
