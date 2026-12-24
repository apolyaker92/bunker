//! Pictures in chat: image and GIF attachments, stickers anyone can make, and
//! emoji reactions on messages.
//!
//! Chat attachments are stored as files in the media folder; sticker pictures are
//! stored in the database. Uploads are only served to signed-in people. The type of
//! every upload is decided from its first bytes, never from what the sender says
//! it is.

use std::{collections::HashMap, sync::Arc, time::Duration};

use axum::{
    Json,
    body::{Body, Bytes},
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use futures_util::StreamExt;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Row, SqlitePool};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

use crate::{
    accounts::AuthUser,
    chat::{ApiError, ApiResult, chat, internal},
    db::now_ms,
    AppState,
};

pub const MAX_STICKER_BYTES: usize = 512 * 1024;
/// Body limits leave room for the request's own framing.
pub const STICKER_BODY_LIMIT: usize = MAX_STICKER_BYTES + 4096;
const MAX_STICKERS_PER_PERSON: i64 = 40;
const MAX_REACTIONS_PER_MESSAGE: i64 = 20;

/// The picture type from its first bytes: PNG, JPEG, WebP or GIF.
pub fn sniff(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]) {
        Some("image/png")
    } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        Some("image/jpeg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if bytes.len() > 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

/// Audio and video the app can play in place, from the first bytes.
pub fn sniff_av(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() >= 12 && &bytes[4..8] == b"ftyp" {
        // M4A is audio; every other MP4-family file is treated as video.
        return Some(if &bytes[8..12] == b"M4A " {
            "audio/mp4"
        } else {
            "video/mp4"
        });
    }
    if bytes.starts_with(&[0x1a, 0x45, 0xdf, 0xa3]) {
        Some("video/webm")
    } else if bytes.starts_with(b"OggS") {
        Some("audio/ogg")
    } else if bytes.starts_with(b"ID3")
        || (bytes.len() > 1 && bytes[0] == 0xff && bytes[1] & 0xe0 == 0xe0)
    {
        Some("audio/mpeg")
    } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WAVE" {
        Some("audio/wav")
    } else if bytes.starts_with(b"fLaC") {
        Some("audio/flac")
    } else {
        None
    }
}

fn is_av(mime: &str) -> bool {
    matches!(
        mime,
        "video/mp4"
            | "video/webm"
            | "audio/mp4"
            | "audio/mpeg"
            | "audio/ogg"
            | "audio/wav"
            | "audio/flac"
    )
}

/// `Range: bytes=a-b` for a file of `total` bytes: the first and last byte to send.
fn parse_range(value: &str, total: u64) -> Option<Result<(u64, u64), ()>> {
    let spec = value.trim().strip_prefix("bytes=")?;
    let spec = spec.split(',').next()?.trim();
    let (from, to) = spec.split_once('-')?;
    if total == 0 {
        return Some(Err(()));
    }
    let range = if from.is_empty() {
        // The last n bytes.
        let n: u64 = to.parse().ok()?;
        if n == 0 {
            return Some(Err(()));
        }
        (total.saturating_sub(n), total - 1)
    } else {
        let start: u64 = from.parse().ok()?;
        let end: u64 = if to.is_empty() {
            total - 1
        } else {
            to.parse::<u64>().ok()?.min(total - 1)
        };
        (start, end)
    };
    Some(if range.0 > range.1 || range.0 >= total {
        Err(())
    } else {
        Ok(range)
    })
}

