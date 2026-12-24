//! Reading, sending, changing and searching messages.

use crate::chat::chat;
use crate::error::ApiError;
use crate::error::ApiResult;
use crate::error::internal;
use crate::{AppState, accounts::AuthUser, db::now_ms};
use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use serde::Deserialize;
use serde_json::json;
use sqlx::{Row, sqlite::SqliteRow};
use std::{sync::Arc, time::Duration};

pub const MAX_MESSAGE_CHARS: usize = 4000;

const HISTORY_DEFAULT: i64 = 50;

const HISTORY_MAX: i64 = 100;

fn message_json(row: &SqliteRow) -> serde_json::Value {
    json!({
        "id": row.get::<i64, _>("id"),
        "channelId": row.get::<i64, _>("channel_id"),
        "content": row.get::<String, _>("content"),
        "createdAt": row.get::<i64, _>("created_at"),
        "author": {
            "id": row.get::<i64, _>("uid"),
            "username": row.get::<String, _>("username"),
            "displayName": row.get::<String, _>("display_name"),
            "avatarAt": row.get::<Option<i64>, _>("avatar_at"),
        },
        "sticker": row.get::<Option<i64>, _>("sticker_id").map(|id| json!({
            "id": id,
            "name": row.get::<Option<String>, _>("sticker_name"),
            "mediaId": row.get::<Option<String>, _>("sticker_media"),
        })),
        "attachment": row.get::<Option<String>, _>("attachment_id").map(|id| json!({
            "id": id,
            "mime": row.get::<Option<String>, _>("attachment_mime"),
            "size": row.get::<Option<i64>, _>("attachment_size"),
            "name": row.get::<Option<String>, _>("attachment_name"),
        })),
        "reactions": [],
        "editedAt": row.get::<Option<i64>, _>("edited_at"),
        "replyTo": row.get::<Option<i64>, _>("reply_to").map(|id| {
            let deleted = row.get::<Option<i64>, _>("reply_deleted").is_some()
                || row.get::<Option<String>, _>("reply_author").is_none();
            let text = row.get::<Option<String>, _>("reply_content").unwrap_or_default();
            json!({
                "id": id,
                "deleted": deleted,
                "author": row.get::<Option<String>, _>("reply_author"),
                "content": if deleted { String::new() } else { text.chars().take(120).collect::<String>() },
                "hasMedia": !deleted && (row.get::<Option<String>, _>("reply_media").is_some()
                    || row.get::<Option<i64>, _>("reply_sticker").is_some()),
            })
        }),
    })
}

const MESSAGE_SELECT: &str = "SELECT m.id, m.channel_id, m.content, m.created_at, \
     u.id AS uid, u.username, u.display_name, u.avatar_at, \
     m.sticker_id, s.name AS sticker_name, s.media_id AS sticker_media, \
     m.attachment_id, a.mime AS attachment_mime, a.size AS attachment_size, \
     a.name AS attachment_name, m.edited_at, m.reply_to, \
     r.content AS reply_content, r.deleted_at AS reply_deleted, \
     r.attachment_id AS reply_media, r.sticker_id AS reply_sticker, \
     ru.display_name AS reply_author \
     FROM messages m JOIN users u ON u.id = m.user_id \
     LEFT JOIN stickers s ON s.id = m.sticker_id \
     LEFT JOIN media a ON a.id = m.attachment_id \
     LEFT JOIN messages r ON r.id = m.reply_to \
     LEFT JOIN users ru ON ru.id = r.user_id";

#[derive(Deserialize)]
pub struct HistoryQuery {
    before: Option<i64>,
    after: Option<i64>,
    limit: Option<i64>,
}

