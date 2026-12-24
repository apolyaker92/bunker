//! Admin-only actions: who is an admin, which accounts can sign in, channel
//! changes, and removing someone from a voice channel. Every handler re-checks
//! the caller's role from the database (see `AuthUser`), so a demotion takes
//! effect on the next request.

use std::sync::Arc;

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use serde::Deserialize;
use serde_json::json;
use sqlx::Row;

use crate::{
    accounts::AuthUser,
    chat::{ApiError, ApiResult, chat, internal, valid_channel_name, voice_event},
    AppState,
};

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

async fn enabled_admins(db: &sqlx::SqlitePool) -> Result<i64, ApiError> {
    sqlx::query("SELECT COUNT(*) AS n FROM users WHERE role = 'admin' AND disabled_at IS NULL")
        .fetch_one(db)
        .await
        .map(|row| row.get::<i64, _>("n"))
        .map_err(internal)
}

#[derive(Deserialize)]
pub struct RoleRequest {
    role: String,
}

pub async fn set_role(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(target): Path<i64>,
    Json(request): Json<RoleRequest>,
) -> ApiResult<serde_json::Value> {
    require_admin(&user)?;
    let chat = chat(&state);
    if !matches!(request.role.as_str(), "admin" | "member") {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "A role is admin or member.",
        ));
    }
    let found = sqlx::query("SELECT role, disabled_at, owner FROM users WHERE id = ?")
        .bind(target)
        .fetch_optional(&chat.db)
        .await
        .map_err(internal)?
        .ok_or(ApiError(StatusCode::NOT_FOUND, "No such person."))?;
    // The owner keeps admin, whoever asks (themselves included).
    if found.get::<i64, _>("owner") != 0 {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "The owner's admin rights cannot be changed.",
        ));
    }
    let was_admin = found.get::<String, _>("role") == "admin";
    if was_admin && request.role == "member" && enabled_admins(&chat.db).await? <= 1 {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "There must always be one admin.",
        ));
    }
    sqlx::query("UPDATE users SET role = ? WHERE id = ?")
        .bind(&request.role)
        .bind(target)
        .execute(&chat.db)
        .await
        .map_err(internal)?;
    chat.hub.publish(json!({
        "type": "user_update", "userId": target, "role": request.role,
    }));
    crate::moderation::audit(chat, user.id, "role", Some(target), &request.role).await;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
pub struct DisabledRequest {
    disabled: bool,
}

pub async fn set_disabled(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(target): Path<i64>,
    Json(request): Json<DisabledRequest>,
) -> ApiResult<serde_json::Value> {
    require_admin(&user)?;
    let chat = chat(&state);
    if target == user.id {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "You cannot disable your own account.",
        ));
    }
    let found = sqlx::query("SELECT role, owner FROM users WHERE id = ?")
        .bind(target)
        .fetch_optional(&chat.db)
        .await
        .map_err(internal)?
        .ok_or(ApiError(StatusCode::NOT_FOUND, "No such person."))?;
    if request.disabled && found.get::<i64, _>("owner") != 0 {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "The owner's account cannot be disabled.",
        ));
    }
    if request.disabled
        && found.get::<String, _>("role") == "admin"
        && enabled_admins(&chat.db).await? <= 1
    {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "There must always be one admin.",
        ));
    }
    let at = request.disabled.then(crate::db::now_ms);
    sqlx::query("UPDATE users SET disabled_at = ? WHERE id = ?")
        .bind(at)
        .bind(target)
        .execute(&chat.db)
        .await
        .map_err(internal)?;
    if request.disabled {
        // Sign them out everywhere, and drop their live connection and call.
        sqlx::query("DELETE FROM sessions WHERE user_id = ?")
            .bind(target)
            .execute(&chat.db)
            .await
            .map_err(internal)?;
        if chat.hub.set_voice(target, None) {
            chat.hub.publish(voice_event(target, None));
        }
        chat.hub
            .publish(json!({ "type": "account_disabled", "userId": target }));
        chat.calls.check.notify_one();
    }
    chat.hub.publish(json!({
        "type": "user_update", "userId": target, "disabled": request.disabled,
    }));
    crate::moderation::audit(
        chat,
        user.id,
        if request.disabled {
            "disable"
        } else {
            "enable"
        },
        Some(target),
        "",
    )
    .await;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
pub struct RenameRequest {
    name: Option<String>,
    topic: Option<String>,
}