fn new_media_id() -> String {
    let mut bytes = [0u8; 16];
    rand::fill(&mut bytes);
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn too_fast() -> ApiError {
    ApiError(
        StatusCode::TOO_MANY_REQUESTS,
        "Slow down. Try again in a minute.",
    )
}

pub(crate) async fn store(
    db: &SqlitePool,
    kind: &str,
    mime: &str,
    bytes: &[u8],
    user_id: i64,
) -> Result<String, ApiError> {
    let id = new_media_id();
    sqlx::query(
        "INSERT INTO media (id, kind, mime, size, data, created_by, created_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&id)
    .bind(kind)
    .bind(mime)
    .bind(bytes.len() as i64)
    .bind(bytes)
    .bind(user_id)
    .bind(now_ms())
    .execute(db)
    .await
    .map_err(internal)?;
    Ok(id)
}

#[derive(Deserialize)]
pub struct UploadQuery {
    /// The file's own name, shown on the download card.
    name: Option<String>,
    /// An admin's approval (see `approvals`) for a file over the approval size.
    approval: Option<i64>,
}

/// A name that is safe to show and to put in a header.
pub(crate) fn clean_file_name(raw: Option<&str>) -> String {
    let last = raw.unwrap_or("").rsplit(['/', '\\']).next().unwrap_or("");
    let name: String = last
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, '"' | '<' | '>' | ':' | '|' | '?' | '*'))
        .take(120)
        .collect();
    let name = name.trim().trim_matches('.').trim();
    if name.is_empty() {
        "file".to_owned()
    } else {
        name.to_owned()
    }
}

/// `POST /api/media`: any file, as the raw request body, with no size limit
/// (unless the server sets one). It is written to disk as it arrives, so even a
/// huge file never sits in memory.
pub async fn upload(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Query(query): Query<UploadQuery>,
    body: Body,
) -> ApiResult<Value> {
    crate::moderation::ensure_active(&user)?;
    let chat = chat(&state);
    if !chat.allow(&format!("upload:{}", user.id), 30, Duration::from_secs(60)) {
        return Err(too_fast());
    }
    let limit = Some(chat.settings().max_upload).filter(|most| *most > 0);
    let name = clean_file_name(query.name.as_deref());
    let id = new_media_id();
    let storage = |error: std::io::Error| {
        eprintln!("upload storage error: {error}");
        ApiError(
            StatusCode::INSUFFICIENT_STORAGE,
            "The server could not store that file. It may be out of space.",
        )
    };
    tokio::fs::create_dir_all(&chat.media_dir)
        .await
        .map_err(storage)?;
    let part = chat.media_dir.join(format!("{id}.part"));
    let mut file = tokio::fs::File::create(&part).await.map_err(storage)?;

    // Uploads can be switched off for everyone after a surge (see `burst`).
    // Checked before an approval is claimed, so a paused upload does not
    // spend it.
    crate::burst::ensure_open(chat).await?;
    // How big this person's upload may be: over the approval size only with an
    // admin's approval (admins need none). Claiming happens here, at the
    // start; every failure path below gives the approval back.
    let (allowed, approved) = crate::approvals::allowed_size(chat, &user, query.approval).await?;
    // Admins' uploads and approved files are logged but do not count toward the surge.
    let counted = user.role != "admin" && !approved;
    let baseline = if counted && chat.settings().burst_bytes > 0 {
        crate::burst::recent_counted(chat).await?
    } else {
        0
    };
    let mut head: Vec<u8> = Vec::with_capacity(16);
    let mut size: u64 = 0;
    let mut stream = body.into_data_stream();
    let outcome: Result<(), ApiError> = async {
        while let Some(chunk) = stream.next().await {
            let chunk = chunk
                .map_err(|_| ApiError(StatusCode::BAD_REQUEST, "The upload was interrupted."))?;
            if head.len() < 16 {
                let take = (16 - head.len()).min(chunk.len());
                head.extend_from_slice(&chunk[..take]);
            }
            size += chunk.len() as u64;
            if counted && chat.settings().burst_bytes > 0 && baseline + size >= chat.settings().burst_bytes {
                crate::burst::trip(chat, &crate::burst::burst_reason(chat)).await;
                return Err(crate::burst::paused_error());
            }
            if size > allowed {
                return Err(ApiError(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "Files this big need an admin's approval first.",
                ));
            }
            if limit.is_some_and(|limit| size > limit) {
                return Err(ApiError(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "That file is bigger than this server allows.",
                ));
            }
            file.write_all(&chunk).await.map_err(storage)?;
        }
        file.flush().await.map_err(storage)?;
        Ok(())
    }
    .await;
    drop(file);
    if let Err(error) = outcome {
        if approved && let Some(id) = query.approval {
            crate::approvals::release(chat, id, user.id).await;
        }
        let _ = tokio::fs::remove_file(&part).await;
        return Err(error);
    }
    if size == 0 {
        if approved && let Some(id) = query.approval {
            crate::approvals::release(chat, id, user.id).await;
        }
        let _ = tokio::fs::remove_file(&part).await;
        return Err(ApiError(StatusCode::BAD_REQUEST, "That file is empty."));
    }
    // Pictures are recognised by their first bytes; everything else is just a file.
    let mime = sniff(&head)
        .or_else(|| sniff_av(&head))
        .unwrap_or("application/octet-stream");
    if let Err(error) = tokio::fs::rename(&part, chat.media_dir.join(&id)).await {
        if approved && let Some(id) = query.approval {
            crate::approvals::release(chat, id, user.id).await;
        }
        return Err(storage(error));
    }
    let stored = sqlx::query(
        "INSERT INTO media (id, kind, mime, size, data, created_by, created_at, on_disk, name) \
         VALUES (?, 'attachment', ?, ?, x'', ?, ?, 1, ?)",
    )
    .bind(&id)
    .bind(mime)
    .bind(size as i64)
    .bind(user.id)
    .bind(now_ms())
    .bind(&name)
    .execute(&chat.db)
    .await
    .map_err(|error| {
        let path = chat.media_dir.join(&id);
        tokio::spawn(async move {
            let _ = tokio::fs::remove_file(path).await;
        });
        internal(error)
    });
    if let Err(error) = stored {
        if approved && let Some(id) = query.approval {
            crate::approvals::release(chat, id, user.id).await;
        }
        return Err(error);
    }
    // The approval was already claimed at the start (see above).
    crate::burst::record_upload(chat, &user, &name, size, counted, approved, baseline).await;
    Ok(Json(
        json!({ "id": id, "mime": mime, "size": size, "name": name }),
    ))
}