/// Without parameters: the newest messages. `before=id`: the page of older ones.
/// `after=id`: everything newer (used to catch up after a reconnect).
pub async fn history(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(channel_id): Path<i64>,
    Query(query): Query<HistoryQuery>,
) -> ApiResult<serde_json::Value> {
    let chat = chat(&state);
    crate::access::ensure_text(chat, &user, channel_id).await?;
    let limit = query.limit.unwrap_or(HISTORY_DEFAULT).clamp(1, HISTORY_MAX);

    let (rows, has_more) = if let Some(after) = query.after {
        let rows = sqlx::query(&format!(
            "{MESSAGE_SELECT} WHERE m.channel_id = ? AND m.id > ? AND m.deleted_at IS NULL \
             ORDER BY m.id ASC LIMIT ?"
        ))
        .bind(channel_id)
        .bind(after)
        .bind(limit + 1)
        .fetch_all(&chat.db)
        .await
        .map_err(internal)?;
        let more = rows.len() as i64 > limit;
        (rows.into_iter().take(limit as usize).collect::<Vec<_>>(), more)
    } else {
        let before = query.before.unwrap_or(i64::MAX);
        let mut rows = sqlx::query(&format!(
            "{MESSAGE_SELECT} WHERE m.channel_id = ? AND m.id < ? AND m.deleted_at IS NULL \
             ORDER BY m.id DESC LIMIT ?"
        ))
        .bind(channel_id)
        .bind(before)
        .bind(limit + 1)
        .fetch_all(&chat.db)
        .await
        .map_err(internal)?;
        let more = rows.len() as i64 > limit;
        rows.truncate(limit as usize);
        rows.reverse();
        (rows, more)
    };
    let mut messages: Vec<_> = rows.iter().map(message_json).collect();
    crate::polls::attach(&chat.db, &mut messages).await?;
    crate::reactions::attach_reactions(&chat.db, &mut messages).await?;
    Ok(Json(json!({ "messages": messages, "hasMore": has_more })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewMessage {
    content: Option<String>,
    sticker_id: Option<i64>,
    attachment_id: Option<String>,
    reply_to: Option<i64>,
    poll: Option<crate::polls::NewPoll>,
    /// Made up by the app. The same one again is the same message, sent again because the answer got lost.
    nonce: Option<String>,
}

pub(crate) async fn load_message(db: &sqlx::SqlitePool, id: i64) -> Result<serde_json::Value, ApiError> {
    let row = sqlx::query(&format!("{MESSAGE_SELECT} WHERE m.id = ?"))
        .bind(id)
        .fetch_one(db)
        .await
        .map_err(internal)?;
    let mut messages = [message_json(&row)];
    crate::polls::attach(db, &mut messages).await?;
    let [message] = messages;
    Ok(message)
}

fn clean_content(raw: &str) -> Option<String> {
    let text = raw.trim();
    let allowed = |c: char| !c.is_control() || c == '\n' || c == '\t';
    (text.chars().count() <= MAX_MESSAGE_CHARS && text.chars().all(allowed)).then(|| text.to_owned())
}

pub async fn send(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(channel_id): Path<i64>,
    Json(request): Json<NewMessage>,
) -> ApiResult<serde_json::Value> {
    crate::moderation::ensure_active(&user)?;
    let chat = chat(&state);
    let Some(content) = clean_content(request.content.as_deref().unwrap_or("")) else {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "A message is up to 4000 characters of text.",
        ));
    };
    if request.sticker_id.is_some() && request.attachment_id.is_some() {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "Send a sticker or a picture, not both.",
        ));
    }
    if request.sticker_id.is_some() && !content.is_empty() {
        return Err(ApiError(StatusCode::BAD_REQUEST, "A sticker is sent on its own."));
    }
    if content.is_empty() && request.sticker_id.is_none() && request.attachment_id.is_none() {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "A message needs text, a picture or a sticker.",
        ));
    }
    if request.nonce.as_ref().is_some_and(|n| n.is_empty() || n.len() > 64) {
        return Err(ApiError(StatusCode::BAD_REQUEST, "A nonce is 1 to 64 characters."));
    }
    if let Some(poll) = &request.poll {
        poll.choices()?;
        if content.is_empty() || request.sticker_id.is_some() || request.attachment_id.is_some() {
            return Err(ApiError(
                StatusCode::BAD_REQUEST,
                "A poll is a question and its choices, nothing else.",
            ));
        }
    }
    if !chat.allow(&format!("send:{}", user.id), 10, Duration::from_secs(10)) {
        return Err(ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            "You are sending messages too fast.",
        ));
    }
    let channel_info = crate::access::ensure_text(chat, &user, channel_id).await?;
    if channel_info.readonly && user.role != "admin" {
        return Err(ApiError(StatusCode::FORBIDDEN, "Only admins can post in this channel."));
    }
    let sent_before = || async {
        sqlx::query_scalar::<_, i64>("SELECT id FROM messages WHERE channel_id = ? AND user_id = ? AND nonce = ?")
            .bind(channel_id)
            .bind(user.id)
            .bind(&request.nonce)
            .fetch_optional(&chat.db)
            .await
            .map_err(internal)
    };
    if let Some(id) = sent_before().await? {
        return Ok(Json(load_message(&chat.db, id).await?));
    }
    if let Some(id) = request.sticker_id {
        let found = sqlx::query("SELECT 1 FROM stickers WHERE id = ? AND deleted_at IS NULL")
            .bind(id)
            .fetch_optional(&chat.db)
            .await
            .map_err(internal)?;
        if found.is_none() {
            return Err(ApiError(StatusCode::BAD_REQUEST, "No such sticker."));
        }
    }
    if let Some(id) = &request.attachment_id {
        // Your own upload, or one you can open (so a GIF someone shared can be
        // sent again from the GIF browser).
        let found = sqlx::query("SELECT 1 FROM media WHERE id = ? AND kind = 'attachment'")
            .bind(id)
            .fetch_optional(&chat.db)
            .await
            .map_err(internal)?;
        if found.is_none() || !crate::access::may_open(chat, &user, id).await? {
            return Err(ApiError(StatusCode::BAD_REQUEST, "No such attachment."));
        }
    }
    if let Some(reply) = request.reply_to {
        let found = sqlx::query("SELECT 1 FROM messages WHERE id = ? AND channel_id = ? AND deleted_at IS NULL")
            .bind(reply)
            .bind(channel_id)
            .fetch_optional(&chat.db)
            .await
            .map_err(internal)?;
        if found.is_none() {
            return Err(ApiError(
                StatusCode::BAD_REQUEST,
                "That message is gone, so it cannot be replied to.",
            ));
        }
    }
    let mut tx = chat.db.begin().await.map_err(internal)?;
    let done = sqlx::query(
        "INSERT INTO messages (channel_id, user_id, content, created_at, sticker_id, attachment_id, reply_to, nonce) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT DO NOTHING",
    )
    .bind(channel_id)
    .bind(user.id)
    .bind(&content)
    .bind(now_ms())
    .bind(request.sticker_id)
    .bind(&request.attachment_id)
    .bind(request.reply_to)
    .bind(&request.nonce)
    .execute(&mut *tx)
    .await
    .map_err(internal)?;
    if done.rows_affected() == 0 {
        // Both came at the same moment, and the other one was first
        drop(tx);
        let id = sent_before().await?.ok_or_else(|| internal(sqlx::Error::RowNotFound))?;
        return Ok(Json(load_message(&chat.db, id).await?));
    }
    if let Some(poll) = &request.poll {
        poll.save(&mut *tx, done.last_insert_rowid()).await?;
    }
    tx.commit().await.map_err(internal)?;
    let message = load_message(&chat.db, done.last_insert_rowid()).await?;
    crate::access::publish(chat, channel_id, json!({ "type": "message", "message": message })).await;
    Ok(Json(message))
}