pub async fn rename_channel(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(id): Path<i64>,
    Json(request): Json<RenameRequest>,
) -> ApiResult<serde_json::Value> {
    let chat = chat(&state);
    let server: Option<i64> = sqlx::query_scalar("SELECT server_id FROM channels WHERE id = ?")
        .bind(id)
        .fetch_optional(&chat.db)
        .await
        .map_err(internal)?
        .flatten();
    if let Some(server) = server {
        crate::servers::require_owner(chat, &user, server).await?;
    } else {
        require_admin(&user)?;
    }
    let dm = sqlx::query("SELECT dm, pins FROM channels WHERE id = ?")
        .bind(id)
        .fetch_optional(&chat.db)
        .await
        .map_err(internal)?
        .ok_or(ApiError(StatusCode::NOT_FOUND, "No such channel."))?;
    if dm.get::<i64, _>("pins") != 0 {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "The pinned channel is permanent.",
        ));
    }
    if dm.get::<i64, _>("dm") != 0 {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "Direct messages cannot be changed.",
        ));
    }
    if let Some(name) = &request.name {
        if !valid_channel_name(name) {
            return Err(ApiError(
                StatusCode::BAD_REQUEST,
                "Channel names use lowercase letters, digits and dashes (up to 32).",
            ));
        }
        // A server's channels are stored as "server-<id>-<name>", so only a
        // top-level channel could take a name kept for DMs and servers.
        if server.is_none() && crate::chat::reserved_channel_name(name) {
            return Err(ApiError(
                StatusCode::BAD_REQUEST,
                "That name is kept for direct messages and servers. Choose another.",
            ));
        }
        let result =
            sqlx::query("UPDATE channels SET name = ?, server_channel_name = ? WHERE id = ?")
                .bind(
                    server.map_or_else(|| name.clone(), |server| format!("server-{server}-{name}")),
                )
                .bind(server.map(|_| name.clone()))
                .bind(id)
                .execute(&chat.db)
                .await;
        match result {
            Ok(_) => {}
            Err(sqlx::Error::Database(error)) if error.is_unique_violation() => {
                return Err(ApiError(
                    StatusCode::CONFLICT,
                    "That channel already exists.",
                ));
            }
            Err(error) => return Err(internal(error)),
        }
    }
    if let Some(topic) = &request.topic {
        let topic = topic.trim();
        if topic.chars().count() > 120 || topic.chars().any(char::is_control) {
            return Err(ApiError(StatusCode::BAD_REQUEST, "The topic is too long."));
        }
        sqlx::query("UPDATE channels SET topic = ? WHERE id = ?")
            .bind(topic)
            .bind(id)
            .execute(&chat.db)
            .await
            .map_err(internal)?;
    }
    let row = sqlx::query(
        "SELECT COALESCE(server_channel_name, name) AS name, topic FROM channels WHERE id = ?",
    )
    .bind(id)
    .fetch_one(&chat.db)
    .await
    .map_err(internal)?;
    crate::access::publish(
        chat,
        id,
        json!({
            "type": "channel_update", "id": id,
            "name": row.get::<String, _>("name"), "topic": row.get::<String, _>("topic"),
        }),
    )
    .await;
    crate::moderation::audit(
        chat,
        user.id,
        "channel_edit",
        None,
        &format!(
            "{} ({})",
            row.get::<String, _>("name"),
            row.get::<String, _>("topic")
        ),
    )
    .await;
    Ok(Json(json!({ "ok": true })))
}

pub async fn delete_channel(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(id): Path<i64>,
) -> ApiResult<serde_json::Value> {
    let chat = chat(&state);
    let server: Option<i64> = sqlx::query_scalar("SELECT server_id FROM channels WHERE id = ?")
        .bind(id)
        .fetch_optional(&chat.db)
        .await
        .map_err(internal)?
        .flatten();
    if let Some(server) = server {
        crate::servers::require_owner(chat, &user, server).await?;
    } else {
        require_admin(&user)?;
    }
    let found = sqlx::query("SELECT kind, dm, pins, name FROM channels WHERE id = ?")
        .bind(id)
        .fetch_optional(&chat.db)
        .await
        .map_err(internal)?
        .ok_or(ApiError(StatusCode::NOT_FOUND, "No such channel."))?;
    if found.get::<i64, _>("pins") != 0 {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "The pinned channel is permanent.",
        ));
    }
    if found.get::<i64, _>("dm") != 0 {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "Direct messages cannot be deleted.",
        ));
    }
    if server.is_none() && found.get::<String, _>("kind") == "text" {
        let texts =
            sqlx::query("SELECT COUNT(*) AS n FROM channels WHERE kind = 'text' AND dm = 0 AND pins = 0 AND server_id IS NULL")
                .fetch_one(&chat.db)
                .await
                .map_err(internal)?
                .get::<i64, _>("n");
        if texts <= 1 {
            return Err(ApiError(
                StatusCode::BAD_REQUEST,
                "Keep at least one text channel.",
            ));
        }
    }
    let audience = crate::access::audience(chat, id).await?;
    // Anyone still in a deleted voice channel is taken out of it, and their app is
    // told to hang up: clearing who is where alone left them talking in the call
    // of a channel that no longer exists.
    for member in chat.hub.voice_members(id) {
        if chat.hub.set_voice(member, None) {
            chat.hub.publish(json!({"type":"voice_admin","action":"kick","userId":member,"by":user.id,"audience":[member]}));
            chat.hub.publish(voice_event(member, None));
        }
    }
    // Its messages and read markers go with it (ON DELETE CASCADE).
    sqlx::query("DELETE FROM channels WHERE id = ?")
        .bind(id)
        .execute(&chat.db)
        .await
        .map_err(internal)?;
    chat.hub.publish(match audience {
        Some(people) => json!({ "type": "channel_delete", "id": id, "audience": people }),
        None => json!({ "type": "channel_delete", "id": id }),
    });
    chat.calls.check.notify_one();
    crate::moderation::audit(
        chat,
        user.id,
        "channel_delete",
        None,
        &found.get::<String, _>("name"),
    )
    .await;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
