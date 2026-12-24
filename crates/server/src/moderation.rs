//! Admin accountability and gentler discipline than disabling an account: a log of
//! what admins did, and timeouts (someone can read, but cannot post, speak or
//! upload until it ends).

use std::sync::Arc;

use axum::{
    Json,
    extract::{Path, Query, State},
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

pub const AUDIT_KEEP_MS: i64 = 90 * 24 * 60 * 60 * 1000;
const MAX_TIMEOUT_MINUTES: i64 = 28 * 24 * 60;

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

/// Writes a line in the admin activity log. A failure to log never blocks the action.
pub async fn audit(chat: &Chat, actor: i64, action: &str, target: Option<i64>, detail: &str) {
    let detail: String = detail.chars().take(300).collect();
    let _ = sqlx::query(
        "INSERT INTO audit_log (actor_id, action, target_id, detail, created_at) VALUES (?, ?, ?, ?, ?)",
    )
    .bind(actor)
    .bind(action)
    .bind(target)
    .bind(detail)
    .bind(now_ms())
    .execute(&chat.db)
    .await;
}

/// Makes the accounts named in `CHAT_OWNERS` owners (permanent admins,
/// never disabled or timed out) and nobody else. Run at start and whenever an
/// account is created, so an owner's name can be signed up after the setting.
pub async fn apply_owners(chat: &Chat) {
    let _ = sqlx::query("UPDATE users SET owner = founder WHERE owner != founder")
        .execute(&chat.db)
        .await;
    for name in &chat.owners {
        let _ = sqlx::query(
            "UPDATE users SET owner = 1, role = 'admin', disabled_at = NULL, timeout_until = NULL \
             WHERE username = ? COLLATE NOCASE",
        )
        .bind(name)
        .execute(&chat.db)
        .await;
    }
}

/// Refuses someone who is timed out.
pub fn ensure_active(user: &AuthUser) -> Result<(), ApiError> {
    if user.timed_out().is_some() {
        Err(ApiError(
            StatusCode::FORBIDDEN,
            "You are timed out: you can read, but not post, speak or upload until it ends.",
        ))
    } else {
        Ok(())
    }
}

/// The same check from the database, for long-lived connections.
pub async fn is_timed_out(chat: &Chat, user_id: i64) -> bool {
    sqlx::query_scalar::<_, Option<i64>>("SELECT timeout_until FROM users WHERE id = ?")
        .bind(user_id)
        .fetch_optional(&chat.db)
        .await
        .ok()
        .flatten()
        .flatten()
        .is_some_and(|until| until > now_ms())
}

#[derive(Deserialize)]
pub struct TimeoutRequest {
    /// How long, in minutes; 0 ends a timeout.
    minutes: i64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetPassword {
    new_password: String,
}

/// `PUT /api/admin/users/{id}/password` (admin): set a new password for someone who forgot theirs. They are
/// signed out everywhere and sign in with it (and can change it themselves in Settings). An admin can do this
/// for ordinary people; only an owner can for another admin; nobody can for an owner or for themselves here
/// (your own password is changed in Settings, which needs the current one).
pub async fn set_password(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(target): Path<i64>,
    Json(request): Json<SetPassword>,
) -> ApiResult<Value> {
    require_admin(&user)?;
    let chat = chat(&state);
    if !chat.allow(
        &format!("admin-password:{}", user.id),
        20,
        std::time::Duration::from_secs(60 * 60),
    ) {
        return Err(ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            "Slow down. Try again later.",
        ));
    }
    if target == user.id {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "Change your own password in Settings.",
        ));
    }
    if !crate::accounts::valid_password(&request.new_password) {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "The new password needs 8 to 128 characters.",
        ));
    }
    let found = sqlx::query("SELECT role, owner FROM users WHERE id = ? AND disabled_at IS NULL")
        .bind(target)
        .fetch_optional(&chat.db)
        .await
        .map_err(internal)?
        .ok_or(ApiError(StatusCode::NOT_FOUND, "No such person."))?;
    if found.get::<i64, _>("owner") != 0 {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "An owner's password can only be changed by them.",
        ));
    }
    if found.get::<String, _>("role") == "admin" && !user.owner {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "Only an owner can set an admin's password.",
        ));
    }
    let hash = crate::accounts::hash_password(request.new_password).await?;
    sqlx::query("UPDATE users SET password_hash = ? WHERE id = ?")
        .bind(hash)
        .bind(target)
        .execute(&chat.db)
        .await
        .map_err(internal)?;
    sqlx::query("DELETE FROM sessions WHERE user_id = ?")
        .bind(target)
        .execute(&chat.db)
        .await
        .map_err(internal)?;
    chat.hub
        .publish(json!({ "type": "sessions_revoked", "userId": target }));
    audit(chat, user.id, "set_password", Some(target), "").await;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetDisplayName {
    display_name: String,
}