pub async fn delete_message(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(message_id): Path<i64>,
) -> ApiResult<serde_json::Value> {
    let chat = chat(&state);
    let found = sqlx::query("SELECT user_id, channel_id FROM messages WHERE id = ? AND deleted_at IS NULL")
        .bind(message_id)
        .fetch_optional(&chat.db)
        .await
        .map_err(internal)?
        .ok_or(ApiError(StatusCode::NOT_FOUND, "No such message."))?;
    let author: i64 = found.get("user_id");
    let channel_id: i64 = found.get("channel_id");
    let channel = crate::access::ensure_read(chat, &user, channel_id).await;
    if author != user.id {
        channel?;
    } else if let Ok(channel) = &channel {
        crate::pins::ensure_may_touch(channel, &user)?;
    }
    if author != user.id && user.role != "admin" {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "You can only delete your own messages.",
        ));
    }
    sqlx::query("UPDATE messages SET deleted_at = ? WHERE id = ?")
        .bind(now_ms())
        .bind(message_id)
        .execute(&chat.db)
        .await
        .map_err(internal)?;
    crate::access::publish(
        chat,
        channel_id,
        json!({
            "type": "message_delete", "channelId": channel_id, "id": message_id,
        }),
    )
    .await;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadMarker {
    message_id: i64,
}