/// Percent-encodes a name for `filename*=UTF-8''...`.
fn encode_name(name: &str) -> String {
    name.bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                (byte as char).to_string()
            }
            other => format!("%{other:02X}"),
        })
        .collect()
}

/// `GET /api/media/{id}`: the file itself. Pictures, and audio and video the app
/// plays in place (with `Range` support, so seeking works), are shown inline;
/// anything else is always a download, never opened by the app. Cached for good,
/// since a file never changes under its id.
pub async fn fetch(
    State(state): State<Arc<AppState>>,
    _user: AuthUser,
    Path(id): Path<String>,
    request_headers: HeaderMap,
) -> Result<Response, ApiError> {
    let chat = chat(&state);
    let missing = || ApiError(StatusCode::NOT_FOUND, "No such file.");
    if id.len() != 32 || !id.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(missing());
    }
    let row = sqlx::query(
        "SELECT mime, on_disk, name, size FROM media WHERE id = ?",
    )
    .bind(&id)
    .fetch_optional(&chat.db)
    .await
    .map_err(internal)?
    .ok_or_else(missing)?;
    let mime = row.get::<String, _>("mime");
    let is_picture = mime.starts_with("image/");
    let playable = is_av(&mime);
    let inline = is_picture || playable;
    let disposition = if inline {
        "inline".to_owned()
    } else {
        let name = clean_file_name(row.get::<Option<String>, _>("name").as_deref());
        let plain: String = name
            .chars()
            .map(|c| if c.is_ascii() && c != '\\' { c } else { '_' })
            .collect();
        format!(
            "attachment; filename=\"{plain}\"; filename*=UTF-8''{}",
            encode_name(&name)
        )
    };
    let content_type = if inline {
        mime
    } else {
        "application/octet-stream".to_owned()
    };
    let total: u64 = if row.get::<i64, _>("on_disk") != 0 {
        let file = tokio::fs::File::open(chat.media_dir.join(&id))
            .await
            .map_err(|_| missing())?;
        file.metadata().await.map(|meta| meta.len()).unwrap_or(0)
    } else {
        sqlx::query("SELECT length(data) AS n FROM media WHERE id = ?")
            .bind(&id)
            .fetch_one(&chat.db)
            .await
            .map_err(internal)?
            .get::<i64, _>("n")
            .max(0) as u64
    };
    // A player asks for pieces; only audio and video are served that way.
    let range = if playable {
        request_headers
            .get(header::RANGE)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| parse_range(value, total))
    } else {
        None
    };
    let (status, first, length) = match range {
        Some(Ok((from, to))) => (StatusCode::PARTIAL_CONTENT, from, to - from + 1),
        Some(Err(())) => {
            return Ok((
                StatusCode::RANGE_NOT_SATISFIABLE,
                [(header::CONTENT_RANGE, format!("bytes */{total}"))],
            )
                .into_response());
        }
        None => (StatusCode::OK, 0, total),
    };
    let mut builder = Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, content_type)
        .header(header::CONTENT_DISPOSITION, disposition)
        .header(
            header::CACHE_CONTROL,
            "private, max-age=31536000, immutable",
        )
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(header::CONTENT_LENGTH, length.to_string());
    if playable {
        builder = builder
            .header(header::ACCEPT_RANGES, "bytes")
            .header(header::CONTENT_SECURITY_POLICY, "sandbox");
    }
    if status == StatusCode::PARTIAL_CONTENT {
        builder = builder.header(
            header::CONTENT_RANGE,
            format!("bytes {first}-{}/{total}", first + length - 1),
        );
    }
    let body = if row.get::<i64, _>("on_disk") != 0 {
        let mut file = tokio::fs::File::open(chat.media_dir.join(&id))
            .await
            .map_err(|_| missing())?;
        if first > 0 {
            file.seek(std::io::SeekFrom::Start(first))
                .await
                .map_err(|_| missing())?;
        }
        Body::from_stream(tokio_util::io::ReaderStream::new(file.take(length)))
    } else {
        let data = sqlx::query("SELECT data FROM media WHERE id = ?")
            .bind(&id)
            .fetch_one(&chat.db)
            .await
            .map_err(internal)?
            .get::<Vec<u8>, _>("data");
        let end = (first + length).min(data.len() as u64) as usize;
        Body::from(data[(first as usize).min(end)..end].to_vec())
    };
    builder.body(body).map_err(|_| missing())
}

