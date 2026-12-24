//! Who may see a channel. Most channels are open to everyone. A *private* channel
//! is for the people an admin lists (admins always see it); a *direct message* is
//! a private channel of exactly two people that not even admins can read.
//!
//! Live events about a restricted channel carry an `audience` list, and the
//! socket only forwards them to those people.

use crate::{
    AppState,
    accounts::AuthUser,
    chat::{Chat, chat},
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
use sqlx::Row;
use std::sync::Arc;

pub struct ChannelInfo {
    pub server_id: Option<i64>,
    pub kind: String,
    pub private: bool,
    pub dm: bool,
    pub readonly: bool,
    pub pins: bool,
}

fn no_channel() -> ApiError {
    ApiError(StatusCode::NOT_FOUND, "No such channel.")
}

async fn info(chat: &Chat, id: i64) -> Result<ChannelInfo, ApiError> {
    let row = sqlx::query("SELECT kind, private, dm, readonly, pins, server_id FROM channels WHERE id = ?")
        .bind(id)
        .fetch_optional(&chat.db)
        .await
        .map_err(internal)?
        .ok_or_else(no_channel)?;
    Ok(ChannelInfo {
        server_id: row.get("server_id"),
        kind: row.get("kind"),
        private: row.get::<i64, _>("private") != 0,
        dm: row.get::<i64, _>("dm") != 0,
        readonly: row.get::<i64, _>("readonly") != 0,
        pins: row.get::<i64, _>("pins") != 0,
    })
}

async fn is_member(chat: &Chat, channel_id: i64, user_id: i64) -> Result<bool, ApiError> {
    Ok(
        sqlx::query("SELECT 1 FROM channel_members WHERE channel_id = ? AND user_id = ?")
            .bind(channel_id)
            .bind(user_id)
            .fetch_optional(&chat.db)
            .await
            .map_err(internal)?
            .is_some(),
    )
}

/// The channel, if this person may see it. A channel they may not see "does not
/// exist" for them.
pub async fn ensure_read(chat: &Chat, user: &AuthUser, channel_id: i64) -> Result<ChannelInfo, ApiError> {
    can_read(chat, user.id, user.role == "admin", channel_id).await
}

async fn can_read(chat: &Chat, user_id: i64, admin: bool, channel_id: i64) -> Result<ChannelInfo, ApiError> {
    let channel = info(chat, channel_id).await?;
    if let Some(id) = channel.server_id {
        return if crate::servers::members(chat, id).await?.contains(&user_id) {
            Ok(channel)
        } else {
            Err(no_channel())
        };
    }
    if !channel.private && !channel.dm {
        return Ok(channel);
    }
    if is_member(chat, channel_id, user_id).await? || (!channel.dm && admin) {
        Ok(channel)
    } else {
        Err(no_channel())
    }
}

/// Whether this person may open a file: their own, one that is for everyone (a sticker or an emoji), or one in a
/// message or reaction that they can see now. The rules for channels are those of `ensure_read`.
pub async fn may_open(chat: &Chat, user: &AuthUser, media_id: &str) -> Result<bool, ApiError> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM media a WHERE a.id = ?1 AND (a.kind = 'sticker' OR a.created_by = ?2 \
           OR EXISTS (SELECT 1 FROM channels c WHERE c.id IN ( \
                SELECT channel_id FROM messages WHERE attachment_id = ?1 AND deleted_at IS NULL \
                UNION SELECT m.channel_id FROM reactions r JOIN messages m ON m.id = r.message_id \
                  WHERE r.emoji = 'gif:' || ?1 AND m.deleted_at IS NULL) \
              AND CASE \
                WHEN c.server_id IS NOT NULL THEN EXISTS (SELECT 1 FROM server_members s WHERE s.server_id = c.server_id AND s.user_id = ?2) \
                WHEN c.private = 0 AND c.dm = 0 THEN 1 \
                ELSE EXISTS (SELECT 1 FROM channel_members m WHERE m.channel_id = c.id AND m.user_id = ?2) OR (c.dm = 0 AND ?3) \
              END)))",
    )
    .bind(media_id)
    .bind(user.id)
    .bind(user.role == "admin")
    .fetch_one(&chat.db)
    .await
    .map_err(internal)
}

pub async fn ensure_text(chat: &Chat, user: &AuthUser, channel_id: i64) -> Result<ChannelInfo, ApiError> {
    let channel = ensure_read(chat, user, channel_id).await?;
    if channel.kind != "text" {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "That is a voice channel. It has no messages.",
        ));
    }
    Ok(channel)
}