pub async fn mark_read(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(channel_id): Path<i64>,
    Json(request): Json<ReadMarker>,
) -> ApiResult<serde_json::Value> {
    let chat = chat(&state);
    if !chat.allow(&format!("read:{}", user.id), 60, Duration::from_secs(10)) {
        return Err(crate::media::too_fast());
    }
    crate::access::ensure_read(chat, &user, channel_id).await?;
    // No further than the newest message, and only forwards
    sqlx::query(
        "INSERT INTO read_state (user_id, channel_id, last_read_id) \
         VALUES (?1, ?2, MIN(?3, (SELECT COALESCE(MAX(id), 0) FROM messages WHERE channel_id = ?2))) \
         ON CONFLICT(user_id, channel_id) DO UPDATE SET last_read_id = MAX(last_read_id, excluded.last_read_id)",
    )
    .bind(user.id)
    .bind(channel_id)
    .bind(request.message_id.max(0))
    .execute(&chat.db)
    .await
    .map_err(internal)?;
    chat.hub.publish(json!({
        "type": "read", "channelId": channel_id, "messageId": request.message_id, "audience": [user.id],
    }));
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
pub struct EditMessage {
    content: String,
}

pub async fn edit_message(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(message_id): Path<i64>,
    Json(request): Json<EditMessage>,
) -> ApiResult<serde_json::Value> {
    crate::moderation::ensure_active(&user)?;
    let chat = chat(&state);
    let Some(content) = clean_content(&request.content) else {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "A message is up to 4000 characters of text.",
        ));
    };
    let found = sqlx::query(
        "SELECT user_id, channel_id, sticker_id, attachment_id FROM messages \
         WHERE id = ? AND deleted_at IS NULL",
    )
    .bind(message_id)
    .fetch_optional(&chat.db)
    .await
    .map_err(internal)?
    .ok_or(ApiError(StatusCode::NOT_FOUND, "No such message."))?;
    if found.get::<i64, _>("user_id") != user.id {
        return Err(ApiError(StatusCode::FORBIDDEN, "You can only edit your own messages."));
    }
    // Someone taken out of a private channel or server cannot keep rewriting what they
    // said there: everyone still in it would see the changes.
    let channel = crate::access::ensure_read(chat, &user, found.get::<i64, _>("channel_id")).await?;
    crate::pins::ensure_may_touch(&channel, &user)?;
    let is_poll = sqlx::query("SELECT 1 FROM polls WHERE message_id = ?")
        .bind(message_id)
        .fetch_optional(&chat.db)
        .await
        .map_err(internal)?
        .is_some();
    if is_poll {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "A poll's question cannot be changed. Delete it instead.",
        ));
    }
    if found.get::<Option<i64>, _>("sticker_id").is_some() {
        return Err(ApiError(StatusCode::BAD_REQUEST, "A sticker has no text to edit."));
    }
    if content.is_empty() && found.get::<Option<String>, _>("attachment_id").is_none() {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "A message needs some text. Delete it instead.",
        ));
    }
    if !chat.allow(&format!("edit:{}", user.id), 10, Duration::from_secs(10)) {
        return Err(ApiError(StatusCode::TOO_MANY_REQUESTS, "You are editing too fast."));
    }
    let at = now_ms();
    sqlx::query("UPDATE messages SET content = ?, edited_at = ? WHERE id = ?")
        .bind(&content)
        .bind(at)
        .bind(message_id)
        .execute(&chat.db)
        .await
        .map_err(internal)?;
    crate::access::publish(
        chat,
        found.get::<i64, _>("channel_id"),
        json!({
            "type": "message_edit", "channelId": found.get::<i64, _>("channel_id"),
            "id": message_id, "content": content, "editedAt": at,
        }),
    )
    .await;
    Ok(Json(json!({ "ok": true, "content": content, "editedAt": at })))
}

#[derive(Deserialize)]
pub struct SearchQuery {
    q: String,
    channel: Option<i64>,
    limit: Option<i64>,
}

