//! Private groups of channels. Only explicitly selected members may access them.
use crate::{
    accounts::AuthUser,
    chat::{ApiError, ApiResult, Chat, chat, internal},
    db::now_ms,
    AppState,
};
use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use base64::Engine;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;
use std::{sync::Arc, time::Duration};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RingRequest {
    channel_id: i64,
    user_id: i64,
}

pub async fn ring(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Json(request): Json<RingRequest>,
) -> ApiResult<Value> {
    crate::moderation::ensure_active(&user)?;
    let chat = chat(&state);
    let channel = crate::access::ensure_read(chat, &user, request.channel_id).await?;
    if (channel.kind != "voice" && !channel.dm) || chat.hub.voice_of(user.id).is_none_or(|voice| voice.channel_id != request.channel_id) {
        return Err(ApiError(StatusCode::BAD_REQUEST, "Join the voice channel before ringing someone."));
    }
    let target: Option<i64> = sqlx::query_scalar("SELECT id FROM users WHERE id = ? AND disabled_at IS NULL")
        .bind(request.user_id).fetch_optional(&chat.db).await.map_err(internal)?;
    if target.is_none() || request.user_id == user.id || crate::access::audience(chat, request.channel_id).await?.is_some_and(|people| !people.contains(&request.user_id)) {
        return Err(ApiError(StatusCode::NOT_FOUND, "That person cannot join this channel."));
    }
    let minute = std::time::Duration::from_secs(60);
    if !chat.allow(&format!("ring:{}:{}", user.id, request.user_id), 3, minute) || !chat.allow(&format!("ring:{}", user.id), 10, minute) {
        return Err(ApiError(StatusCode::TOO_MANY_REQUESTS, "You rang a moment ago. Give it a minute."));
    }
    let name: String = sqlx::query_scalar("SELECT CASE WHEN dm = 1 THEN 'Direct call' ELSE name END FROM channels WHERE id = ?")
        .bind(request.channel_id).fetch_one(&chat.db).await.map_err(internal)?;
    chat.hub.publish(json!({"type":"voice_ring", "channelId":request.channel_id, "channelName":name, "fromId":user.id, "fromName":user.display_name, "expiresAt":now_ms()+30000, "audience":[request.user_id]}));
    Ok(Json(json!({"ok":true})))
}

