//! Very large files need an admin's say-so. A file over the approval size
//! (5 GB by default) is not accepted until the sender has asked and an admin has
//! approved it. Admins can always upload.
//!
//! The flow: the sender's app asks (`POST /api/uploads/requests`); admins are told
//! over the live connection and see the request in the app; the first admin to
//! decide approves or denies it; the sender's app then uploads with the request's
//! id. An approval is for one upload, of about the size asked for, for a day.

use std::{sync::Arc, time::Duration};

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;

use crate::{
    accounts::AuthUser,
    chat::{ApiError, ApiResult, Chat, chat, internal},
    db::now_ms,
    media::clean_file_name,
    AppState,
};

/// How long an approval can be used after it is given.
const APPROVAL_VALID_MS: i64 = 24 * 60 * 60 * 1000;
/// A little extra is allowed over the size asked for (sizes are sometimes off by a few bytes).
const SLACK_BYTES: u64 = 1024 * 1024;
const MAX_PENDING_PER_PERSON: i64 = 3;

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

/// The biggest upload this person may make right now: no limit for admins or
/// when approval is off; otherwise the approval size, or a bit over the size an
/// admin approved if `approval` is a valid, unused approval of theirs.
pub async fn allowed_size(
    chat: &Chat,
    user: &AuthUser,
    approval: Option<i64>,
) -> Result<(u64, bool), ApiError> {
    if user.role == "admin" || chat.settings().approval_bytes == 0 {
        return Ok((u64::MAX, false));
    }
    if let Some(id) = approval {
        // Claimed, not just read: a second upload with the same approval id
        // gets only the ordinary limit (see `claim`).
        if let Some(approved) = claim(chat, id, user.id).await {
            return Ok((
                approved
                    .saturating_add(SLACK_BYTES)
                    .max(chat.settings().approval_bytes),
                true,
            ));
        }
    }
    Ok((chat.settings().approval_bytes, false))
}

/// Claims an approval for one upload, atomically: only the first caller
/// wins, so parallel uploads cannot all spend the same approval. Returns
/// the approved size when the claim landed. Pair with `release` when the
/// upload does not complete, so a failed try does not burn the approval.
pub async fn claim(chat: &Chat, id: i64, user_id: i64) -> Option<u64> {
    let row = sqlx::query(
        "UPDATE upload_requests SET status = 'used' \
         WHERE id = ? AND user_id = ? AND status = 'approved' AND decided_at > ? \
         RETURNING size",
    )
    .bind(id)
    .bind(user_id)
    .bind(now_ms() - APPROVAL_VALID_MS)
    .fetch_optional(&chat.db)
    .await
    .ok()?;
    row.map(|row| row.get::<i64, _>("size").max(0) as u64)
}

/// Gives a claimed approval back when its upload failed before storing.
pub async fn release(chat: &Chat, id: i64, user_id: i64) {
    let _ = sqlx::query(
        "UPDATE upload_requests SET status = 'approved' \
         WHERE id = ? AND user_id = ? AND status = 'used'",
    )
    .bind(id)
    .bind(user_id)
    .execute(&chat.db)
    .await;
}

#[derive(Deserialize)]
pub struct NewRequest {
    name: String,
    size: i64,
}

/// `POST /api/uploads/requests`: ask to upload a file over the approval size.
pub async fn request_upload(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Json(request): Json<NewRequest>,
) -> ApiResult<Value> {
    let chat = chat(&state);
    if user.role == "admin"
        || chat.settings().approval_bytes == 0
        || request.size.max(0) as u64 <= chat.settings().approval_bytes
    {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "That file does not need approval.",
        ));
    }
    if !chat.allow(
        &format!("uploadreq:{}", user.id),
        6,
        Duration::from_secs(3600),
    ) {
        return Err(ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            "You have asked too many times. Try again later.",
        ));
    }
    let pending = sqlx::query(
        "SELECT COUNT(*) AS n FROM upload_requests WHERE user_id = ? AND status = 'pending'",
    )
    .bind(user.id)
    .fetch_one(&chat.db)
    .await
    .map_err(internal)?
    .get::<i64, _>("n");
    if pending >= MAX_PENDING_PER_PERSON {
        return Err(ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            "You already have requests waiting for an admin.",
        ));
    }
    let name = clean_file_name(Some(&request.name));
    let done = sqlx::query(
        "INSERT INTO upload_requests (user_id, name, size, created_at) VALUES (?, ?, ?, ?)",
    )
    .bind(user.id)
    .bind(&name)
    .bind(request.size)
    .bind(now_ms())
    .execute(&chat.db)
    .await
    .map_err(internal)?;
    let id = done.last_insert_rowid();
    // Only the id goes out on the live connection; admins fetch the details.
    chat.hub
        .publish(json!({ "type": "upload_request", "id": id }));
    Ok(Json(json!({ "id": id, "status": "pending" })))
}

