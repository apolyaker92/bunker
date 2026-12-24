//! Chat does not keep everything forever: messages older than the retention
//! period are deleted, together with the files only they
//! used. Stickers and profile pictures are not touched.
//!
//! The `retentionDays` setting is the period; 0 keeps everything.

use std::{path::Path, sync::Arc, time::Duration};

use serde_json::json;
use sqlx::Row;

use crate::chat::Chat;

const DAY_MS: i64 = 24 * 60 * 60 * 1000;

#[derive(Debug, Default, PartialEq)]
pub struct Purged {
    pub messages: u64,
    pub files: u64,
}

/// Deletes what is older than the retention period, as of `now` (milliseconds).
pub async fn purge(chat: &Chat, now: i64) -> Result<Purged, sqlx::Error> {
    // Housekeeping with its own clocks runs even when chat is kept forever:
    // log tables, spent upload requests, expired sessions, partial uploads.
    sqlx::query("DELETE FROM upload_log WHERE created_at < ?")
        .bind(now - crate::burst::LOG_KEEP_MS)
        .execute(&chat.db)
        .await?;
    sqlx::query("DELETE FROM audit_log WHERE created_at < ?")
        .bind(now - crate::moderation::AUDIT_KEEP_MS)
        .execute(&chat.db)
        .await?;
    sqlx::query("DELETE FROM upload_requests WHERE created_at < ?")
        .bind(now - 7 * DAY_MS)
        .execute(&chat.db)
        .await?;
    sqlx::query("DELETE FROM sessions WHERE expires_at <= ?")
        .bind(now)
        .execute(&chat.db)
        .await?;
    remove_stale_partial_uploads(&chat.media_dir).await;
    if chat.settings().retention_days <= 0 {
        return Ok(Purged::default());
    }
    let cutoff = now - chat.settings().retention_days * DAY_MS;

    // Reactions go with their messages (ON DELETE CASCADE).
    // Pinned messages are kept; an unpinned copy is cleared like any other.
    let messages = sqlx::query(
        "DELETE FROM messages WHERE created_at < ? AND (deleted_at IS NOT NULL \
         OR channel_id NOT IN (SELECT id FROM channels WHERE pins = 1))",
    )
        .bind(cutoff)
        .execute(&chat.db)
        .await?
        .rows_affected();

    // Attachments that no remaining message uses (a picture someone sent again
    // recently stays). Never uploads that are newer than the cutoff.
    let unused = sqlx::query(
        "SELECT id, on_disk FROM media WHERE kind = 'attachment' AND created_at < ? \
         AND NOT EXISTS (SELECT 1 FROM messages WHERE attachment_id = media.id) \
         AND NOT EXISTS (SELECT 1 FROM gif_favorites WHERE media_id = media.id) \
         AND NOT EXISTS (SELECT 1 FROM reactions WHERE emoji = 'gif:' || media.id)",
    )
    .bind(cutoff)
    .fetch_all(&chat.db)
    .await?;
    let mut files = 0;
    for row in &unused {
        let id: String = row.get("id");
        sqlx::query("DELETE FROM media WHERE id = ?")
            .bind(&id)
            .execute(&chat.db)
            .await?;
        if row.get::<i64, _>("on_disk") != 0 {
            let _ = tokio::fs::remove_file(chat.media_dir.join(&id)).await;
        }
        files += 1;
    }
    if messages > 0 || files > 0 {
        // Open apps drop what they were still showing from before this time.
        chat.hub
            .publish(json!({ "type": "purge", "before": cutoff }));
    }
    Ok(Purged { messages, files })
}

/// Uploads that never finished (the app closed mid-way) leave a `.part` file.
async fn remove_stale_partial_uploads(dir: &Path) {
    let Ok(mut entries) = tokio::fs::read_dir(dir).await else {
        return;
    };
    while let Ok(Some(entry)) = entries.next_entry().await {
        let name = entry.file_name();
        if !name.to_string_lossy().ends_with(".part") {
            continue;
        }
        let age = entry
            .metadata()
            .await
            .ok()
            .and_then(|meta| meta.modified().ok())
            .and_then(|modified| modified.elapsed().ok());
        let stale = age.is_some_and(|age| age > Duration::from_secs(24 * 60 * 60));
        if stale {
            let _ = tokio::fs::remove_file(entry.path()).await;
        }
    }
}

/// Runs the clean-up shortly after start and then every few hours. The
/// loop runs even when messages are kept forever, because the log tables,
/// upload requests and sessions cleaned above have their own clocks.
pub fn spawn(chat: Arc<Chat>) {
    if chat.settings().retention_days <= 0 {
        println!("retention: off, chat is kept forever (housekeeping still runs)");
    } else {
        println!(
            "retention: messages and files older than {} days are deleted",
            chat.settings().retention_days
        );
    }
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(30)).await;
        loop {
            match purge(&chat, crate::db::now_ms()).await {
                Ok(done) if done.messages + done.files > 0 => println!(
                    "retention: deleted {} messages and {} files",
                    done.messages, done.files
                ),
                Ok(_) => {}
                Err(error) => eprintln!("retention failed: {error}"),
            }
            tokio::time::sleep(Duration::from_secs(6 * 60 * 60)).await;
        }
    });
}