/// `PUT /api/admin/users/{id}/display-name` (admin): change the name people see for someone. Same
/// rules as setting a password: an admin can rename ordinary people, only an owner can rename
/// another admin, and an owner's name is only changed by them. Everyone sees the new name at once.
pub async fn set_display_name(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(target): Path<i64>,
    Json(request): Json<SetDisplayName>,
) -> ApiResult<Value> {
    require_admin(&user)?;
    let chat = chat(&state);
    let name = crate::accounts::clean_display_name(&request.display_name).ok_or(ApiError(
        StatusCode::BAD_REQUEST,
        "Display names are 1 to 32 characters.",
    ))?;
    if !chat.allow(
        &format!("admin-rename:{}", user.id),
        30,
        std::time::Duration::from_secs(60 * 60),
    ) {
        return Err(ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            "Slow down. Try again later.",
        ));
    }
    let found = sqlx::query("SELECT role, owner, display_name FROM users WHERE id = ?")
        .bind(target)
        .fetch_optional(&chat.db)
        .await
        .map_err(internal)?
        .ok_or(ApiError(StatusCode::NOT_FOUND, "No such person."))?;
    if target != user.id {
        if found.get::<i64, _>("owner") != 0 {
            return Err(ApiError(
                StatusCode::FORBIDDEN,
                "An owner's name can only be changed by them.",
            ));
        }
        if found.get::<String, _>("role") == "admin" && !user.owner {
            return Err(ApiError(
                StatusCode::FORBIDDEN,
                "Only an owner can rename an admin.",
            ));
        }
    }
    let old: String = found.get("display_name");
    sqlx::query("UPDATE users SET display_name = ? WHERE id = ?")
        .bind(&name)
        .bind(target)
        .execute(&chat.db)
        .await
        .map_err(internal)?;
    chat.hub.publish(json!({
        "type": "user_update",
        "userId": target,
        "displayName": name,
    }));
    audit(chat, user.id, "set_display_name", Some(target), &format!("{old} -> {name}")).await;
    Ok(Json(json!({ "ok": true, "displayName": name })))
}

