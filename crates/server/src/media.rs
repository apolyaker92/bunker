//! Attachments. They are files in the media folder, and only people who can see where one was posted get it.
//! A file's type comes from its first bytes, never from what the sender says it is.

use crate::{
    AppState,
    accounts::AuthUser,
    chat::chat,
    db::now_ms,
    error::{ApiError, ApiResult, internal},
};
use axum::{
    Json,
    body::Body,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use futures_util::StreamExt;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Row, SqlitePool};
use std::{sync::Arc, time::Duration};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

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

pub fn sniff_av(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() >= 12 && &bytes[4..8] == b"ftyp" {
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
    } else if bytes.starts_with(b"ID3") || (bytes.len() > 1 && bytes[0] == 0xff && bytes[1] & 0xe0 == 0xe0) {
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
        "video/mp4" | "video/webm" | "audio/mp4" | "audio/mpeg" | "audio/ogg" | "audio/wav" | "audio/flac"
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

pub(crate) fn too_fast() -> ApiError {
    ApiError(StatusCode::TOO_MANY_REQUESTS, "Slow down. Try again in a minute.")
}

/// Making and deleting stickers and emoji all day would fill the database, because pictures stay for a day.
pub(crate) fn ensure_few_pictures(chat: &crate::chat::Chat, user_id: i64) -> Result<(), ApiError> {
    if chat.allow(&format!("pictures:{user_id}"), 300, Duration::from_secs(24 * 60 * 60)) {
        Ok(())
    } else {
        Err(ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            "You have made a lot of pictures today. Go on tomorrow.",
        ))
    }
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
    name: Option<String>,
}

/// An upload that is not done. Dropping it removes what there is of it, also when the sender hung up.
struct Part(std::path::PathBuf);

impl Drop for Part {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

pub(crate) fn clean_file_name(raw: Option<&str>) -> String {
    let last = raw.unwrap_or("").rsplit(['/', '\\']).next().unwrap_or("");
    let name: String = last
        .chars()
        .filter(|c| {
            !c.is_control() && !crate::accounts::turns_text(*c) && !matches!(c, '"' | '<' | '>' | ':' | '|' | '?' | '*')
        })
        .take(120)
        .collect();
    let name = name.trim().trim_matches('.').trim();
    if name.is_empty() {
        "file".to_owned()
    } else {
        name.to_owned()
    }
}

/// The body is written to disk as it arrives, so a huge file never sits in memory.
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
    tokio::fs::create_dir_all(&chat.media_dir).await.map_err(storage)?;
    crate::burst::ensure_open(chat).await?;
    // Admins' uploads are logged but do not count toward the surge.
    let mut counted = crate::burst::Counted::start(chat, user.role != "admin").await?;
    let part = Part(chat.media_dir.join(format!("{id}.part")));
    let mut file = tokio::fs::File::create(&part.0).await.map_err(storage)?;
    let mut head: Vec<u8> = Vec::with_capacity(16);
    let mut size: u64 = 0;
    let mut stream = body.into_data_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|_| ApiError(StatusCode::BAD_REQUEST, "The upload was interrupted."))?;
        if head.len() < 16 {
            let take = (16 - head.len()).min(chunk.len());
            head.extend_from_slice(&chunk[..take]);
        }
        size += chunk.len() as u64;
        let surge = chat.settings().burst_bytes;
        if limit.is_some_and(|limit| size > limit) || (user.role != "admin" && surge > 0 && size >= surge) {
            return Err(ApiError(
                StatusCode::PAYLOAD_TOO_LARGE,
                "That file is bigger than this server allows.",
            ));
        }
        if surge > 0 && counted.add(chunk.len()) >= surge {
            crate::burst::trip(chat, &crate::burst::burst_reason(chat)).await;
            return Err(crate::burst::paused_error());
        }
        file.write_all(&chunk).await.map_err(storage)?;
    }
    file.flush().await.map_err(storage)?;
    drop(file);
    if size == 0 {
        return Err(ApiError(StatusCode::BAD_REQUEST, "That file is empty."));
    }
    let mime = sniff(&head)
        .or_else(|| sniff_av(&head))
        .unwrap_or("application/octet-stream");
    tokio::fs::rename(&part.0, chat.media_dir.join(&id))
        .await
        .map_err(storage)?;
    sqlx::query(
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
    })?;
    crate::burst::record_upload(chat, &user, &name, size, counted).await;
    Ok(Json(json!({ "id": id, "mime": mime, "size": size, "name": name })))
}

fn encode_name(name: &str) -> String {
    name.bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => (byte as char).to_string(),
            other => format!("%{other:02X}"),
        })
        .collect()
}

/// Only pictures, audio and video are shown inline. Anything else is a download, so that a page someone sent
/// never opens with the server's address. A file never changes, so it is cached for good.
pub async fn fetch(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(id): Path<String>,
    request_headers: HeaderMap,
) -> Result<Response, ApiError> {
    let chat = chat(&state);
    let missing = || ApiError(StatusCode::NOT_FOUND, "No such file.");
    if id.len() != 32 || !id.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(missing());
    }
    if !crate::access::may_open(chat, &user, &id).await? {
        return Err(missing());
    }
    let row = sqlx::query("SELECT mime, on_disk, name, size FROM media WHERE id = ?")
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
        .header(header::CACHE_CONTROL, "private, max-age=31536000, immutable")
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
        Body::from_stream(tokio_util::io::ReaderStream::with_capacity(
            file.take(length),
            64 * 1024,
        ))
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