pub async fn members(chat: &Chat, id: i64) -> Result<Vec<i64>, ApiError> {
    sqlx::query_scalar("SELECT user_id FROM server_members WHERE server_id = ?")
        .bind(id)
        .fetch_all(&chat.db)
        .await
        .map_err(internal)
}
pub async fn require_owner(chat: &Chat, user: &AuthUser, id: i64) -> Result<(), ApiError> {
    let owner: Option<i64> = sqlx::query_scalar("SELECT owner_id FROM servers WHERE id = ?")
        .bind(id)
        .fetch_optional(&chat.db)
        .await
        .map_err(internal)?;
    if owner == Some(user.id) {
        Ok(())
    } else {
        Err(ApiError(
            StatusCode::FORBIDDEN,
            "Only the server owner can manage its channels.",
        ))
    }
}
pub async fn list(State(state): State<Arc<AppState>>, user: AuthUser) -> ApiResult<Value> {
    let chat = chat(&state);
    let rows = sqlx::query("SELECT s.id, s.name, s.owner_id, s.icon_data_url FROM servers s JOIN server_members m ON m.server_id = s.id WHERE m.user_id = ? ORDER BY s.id").bind(user.id).fetch_all(&chat.db).await.map_err(internal)?;
    // One query for every listed server's members, grouped here: this used
    // to run one query per server on an app-startup call.
    let member_rows = sqlx::query(
        "SELECT server_id, user_id FROM server_members \
         WHERE server_id IN (SELECT server_id FROM server_members WHERE user_id = ?) \
         ORDER BY server_id, user_id",
    )
    .bind(user.id)
    .fetch_all(&chat.db)
    .await
    .map_err(internal)?;
    let mut members_by_server: std::collections::HashMap<i64, Vec<i64>> = Default::default();
    for row in member_rows {
        members_by_server
            .entry(row.get("server_id"))
            .or_default()
            .push(row.get("user_id"));
    }
    let mut servers = Vec::new();
    for row in rows {
        let id: i64 = row.get("id");
        let member_ids = members_by_server.remove(&id).unwrap_or_default();
        servers.push(json!({"id":id,"name":row.get::<String,_>("name"),"ownerId":row.get::<i64,_>("owner_id"),"memberIds":member_ids,"iconDataUrl":row.get::<Option<String>,_>("icon_data_url")}));
    }
    Ok(Json(json!({"servers":servers})))
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewServer {
    icon_data_url: Option<String>,
    name: String,
    members: Vec<i64>,
}
pub async fn create(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Json(request): Json<NewServer>,
) -> ApiResult<Value> {
    crate::moderation::ensure_active(&user)?;
    let chat = chat(&state);
    if !chat.allow(&format!("server:{}", user.id), 10, Duration::from_secs(60)) {
        return Err(ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            "Try again in a minute.",
        ));
    }
    let name = request.name.trim();
    if name.is_empty()
        || name.chars().count() > 64
        || name.chars().any(char::is_control)
        || request.members.len() > 200
    {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "Use a server name of 1–64 characters and at most 200 members.",
        ));
    }
    validate_icon(request.icon_data_url.as_deref())?;
    let mut tx = chat.db.begin().await.map_err(internal)?;
    let id =
        sqlx::query("INSERT INTO servers(name,owner_id,created_at,icon_data_url) VALUES(?,?,?,?)")
            .bind(name)
            .bind(user.id)
            .bind(now_ms())
            .bind(&request.icon_data_url)
            .execute(&mut *tx)
            .await
            .map_err(internal)?
            .last_insert_rowid();
    let mut ids = request.members;
    ids.push(user.id);
    ids.sort_unstable();
    ids.dedup();
    for person in &ids {
        let exists: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM users WHERE id=? AND disabled_at IS NULL")
                .bind(person)
                .fetch_one(&mut *tx)
                .await
                .map_err(internal)?;
        if exists == 0 {
            return Err(ApiError(
                StatusCode::BAD_REQUEST,
                "A selected account is unavailable.",
            ));
        }
        sqlx::query("INSERT INTO server_members(server_id,user_id) VALUES(?,?)")
            .bind(id)
            .bind(person)
            .execute(&mut *tx)
            .await
            .map_err(internal)?;
    }
    tx.commit().await.map_err(internal)?;
    chat.hub
        .publish(json!({"type":"channels_changed","audience":ids}));
    Ok(Json(
        json!({"server":{"id":id,"name":name,"ownerId":user.id,"memberIds":ids,"iconDataUrl":request.icon_data_url}}),
    ))
}
#[derive(Deserialize)]
pub struct NewChannel {
    name: String,
    kind: String,
}
pub async fn create_channel(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(id): Path<i64>,
    Json(request): Json<NewChannel>,
) -> ApiResult<Value> {
    crate::moderation::ensure_active(&user)?;
    let chat = chat(&state);
    require_owner(chat, &user, id).await?;
    if !crate::chat::valid_channel_name(&request.name)
        || !matches!(request.kind.as_str(), "text" | "voice")
    {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "Use lowercase letters, digits and dashes (up to 32). Choose text or voice.",
        ));
    }
    let result=sqlx::query("INSERT INTO channels(name,topic,kind,private,created_at,server_id,server_channel_name) VALUES(?,'',?,1,?,?,?)").bind(format!("server-{id}-{}",request.name)).bind(&request.kind).bind(now_ms()).bind(id).bind(&request.name).execute(&chat.db).await;
    let channel_id = match result {
        Ok(done) => done.last_insert_rowid(),
        Err(sqlx::Error::Database(e)) if e.is_unique_violation() => {
            return Err(ApiError(
                StatusCode::CONFLICT,
                "That channel already exists in this server.",
            ));
        }
        Err(e) => return Err(internal(e)),
    };
    let channel = json!({"id":channel_id,"name":request.name,"topic":"","kind":request.kind,"private":true,"serverId":id,"unread":0,"lastMessageId":0});
    crate::access::publish(
        chat,
        channel_id,
        json!({"type":"channel","channel":channel}),
    )
    .await;
    Ok(Json(json!({"channel":channel})))
}

