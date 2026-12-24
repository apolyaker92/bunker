//! Removes for good what people deleted a day ago, and messages older than the `retentionDays` setting (0 keeps
//! them), together with the files only they used. Pictures of deleted stickers and emoji go once nothing shows them.

use crate::chat::Chat;
use serde_json::json;
use sqlx::Row;
use std::{path::Path, sync::Arc, time::Duration};

const DAY_MS: i64 = 24 * 60 * 60 * 1000;

#[derive(Debug, Default, PartialEq)]
pub struct Purged {
    pub messages: u64,
    pub files: u64,
}

/// A few at a time: whoever sends something meanwhile has to wait until the database is free.
async fn delete_messages(chat: &Chat, which: &str, before: i64) -> Result<u64, sqlx::Error> {
    let find = format!("SELECT id FROM messages WHERE id > ? AND {which} ORDER BY id LIMIT 500");
    let (mut last, mut gone) = (0, 0);
    loop {
        let ids: Vec<i64> = sqlx::query_scalar(&find)
            .bind(last)
            .bind(before)
            .fetch_all(&chat.db)
            .await?;
        let Some(newest) = ids.last() else { return Ok(gone) };
        last = *newest;
        gone += sqlx::query("DELETE FROM messages WHERE id IN (SELECT value FROM json_each(?))")
            .bind(json!(ids).to_string())
            .execute(&chat.db)
            .await?
            .rows_affected();
    }
}

pub async fn purge(chat: &Chat, now: i64) -> Result<Purged, sqlx::Error> {
    // Housekeeping with its own clocks runs even when chat is kept forever:
    // log tables, expired sessions, partial uploads, what people deleted.
    sqlx::query("DELETE FROM upload_log WHERE created_at < ?")
        .bind(now - crate::burst::LOG_KEEP_MS)
        .execute(&chat.db)
        .await?;
    sqlx::query("DELETE FROM audit_log WHERE created_at < ?")
        .bind(now - crate::moderation::AUDIT_KEEP_MS)
        .execute(&chat.db)
        .await?;
    sqlx::query("DELETE FROM sessions WHERE expires_at <= ?")
        .bind(now)
        .execute(&chat.db)
        .await?;
    remove_stale_partial_uploads(&chat.media_dir).await;
    let deleted = delete_messages(chat, "deleted_at < ?", now - DAY_MS).await?;
    let days = chat.settings().retention_days;
    let mut messages = 0;
    if days > 0 {
        let cutoff = now - days * DAY_MS;
        // Reactions go with their messages (ON DELETE CASCADE).
        // Pinned messages are kept; an unpinned copy is cleared like any other.
        let old = delete_messages(
            chat,
            "created_at < ? AND (deleted_at IS NOT NULL OR channel_id NOT IN (SELECT id FROM channels WHERE pins = 1))",
            cutoff,
        )
        .await;
        // Also when it went wrong halfway: some may be gone
        if !matches!(old, Ok(0)) {
            chat.hub.publish(json!({ "type": "purge", "before": cutoff }));
        }
        messages = old?;
    }
    for sql in [
        "DELETE FROM stickers WHERE deleted_at < ? AND NOT EXISTS (SELECT 1 FROM messages WHERE sticker_id = stickers.id)",
        "DELETE FROM emojis WHERE deleted_at < ?",
        "DELETE FROM media WHERE kind = 'sticker' AND created_at < ? \
         AND NOT EXISTS (SELECT 1 FROM stickers WHERE media_id = media.id) \
         AND NOT EXISTS (SELECT 1 FROM emojis WHERE media_id = media.id) \
         AND NOT EXISTS (SELECT 1 FROM reactions WHERE emoji IN ('stk:' || media.id, 'emo:' || media.id))",
    ] {
        sqlx::query(sql).bind(now - DAY_MS).execute(&chat.db).await?;
    }

    // Attachments that no remaining message uses (a picture someone sent again
    // recently stays). One from today may be in a message that is still being written.
    let unused = sqlx::query(
        "SELECT id, on_disk FROM media WHERE kind = 'attachment' AND created_at < ? \
         AND NOT EXISTS (SELECT 1 FROM messages WHERE attachment_id = media.id) \
         AND NOT EXISTS (SELECT 1 FROM reactions WHERE emoji = 'gif:' || media.id)",
    )
    .bind(now - DAY_MS)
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
    Ok(Purged {
        messages: messages + deleted,
        files,
    })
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
                Ok(done) if done.messages + done.files > 0 => {
                    println!("retention: deleted {} messages and {} files", done.messages, done.files)
                }
                Ok(_) => {}
                Err(error) => eprintln!("retention failed: {error}"),
            }
            tokio::time::sleep(Duration::from_secs(6 * 60 * 60)).await;
        }
    });
}
