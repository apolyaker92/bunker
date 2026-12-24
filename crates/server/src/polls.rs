//! Polls. The question is the message's text, so an app that does not know
//! about polls still shows it; the choices and votes hang off the message.

use std::{collections::HashMap, sync::Arc, time::Duration};

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Row, SqlitePool};

use crate::{
    accounts::AuthUser,
    chat::{ApiError, ApiResult, chat, internal},
    AppState,
};

const MAX_CHOICES: usize = 10;
const MAX_CHOICE_CHARS: usize = 100;

#[derive(Deserialize)]
pub struct NewPoll {
    options: Vec<String>,
    #[serde(default)]
    multiple: bool,
}

impl NewPoll {
    /// The choices, trimmed, or why they cannot be used.
    pub fn choices(&self) -> Result<Vec<String>, ApiError> {
        let choices: Vec<String> = self
            .options
            .iter()
            .map(|choice| choice.trim().to_owned())
            .collect();
        let fine = (2..=MAX_CHOICES).contains(&choices.len())
            && choices.iter().all(|choice| {
                !choice.is_empty()
                    && choice.chars().count() <= MAX_CHOICE_CHARS
                    && !choice.chars().any(char::is_control)
            });
        fine.then_some(choices).ok_or(ApiError(
            StatusCode::BAD_REQUEST,
            "A poll has 2 to 10 choices of up to 100 characters.",
        ))
    }

    pub async fn save(&self, db: &SqlitePool, message_id: i64) -> Result<(), ApiError> {
        sqlx::query("INSERT INTO polls (message_id, options, multiple) VALUES (?, ?, ?)")
            .bind(message_id)
            .bind(json!(self.choices()?).to_string())
            .bind(self.multiple)
            .execute(db)
            .await
            .map_err(internal)?;
        Ok(())
    }
}

/// Adds `poll` to each message that has one.
pub async fn attach(db: &SqlitePool, messages: &mut [Value]) -> Result<(), ApiError> {
    let ids: Vec<i64> = messages.iter().filter_map(|m| m["id"].as_i64()).collect();
    if ids.is_empty() {
        return Ok(());
    }
    let marks = vec!["?"; ids.len()].join(",");
    let polls_sql =
        format!("SELECT message_id, options, multiple FROM polls WHERE message_id IN ({marks})");
    let mut query = sqlx::query(&polls_sql);
    for id in &ids {
        query = query.bind(id);
    }
    let polls = query.fetch_all(db).await.map_err(internal)?;
    if polls.is_empty() {
        return Ok(());
    }
    let votes_sql = format!(
        "SELECT message_id, choice, user_id FROM poll_votes WHERE message_id IN ({marks}) \
         ORDER BY rowid"
    );
    let mut query = sqlx::query(&votes_sql);
    for id in &ids {
        query = query.bind(id);
    }
    let mut votes: HashMap<(i64, i64), Vec<i64>> = HashMap::new();
    for row in query.fetch_all(db).await.map_err(internal)? {
        votes
            .entry((row.get("message_id"), row.get("choice")))
            .or_default()
            .push(row.get("user_id"));
    }
    let mut found: HashMap<i64, Value> = HashMap::new();
    for row in polls {
        let id: i64 = row.get("message_id");
        let choices: Vec<String> =
            serde_json::from_str(&row.get::<String, _>("options")).unwrap_or_default();
        let options: Vec<Value> = choices
            .into_iter()
            .enumerate()
            .map(|(index, text)| {
                let users = votes.remove(&(id, index as i64)).unwrap_or_default();
                json!({ "text": text, "userIds": users })
            })
            .collect();
        found.insert(
            id,
            json!({ "options": options, "multiple": row.get::<i64, _>("multiple") != 0 }),
        );
    }
    for message in messages {
        if let Some(poll) = message["id"].as_i64().and_then(|id| found.remove(&id)) {
            message["poll"] = poll;
        }
    }
    Ok(())
}

#[derive(Deserialize)]
pub struct Vote {
    option: i64,
    on: bool,
}

/// `PUT /api/messages/{id}/vote`: cast or take back my vote.
pub async fn vote(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(message_id): Path<i64>,
    Json(request): Json<Vote>,
) -> ApiResult<Value> {
    crate::moderation::ensure_active(&user)?;
    let chat = chat(&state);
    if !chat.allow(&format!("vote:{}", user.id), 30, Duration::from_secs(10)) {
        return Err(ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            "You are voting too fast.",
        ));
    }
    let found = sqlx::query(
        "SELECT m.channel_id, p.options, p.multiple FROM polls p \
         JOIN messages m ON m.id = p.message_id WHERE m.id = ? AND m.deleted_at IS NULL",
    )
    .bind(message_id)
    .fetch_optional(&chat.db)
    .await
    .map_err(internal)?
    .ok_or(ApiError(StatusCode::NOT_FOUND, "No such poll."))?;
    let channel_id: i64 = found.get("channel_id");
    let channel = crate::access::ensure_read(chat, &user, channel_id).await?;
    crate::pins::ensure_may_touch(&channel, &user)?;
    let choices: Vec<String> =
        serde_json::from_str(&found.get::<String, _>("options")).unwrap_or_default();
    if request.option < 0 || request.option as usize >= choices.len() {
        return Err(ApiError(StatusCode::BAD_REQUEST, "No such choice."));
    }
    let mut tx = chat.db.begin().await.map_err(internal)?;
    if request.on {
        if found.get::<i64, _>("multiple") == 0 {
            sqlx::query("DELETE FROM poll_votes WHERE message_id = ? AND user_id = ?")
                .bind(message_id)
                .bind(user.id)
                .execute(&mut *tx)
                .await
                .map_err(internal)?;
        }
        sqlx::query(
            "INSERT OR IGNORE INTO poll_votes (message_id, choice, user_id) VALUES (?, ?, ?)",
        )
    } else {
        sqlx::query("DELETE FROM poll_votes WHERE message_id = ? AND choice = ? AND user_id = ?")
    }
    .bind(message_id)
    .bind(request.option)
    .bind(user.id)
    .execute(&mut *tx)
    .await
    .map_err(internal)?;
    tx.commit().await.map_err(internal)?;
    let mut messages = [json!({ "id": message_id })];
    attach(&chat.db, &mut messages).await?;
    let poll = messages[0]["poll"].clone();
    crate::access::publish(
        chat,
        channel_id,
        json!({ "type": "poll", "channelId": channel_id, "id": message_id, "poll": poll }),
    )
    .await;
    Ok(Json(json!({ "poll": poll })))
}