pub async fn search(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Query(query): Query<SearchQuery>,
) -> ApiResult<serde_json::Value> {
    let chat = chat(&state);
    // A leading-% LIKE cannot use an index, so each search scans the table;
    // keep it occasional like the other expensive lookups.
    if !chat.allow(&format!("search:{}", user.id), 30, std::time::Duration::from_secs(60)) {
        return Err(ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            "Searching too fast. Try again in a moment.",
        ));
    }
    let words: Vec<String> = query
        .q
        .split_whitespace()
        .take(6)
        .map(|word| word.chars().take(60).collect())
        .collect();
    if words.is_empty() {
        return Ok(Json(json!({ "messages": [] })));
    }
    // Every word must appear; % _ and \ in the words are matched literally.
    let mut sql = format!(
        "{MESSAGE_SELECT} WHERE m.deleted_at IS NULL AND c.kind = 'text' \
         AND (c.server_id IS NULL OR EXISTS (SELECT 1 FROM server_members sm WHERE sm.server_id = c.server_id AND sm.user_id = ?)) \
         AND ((c.server_id IS NOT NULL) OR (c.private = 0 AND c.dm = 0) \
              OR EXISTS (SELECT 1 FROM channel_members cm WHERE cm.channel_id = c.id AND cm.user_id = ?) \
              OR (c.dm = 0 AND ? = 1))"
    );
    sql = sql.replace(
        "FROM messages m JOIN users u ON u.id = m.user_id",
        "FROM messages m JOIN channels c ON c.id = m.channel_id JOIN users u ON u.id = m.user_id",
    );
    for _ in &words {
        sql.push_str(" AND m.content LIKE ? ESCAPE '\\'");
    }
    if query.channel.is_some() {
        sql.push_str(" AND m.channel_id = ?");
    }
    sql.push_str(" ORDER BY m.id DESC LIMIT ?");
    let mut statement = sqlx::query(&sql)
        .bind(user.id)
        .bind(user.id)
        .bind(i64::from(user.role == "admin"));
    for word in &words {
        let escaped = word.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_");
        statement = statement.bind(format!("%{escaped}%"));
    }
    if let Some(channel) = query.channel {
        statement = statement.bind(channel);
    }
    let rows = statement
        .bind(query.limit.unwrap_or(40).clamp(1, 100))
        .fetch_all(&chat.db)
        .await
        .map_err(internal)?;
    let mut messages: Vec<_> = rows.iter().map(message_json).collect();
    crate::polls::attach(&chat.db, &mut messages).await?;
    Ok(Json(json!({ "messages": messages })))
}

#[cfg(test)]
mod edit_access_tests {
    use super::*;
    use crate::chat::Chat;

    fn user(id: i64) -> AuthUser {
        AuthUser {
            id,
            username: format!("user{id}"),
            display_name: format!("User {id}"),
            role: "member".into(),
            avatar_at: None,
            session: "test".into(),
            timeout_until: None,
            owner: false,
        }
    }

    async fn edit(state: &Arc<AppState>, who: i64, text: &str) -> StatusCode {
        match edit_message(
            State(state.clone()),
            user(who),
            Path(1),
            Json(EditMessage { content: text.into() }),
        )
        .await
        {
            Ok(_) => StatusCode::OK,
            Err(ApiError(status, _)) => status,
        }
    }

    #[tokio::test]
    async fn someone_removed_from_a_server_cannot_edit_what_they_said_there() {
        let db = crate::db::open_memory().await.unwrap();
        for sql in [
            "INSERT INTO users(id,username,display_name,password_hash,role,created_at) VALUES (1,'alice','Alice','x','member',0),(2,'bob','Bob','x','member',0)",
            "INSERT INTO servers(id,name,owner_id,created_at) VALUES (1,'Friends',1,0)",
            "INSERT INTO server_members(server_id,user_id) VALUES (1,1),(1,2)",
            "INSERT INTO channels(id,name,created_at,server_id) VALUES (900,'s1-general',0,1)",
            "INSERT INTO messages(id,channel_id,user_id,content,created_at) VALUES (1,900,2,'hello',0)",
        ] {
            sqlx::query(sql).execute(&db).await.unwrap();
        }
        let chat = Arc::new(Chat::new(db, "code".into()));
        let state = Arc::new(AppState { chat: chat.clone() });
        assert_eq!(edit(&state, 2, "hello again").await, StatusCode::OK);
        sqlx::query("DELETE FROM server_members WHERE server_id=1 AND user_id=2")
            .execute(&chat.db)
            .await
            .unwrap();
        assert_ne!(edit(&state, 2, "rewritten").await, StatusCode::OK);
        let content: String = sqlx::query_scalar("SELECT content FROM messages WHERE id=1")
            .fetch_one(&chat.db)
            .await
            .unwrap();
        assert_eq!(content, "hello again");
    }
}