pub async fn audience(chat: &Chat, channel_id: i64) -> Result<Option<Vec<i64>>, ApiError> {
    let channel = info(chat, channel_id).await?;
    if let Some(id) = channel.server_id {
        return crate::servers::members(chat, id).await.map(Some);
    }
    if !channel.private && !channel.dm {
        return Ok(None);
    }
    let mut people: Vec<i64> = sqlx::query_scalar("SELECT user_id FROM channel_members WHERE channel_id = ?")
        .bind(channel_id)
        .fetch_all(&chat.db)
        .await
        .map_err(internal)?;
    if !channel.dm {
        let admins: Vec<i64> = sqlx::query_scalar("SELECT id FROM users WHERE role = 'admin'")
            .fetch_all(&chat.db)
            .await
            .map_err(internal)?;
        people.extend(admins);
    }
    people.sort_unstable();
    people.dedup();
    Ok(Some(people))
}

/// Publishes an event about a channel, to its audience only when it is restricted.
/// If that can't be found out, nobody hears it: an event without an audience goes to everyone.
pub async fn publish(chat: &Chat, channel_id: i64, mut event: Value) {
    match audience(chat, channel_id).await {
        Ok(Some(people)) => event["audience"] = json!(people),
        Ok(None) => {}
        Err(_) => return,
    }
    chat.hub.publish(event);
}

/// Whether someone who is in a call there still may be. When in doubt, yes.
pub async fn may_stay(chat: &Chat, user_id: i64, channel_id: i64) -> bool {
    let found = sqlx::query("SELECT role, disabled_at, timeout_until FROM users WHERE id = ?")
        .bind(user_id)
        .fetch_optional(&chat.db)
        .await;
    let row = match found {
        Ok(Some(row)) => row,
        Ok(None) => return false,
        Err(_) => return true,
    };
    if row.get::<Option<i64>, _>("disabled_at").is_some()
        || row
            .get::<Option<i64>, _>("timeout_until")
            .is_some_and(|until| until > now_ms())
    {
        return false;
    }
    let seen = can_read(chat, user_id, row.get::<&str, _>("role") == "admin", channel_id).await;
    !matches!(seen, Err(ApiError(StatusCode::NOT_FOUND, _)))
}

pub async fn get_access(State(state): State<Arc<AppState>>, user: AuthUser, Path(id): Path<i64>) -> ApiResult<Value> {
    user.require_admin()?;
    let chat = chat(&state);
    let channel = info(chat, id).await?;
    // Not even that two people talk to each other is an admin's business
    if channel.dm {
        return Err(no_channel());
    }
    if channel.server_id.is_some() {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "Server membership controls access to this channel.",
        ));
    }
    let members: Vec<i64> = sqlx::query_scalar("SELECT user_id FROM channel_members WHERE channel_id = ?")
        .bind(id)
        .fetch_all(&chat.db)
        .await
        .map_err(internal)?;
    Ok(Json(json!({
        "private": channel.private, "readonly": channel.readonly, "members": members,
    })))
}

#[derive(Deserialize)]
pub struct AccessRequest {
    private: Option<bool>,
    readonly: Option<bool>,
    members: Option<Vec<i64>>,
}

pub async fn set_access(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(id): Path<i64>,
    Json(request): Json<AccessRequest>,
) -> ApiResult<Value> {
    user.require_admin()?;
    let chat = chat(&state);
    let channel = info(chat, id).await?;
    // Not even that two people talk to each other is an admin's business
    if channel.dm {
        return Err(no_channel());
    }
    if channel.server_id.is_some() {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "Server membership controls access to this channel.",
        ));
    }
    if channel.pins {
        return Err(ApiError(StatusCode::BAD_REQUEST, "The pinned channel is permanent."));
    }
    if channel.kind != "text" {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "Only text channels can be made private or read-only.",
        ));
    }
    // In one transaction: otherwise the channel is briefly, or after an error for good, without anybody.
    let mut tx = chat.db.begin().await.map_err(internal)?;
    if let Some(private) = request.private {
        sqlx::query("UPDATE channels SET private = ? WHERE id = ?")
            .bind(private)
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(internal)?;
    }
    if let Some(readonly) = request.readonly {
        sqlx::query("UPDATE channels SET readonly = ? WHERE id = ?")
            .bind(readonly)
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(internal)?;
    }
    if let Some(members) = request.members {
        sqlx::query("DELETE FROM channel_members WHERE channel_id = ?")
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(internal)?;
        for person in members.into_iter().take(200) {
            sqlx::query(
                "INSERT OR IGNORE INTO channel_members (channel_id, user_id) \
                 SELECT ?, id FROM users WHERE id = ?",
            )
            .bind(id)
            .bind(person)
            .execute(&mut *tx)
            .await
            .map_err(internal)?;
        }
    }
    tx.commit().await.map_err(internal)?;
    chat.hub.publish(json!({ "type": "channels_changed" }));
    crate::moderation::audit(chat, user.id, "channel_access", None, &format!("channel {id}")).await;
    Ok(Json(json!({ "ok": true })))
}