/// `PUT /api/users/{id}/timeout` (admin): time someone out, or end it.
pub async fn set_timeout(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(target): Path<i64>,
    Json(request): Json<TimeoutRequest>,
) -> ApiResult<Value> {
    require_admin(&user)?;
    let chat = chat(&state);
    if target == user.id {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "You cannot time yourself out.",
        ));
    }
    if !(0..=MAX_TIMEOUT_MINUTES).contains(&request.minutes) {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "A timeout is up to 28 days.",
        ));
    }
    let found = sqlx::query("SELECT role FROM users WHERE id = ? AND disabled_at IS NULL")
        .bind(target)
        .fetch_optional(&chat.db)
        .await
        .map_err(internal)?
        .ok_or(ApiError(StatusCode::NOT_FOUND, "No such person."))?;
    if found.get::<String, _>("role") == "admin" {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "Admins cannot be timed out. Remove admin first.",
        ));
    }
    let until = (request.minutes > 0).then(|| now_ms() + request.minutes * 60_000);
    sqlx::query("UPDATE users SET timeout_until = ? WHERE id = ?")
        .bind(until)
        .bind(target)
        .execute(&chat.db)
        .await
        .map_err(internal)?;
    if until.is_some() {
        // They leave any call they are in (their app does the leaving).
        if chat.hub.set_voice(target, None) {
            chat.hub
                .publish(crate::chat::voice_left(target, "timed out"));
        }
        chat.hub.publish(json!({
            "type": "voice_admin", "action": "kick", "userId": target, "by": user.id,
            // Like the timeout itself, not announced to everyone.
            "audience": [target],
        }));
    }
    audit(
        chat,
        user.id,
        if until.is_some() {
            "timeout"
        } else {
            "timeout_end"
        },
        Some(target),
        &if until.is_some() {
            format!("{} minutes", request.minutes)
        } else {
            String::new()
        },
    )
    .await;
    // Only the admins and the person themselves hear about it.
    let mut people: Vec<i64> = sqlx::query_scalar("SELECT id FROM users WHERE role = 'admin'")
        .fetch_all(&chat.db)
        .await
        .map_err(internal)?;
    people.push(target);
    chat.hub.publish(json!({
        "type": "user_update", "userId": target, "timeoutUntil": until, "audience": people,
    }));
    Ok(Json(json!({ "ok": true, "timeoutUntil": until })))
}

#[derive(Deserialize)]
pub struct AuditQuery {
    limit: Option<i64>,
}

/// An action as it reads between who did it and to whom.
fn in_words(action: &str) -> &str {
    match action {
        "role" => "changed the role of",
        "disable" => "turned off the account of",
        "enable" => "turned on the account of",
        "timeout" => "timed out",
        "timeout_end" => "ended the time-out of",
        "set_password" => "set a new password for",
        "set_display_name" => "renamed",
        "voice_kick" => "removed from a call",
        "voice_mute" => "muted",
        "message_pin" => "pinned a message",
        "channel_create" => "made a channel",
        "channel_delete" => "deleted a channel",
        "channel_edit" => "changed a channel",
        "channel_access" => "changed who can use a channel",
        "server_delete" => "deleted a server",
        "settings" => "changed settings",
        "invite" => "made an invite code",
        "invites_cancel" => "cancelled the unused codes",
        "uploads_pause" => "paused uploads",
        "uploads_resume" => "turned uploads on",
        "upload_decision" => "decided about a big file",
        other => other,
    }
}

/// `GET /api/admin/audit` (admin): what admins have done lately, newest first.
pub async fn audit_list(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Query(query): Query<AuditQuery>,
) -> ApiResult<Value> {
    require_admin(&user)?;
    let chat = chat(&state);
    let rows = sqlx::query(
        "SELECT l.id, l.action, l.detail, l.created_at, l.actor_id, a.display_name AS actor, \
                l.target_id, t.display_name AS target \
         FROM audit_log l \
         LEFT JOIN users a ON a.id = l.actor_id \
         LEFT JOIN users t ON t.id = l.target_id \
         ORDER BY l.id DESC LIMIT ?",
    )
    .bind(query.limit.unwrap_or(100).clamp(1, 500))
    .fetch_all(&chat.db)
    .await
    .map_err(internal)?;
    let entries: Vec<_> = rows
        .iter()
        .map(|row| {
            json!({
                "id": row.get::<i64, _>("id"),
                "at": row.get::<i64, _>("created_at"),
                "action": row.get::<String, _>("action"),
                "did": in_words(row.get("action")),
                "detail": row.get::<String, _>("detail"),
                "actor": row.get::<Option<String>, _>("actor"),
                "target": row.get::<Option<String>, _>("target"),
            })
        })
        .collect();
    Ok(Json(json!({ "entries": entries })))
}