fn request_json(row: &sqlx::sqlite::SqliteRow) -> Value {
    json!({
        "id": row.get::<i64, _>("id"),
        "userId": row.get::<i64, _>("user_id"),
        "by": row.get::<String, _>("display_name"),
        "name": row.get::<String, _>("name"),
        "size": row.get::<i64, _>("size"),
        "status": row.get::<String, _>("status"),
        "createdAt": row.get::<i64, _>("created_at"),
    })
}

const REQUEST_SELECT: &str = "SELECT r.id, r.user_id, r.name, r.size, r.status, r.created_at, \
     u.display_name FROM upload_requests r JOIN users u ON u.id = r.user_id";

/// `GET /api/uploads/requests`: what is waiting for a decision (admins only).
pub async fn list_requests(State(state): State<Arc<AppState>>, user: AuthUser) -> ApiResult<Value> {
    require_admin(&user)?;
    let chat = chat(&state);
    let rows = sqlx::query(&format!(
        "{REQUEST_SELECT} WHERE r.status = 'pending' ORDER BY r.id"
    ))
    .fetch_all(&chat.db)
    .await
    .map_err(internal)?;
    let requests: Vec<_> = rows.iter().map(request_json).collect();
    Ok(Json(json!({ "requests": requests })))
}

/// `GET /api/uploads/requests/{id}`: one request, for its sender or an admin.
pub async fn get_request(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(id): Path<i64>,
) -> ApiResult<Value> {
    let chat = chat(&state);
    let row = sqlx::query(&format!("{REQUEST_SELECT} WHERE r.id = ?"))
        .bind(id)
        .fetch_optional(&chat.db)
        .await
        .map_err(internal)?
        .ok_or(ApiError(StatusCode::NOT_FOUND, "No such request."))?;
    if row.get::<i64, _>("user_id") != user.id && user.role != "admin" {
        return Err(ApiError(StatusCode::NOT_FOUND, "No such request."));
    }
    Ok(Json(json!({ "request": request_json(&row) })))
}

#[derive(Deserialize)]
pub struct Decision {
    approve: bool,
}

/// `POST /api/uploads/requests/{id}/decision`: an admin approves or denies.
pub async fn decide(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(id): Path<i64>,
    Json(decision): Json<Decision>,
) -> ApiResult<Value> {
    require_admin(&user)?;
    let chat = chat(&state);
    let status = if decision.approve {
        "approved"
    } else {
        "denied"
    };
    // Only a pending request can be decided, and only once.
    let changed = sqlx::query(
        "UPDATE upload_requests SET status = ?, decided_by = ?, decided_at = ? \
         WHERE id = ? AND status = 'pending'",
    )
    .bind(status)
    .bind(user.id)
    .bind(now_ms())
    .bind(id)
    .execute(&chat.db)
    .await
    .map_err(internal)?
    .rows_affected();
    if changed == 0 {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "That request was already decided, or does not exist.",
        ));
    }
    let sender = sqlx::query("SELECT user_id FROM upload_requests WHERE id = ?")
        .bind(id)
        .fetch_one(&chat.db)
        .await
        .map_err(internal)?
        .get::<i64, _>("user_id");
    chat.hub.publish(json!({
        "type": "upload_decision", "id": id, "userId": sender, "status": status,
    }));
    crate::moderation::audit(chat, user.id, "upload_decision", Some(sender), status).await;
    Ok(Json(json!({ "ok": true, "status": status })))
}