pub struct VoiceAdminRequest {
    action: String,
    #[serde(rename = "userId")]
    user_id: i64,
}

/// Removes someone from a call, or mutes them once. Muting is up to their own app.
pub async fn voice_admin(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Json(request): Json<VoiceAdminRequest>,
) -> ApiResult<serde_json::Value> {
    require_admin(&user)?;
    let chat = chat(&state);
    if !matches!(request.action.as_str(), "kick" | "mute") {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "An action is kick or mute.",
        ));
    }
    let Some(current) = chat.hub.voice_of(request.user_id) else {
        return Err(ApiError(
            StatusCode::NOT_FOUND,
            "That person is not in a voice channel.",
        ));
    };
    if request.action == "kick" {
        chat.hub.set_voice(request.user_id, None);
        chat.hub
            .publish(crate::chat::voice_left(request.user_id, "kicked"));
        let (chat, who) = (state.chat.clone(), request.user_id);
        tokio::spawn(async move { crate::voice::remove(&chat, who, current.channel_id).await });
    } else {
        let muted = crate::chat::VoiceState {
            muted: true,
            ..current
        };
        chat.hub.set_voice(request.user_id, Some(muted));
        chat.hub.publish(voice_event(request.user_id, Some(muted)));
    }
    chat.hub.publish(json!({
        "type": "voice_admin",
        "action": request.action,
        "userId": request.user_id,
        "by": user.id,
        // Only their app acts on it; nobody else needs to hear who was removed or muted.
        "audience": [request.user_id],
    }));
    crate::moderation::audit(
        chat,
        user.id,
        if request.action == "kick" {
            "voice_kick"
        } else {
            "voice_mute"
        },
        Some(request.user_id),
        "",
    )
    .await;
    Ok(Json(json!({ "ok": true })))
}

#[cfg(test)]
mod delete_channel_tests {
    use super::*;
    use crate::chat::Chat;

    #[tokio::test]
    async fn deleting_a_voice_channel_tells_the_people_in_it_to_hang_up() {
        let db = crate::db::open_memory().await.unwrap();
        sqlx::query("INSERT INTO users(id,username,display_name,password_hash,role,created_at) VALUES (1,'admin','Admin','x','admin',0),(2,'bob','Bob','x','member',0)")
            .execute(&db)
            .await
            .unwrap();
        let channel = sqlx::query("INSERT INTO channels(name,kind,created_at) VALUES ('test-voice-room','voice',0)")
            .execute(&db)
            .await
            .unwrap()
            .last_insert_rowid();
        let chat = Arc::new(Chat::new(db, "code".into()));
        let state = Arc::new(AppState {
            chat: chat.clone(),
        });
        chat.hub.set_voice(
            2,
            Some(crate::chat::VoiceState {
                channel_id: channel,
                muted: false,
                deafened: false,
                sharing: false,
            }),
        );
        let mut events = chat.hub.subscribe();
        let admin = AuthUser {
            id: 1,
            username: "admin".into(),
            display_name: "Admin".into(),
            role: "admin".into(),
            avatar_at: None,
            session: "test".into(),
            timeout_until: None,
            owner: false,
        };
        let _ = delete_channel(State(state), admin, Path(channel)).await.unwrap();
        assert!(chat.hub.voice_of(2).is_none());
        let mut kicked = false;
        while let Ok(event) = events.try_recv() {
            let event: serde_json::Value = serde_json::from_str(event.as_str()).unwrap();
            if event["type"] == "voice_admin" {
                assert_eq!(event["action"], "kick");
                assert_eq!(event["userId"], 2);
                assert_eq!(event["audience"], json!([2]));
                kicked = true;
            }
        }
        assert!(kicked, "the person in the call was not told to leave");
    }
}