// --------------------------------------------------------------- stickers

fn sticker_json(row: &sqlx::sqlite::SqliteRow) -> Value {
    json!({
        "id": row.get::<i64, _>("id"),
        "name": row.get::<String, _>("name"),
        "mediaId": row.get::<String, _>("media_id"),
        "createdBy": row.get::<i64, _>("created_by"),
        "favorite": row.try_get::<i64, _>("favorite").unwrap_or(0) != 0,
    })
}

const STICKER_SELECT: &str = "SELECT id, name, media_id, created_by, \
     EXISTS (SELECT 1 FROM sticker_favorites f WHERE f.sticker_id = stickers.id) AS favorite \
     FROM stickers";

/// `GET /api/stickers`: every sticker anyone made, newest last.
pub async fn list_stickers(
    State(state): State<Arc<AppState>>,
    _user: AuthUser,
) -> ApiResult<Value> {
    let chat = chat(&state);
    let rows = sqlx::query(&format!(
        "{STICKER_SELECT} WHERE deleted_at IS NULL ORDER BY id"
    ))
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

/// `POST /api/stickers?name=...`: make a sticker from the picture in the body.
/// Anyone can; each person can have a limited number.
pub async fn create_sticker(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Query(query): Query<StickerQuery>,
    body: Bytes,
) -> ApiResult<Value> {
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
    let mine = sqlx::query(
        "SELECT COUNT(*) AS n FROM stickers WHERE created_by = ? AND deleted_at IS NULL",
    )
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
    let done = sqlx::query(
        "INSERT INTO stickers (name, media_id, created_by, created_at) VALUES (?, ?, ?, ?)",
    )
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
    chat.hub
        .publish(json!({ "type": "sticker", "sticker": sticker }));
    Ok(Json(sticker))
}

#[derive(Deserialize)]
pub struct FavoriteRequest {
    on: bool,
}

/// `PUT /api/stickers/{id}/favorite`: star or unstar a sticker for the whole
/// server (anyone can, and everyone sees it on the Server favorites tab).
pub async fn favorite_sticker(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(id): Path<i64>,
    Json(request): Json<FavoriteRequest>,
) -> ApiResult<Value> {
    crate::moderation::ensure_active(&user)?;
    let chat = chat(&state);
    sqlx::query("SELECT 1 FROM stickers WHERE id = ? AND deleted_at IS NULL")
        .bind(id)
        .fetch_optional(&chat.db)
        .await
        .map_err(internal)?
        .ok_or(ApiError(StatusCode::NOT_FOUND, "No such sticker."))?;
    if request.on {
        sqlx::query(
            "INSERT OR IGNORE INTO sticker_favorites (sticker_id, user_id, created_at) VALUES (?, ?, ?)",
        )
        .bind(id)
        .bind(user.id)
        .bind(now_ms())
        .execute(&chat.db)
        .await
        .map_err(internal)?;
    } else {
        sqlx::query("DELETE FROM sticker_favorites WHERE sticker_id = ?")
            .bind(id)
            .execute(&chat.db)
            .await
            .map_err(internal)?;
    }
    chat.hub
        .publish(json!({ "type": "sticker_favorite", "id": id, "favorite": request.on }));
    Ok(Json(json!({ "ok": true })))
}

/// `DELETE /api/stickers/{id}`: the maker or an admin takes a sticker out of the
/// picker. Messages that already used it keep showing it.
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
    chat.hub
        .publish(json!({ "type": "sticker_delete", "id": id }));
    Ok(Json(json!({ "ok": true })))
}