fn validate_icon(icon: Option<&str>) -> Result<(), ApiError> {
    let Some(icon) = icon else {
        return Ok(());
    };
    let invalid = || {
        ApiError(
            StatusCode::BAD_REQUEST,
            "Choose a PNG server picture up to 128 pixels and 32 KB.",
        )
    };
    if icon.len() > 45000 {
        return Err(invalid());
    }
    let encoded = icon
        .strip_prefix("data:image/png;base64,")
        .ok_or_else(invalid)?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .map_err(|_| invalid())?;
    if bytes.len() > 32768
        || bytes.len() < 24
        || !bytes.starts_with(b"\x89PNG\r\n\x1a\n")
        || &bytes[12..16] != b"IHDR"
    {
        return Err(invalid());
    }
    let width = u32::from_be_bytes(bytes[16..20].try_into().unwrap());
    let height = u32::from_be_bytes(bytes[20..24].try_into().unwrap());
    if width == 0 || height == 0 || width > 128 || height > 128 {
        return Err(invalid());
    }
    Ok(())
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerIcon {
    icon_data_url: Option<String>,
}
pub async fn set_icon(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(id): Path<i64>,
    Json(request): Json<ServerIcon>,
) -> ApiResult<Value> {
    crate::moderation::ensure_active(&user)?;
    let chat = chat(&state);
    require_owner(chat, &user, id).await?;
    validate_icon(request.icon_data_url.as_deref())?;
    sqlx::query("UPDATE servers SET icon_data_url=? WHERE id=?")
        .bind(&request.icon_data_url)
        .bind(id)
        .execute(&chat.db)
        .await
        .map_err(internal)?;
    chat.hub
        .publish(json!({"type":"channels_changed","audience":members(chat,id).await?}));
    Ok(Json(json!({"ok":true})))
}

/// Delete a private server atomically. Home is not a server record and cannot be deleted.
pub async fn delete(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(id): Path<i64>,
) -> ApiResult<Value> {
    crate::moderation::ensure_active(&user)?;
    let chat = chat(&state);
    require_owner(chat, &user, id).await?;
    let audience = members(chat, id).await?;
    let mut tx = chat.db.begin().await.map_err(internal)?;
    let channels: Vec<i64> = sqlx::query_scalar("SELECT id FROM channels WHERE server_id=?")
        .bind(id)
        .fetch_all(&mut *tx)
        .await
        .map_err(internal)?;
    sqlx::query("DELETE FROM channels WHERE server_id=?")
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(internal)?;
    sqlx::query("DELETE FROM servers WHERE id=?")
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(internal)?;
    tx.commit().await.map_err(internal)?;
    for channel in channels {
        for member in chat.hub.voice_members(channel) {
            chat.hub.set_voice(member, None);
            chat.hub.publish(json!({"type":"voice_admin","action":"kick","userId":member,"by":user.id,"audience":[member]}));
            chat.hub.publish(crate::chat::voice_event(member, None));
        }
        chat.hub
            .publish(json!({"type":"channel_delete","id":channel,"audience":audience}));
    }
    chat.hub
        .publish(json!({"type":"channels_changed","audience":audience}));
    crate::moderation::audit(
        chat,
        user.id,
        "server_delete",
        None,
        &format!("server {id}"),
    )
    .await;
    Ok(Json(json!({"ok":true})))
}

#[derive(Deserialize)]
pub struct AddMembers {
    members: Vec<i64>,
}
/// Owners may add existing accounts; this never removes current members.
pub async fn add_members(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(id): Path<i64>,
    Json(request): Json<AddMembers>,
) -> ApiResult<Value> {
    crate::moderation::ensure_active(&user)?;
    let chat = chat(&state);
    require_owner(chat, &user, id).await?;
    if request.members.is_empty() || request.members.len() > 200 {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "Choose between 1 and 200 people.",
        ));
    }
    let mut tx = chat.db.begin().await.map_err(internal)?;
    for person in request.members {
        let enabled: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM users WHERE id=? AND disabled_at IS NULL")
                .bind(person)
                .fetch_one(&mut *tx)
                .await
                .map_err(internal)?;
        if enabled == 0 {
            return Err(ApiError(
                StatusCode::BAD_REQUEST,
                "A selected account is unavailable.",
            ));
        }
        sqlx::query("INSERT OR IGNORE INTO server_members(server_id,user_id) VALUES(?,?)")
            .bind(id)
            .bind(person)
            .execute(&mut *tx)
            .await
            .map_err(internal)?;
    }
    let ids: Vec<i64> =
        sqlx::query_scalar("SELECT user_id FROM server_members WHERE server_id=? ORDER BY user_id")
            .bind(id)
            .fetch_all(&mut *tx)
            .await
            .map_err(internal)?;
    if ids.len() > 201 {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "A server can have up to 200 invited members.",
        ));
    }
    tx.commit().await.map_err(internal)?;
    chat.hub
        .publish(json!({"type":"channels_changed","audience":ids}));
    Ok(Json(json!({"memberIds":ids})))
}

pub async fn remove_member(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path((id, target)): Path<(i64, i64)>,
) -> ApiResult<Value> {
    crate::moderation::ensure_active(&user)?;
    let chat = chat(&state);
    require_owner(chat, &user, id).await?;
    if target == user.id {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "The server owner cannot be removed.",
        ));
    }
    let mut tx = chat.db.begin().await.map_err(internal)?;
    let channels: Vec<i64> = sqlx::query_scalar("SELECT id FROM channels WHERE server_id=?")
        .bind(id)
        .fetch_all(&mut *tx)
        .await
        .map_err(internal)?;
    sqlx::query("DELETE FROM server_members WHERE server_id=? AND user_id=?")
        .bind(id)
        .bind(target)
        .execute(&mut *tx)
        .await
        .map_err(internal)?;
    let ids: Vec<i64> =
        sqlx::query_scalar("SELECT user_id FROM server_members WHERE server_id=? ORDER BY user_id")
            .bind(id)
            .fetch_all(&mut *tx)
            .await
            .map_err(internal)?;
    tx.commit().await.map_err(internal)?;
    if chat
        .hub
        .voice_of(target)
        .is_some_and(|voice| channels.contains(&voice.channel_id))
    {
        chat.hub.set_voice(target, None);
        chat.hub.publish(json!({"type":"voice_admin","action":"kick","userId":target,"by":user.id,"audience":[target]}));
        chat.hub.publish(crate::chat::voice_left(target, "kicked"));
    }
    chat.calls.check.notify_one();
    for channel in channels {
        chat.hub
            .publish(json!({"type":"channel_delete","id":channel,"audience":[target]}));
    }
    let mut audience = ids.clone();
    audience.push(target);
    chat.hub
        .publish(json!({"type":"channels_changed","audience":audience}));
    Ok(Json(json!({"memberIds":ids})))
}