// -------------------------------------------------------------- reactions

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

/// `gif:<id>` reacts with a GIF; the id is a media id (32 lowercase hex digits).
pub(crate) fn gif_reaction_id(emoji: &str) -> Option<&str> {
    media_reaction_id(emoji, "gif:")
}

/// `stk:<id>` reacts with a sticker, by its picture's media id, so the reaction
/// keeps showing if the sticker is deleted later.
fn sticker_reaction_id(emoji: &str) -> Option<&str> {
    media_reaction_id(emoji, "stk:")
}

/// `emo:<id>` reacts with an emoji someone made, also by its picture's media id.
fn custom_reaction_id(emoji: &str) -> Option<&str> {
    media_reaction_id(emoji, "emo:")
}

fn media_reaction_id<'a>(emoji: &'a str, prefix: &str) -> Option<&'a str> {
    let id = emoji.strip_prefix(prefix)?;
    (id.len() == 32
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
    .then_some(id)
}

#[derive(Deserialize)]
pub struct ReactionRequest {
    emoji: String,
    on: bool,
}

/// `PUT /api/messages/{id}/reaction`: add or remove my reaction.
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
        return Err(ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            "You are reacting too fast.",
        ));
    }
    let message =
        sqlx::query("SELECT channel_id FROM messages WHERE id = ? AND deleted_at IS NULL")
            .bind(message_id)
            .fetch_optional(&chat.db)
            .await
            .map_err(internal)?
            .ok_or(ApiError(StatusCode::NOT_FOUND, "No such message."))?;
    let channel_id = message.get::<i64, _>("channel_id");
    let channel = crate::access::ensure_read(chat, &user, channel_id).await?;
    crate::pins::ensure_may_touch(&channel, &user)?;

    // A GIF reaction names a GIF that is already on the server: one you uploaded
    // for it, one in a message, or one in the shared list.
    if let (Some(media_id), true) = (gif, request.on) {
        let row = sqlx::query(
            "SELECT created_by FROM media WHERE id = ? AND kind = 'attachment' \
             AND mime = 'image/gif'",
        )
        .bind(media_id)
        .fetch_optional(&chat.db)
        .await
        .map_err(internal)?
        .ok_or(ApiError(
            StatusCode::BAD_REQUEST,
            "That GIF cannot be used.",
        ))?;
        let mut allowed = row.get::<i64, _>("created_by") == user.id;
        if !allowed {
            allowed = sqlx::query(
                "SELECT 1 FROM messages WHERE attachment_id = ?1 AND deleted_at IS NULL \
                 UNION SELECT 1 FROM gif_favorites WHERE media_id = ?1 \
                 UNION SELECT 1 FROM reactions WHERE emoji = 'gif:' || ?1 LIMIT 1",
            )
            .bind(media_id)
            .fetch_optional(&chat.db)
            .await
            .map_err(internal)?
            .is_some();
        }
        if !allowed {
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
        let kinds = sqlx::query(
            "SELECT COUNT(DISTINCT emoji) AS n FROM reactions WHERE message_id = ? AND emoji != ?",
        )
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

/// Adds each message's reactions to its JSON, in the order they were first used.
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
