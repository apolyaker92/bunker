//! Direct messages: a channel for two.

use crate::{
    AppState,
    accounts::AuthUser,
    chat::chat,
    db::now_ms,
    error::{ApiError, ApiResult, internal},
};
use axum::{Json, extract::State, http::StatusCode};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;
use std::{sync::Arc, time::Duration};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewDirect {
    user_id: i64,
}

fn dm_json(id: i64, name: &str, peer: i64) -> Value {
    json!({
        "id": id, "name": name, "topic": "", "kind": "text", "private": true,
        "readonly": false, "dm": true, "peerId": peer, "unread": 0, "lastMessageId": 0,
    })
}

pub async fn open_dm(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Json(request): Json<NewDirect>,
) -> ApiResult<Value> {
    crate::moderation::ensure_active(&user)?;
    let chat = chat(&state);
    if !chat.allow(&format!("dm:{}", user.id), 20, Duration::from_secs(60)) {
        return Err(ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            "Slow down. Try again in a minute.",
        ));
    }
    let target = request.user_id;
    let exists = sqlx::query("SELECT 1 FROM users WHERE id = ? AND disabled_at IS NULL")
        .bind(target)
        .fetch_optional(&chat.db)
        .await
        .map_err(internal)?;
    if exists.is_none() {
        return Err(ApiError(StatusCode::NOT_FOUND, "No such person."));
    }
    let name = format!("dm-{}-{}", user.id.min(target), user.id.max(target));
    let found = sqlx::query("SELECT id FROM channels WHERE name = ? AND dm = 1")
        .bind(&name)
        .fetch_optional(&chat.db)
        .await
        .map_err(internal)?;
    if let Some(row) = found {
        return Ok(Json(dm_json(row.get("id"), &name, target)));
    }
    // In one transaction: a channel without its members could never be opened. When both people open it
    // at the same moment, both get the same one.
    let mut tx = chat.db.begin().await.map_err(internal)?;
    let inserted = sqlx::query(
        "INSERT INTO channels (name, topic, kind, private, dm, created_at) \
         VALUES (?, '', 'text', 1, 1, ?) ON CONFLICT DO NOTHING",
    )
    .bind(&name)
    .bind(now_ms())
    .execute(&mut *tx)
    .await
    .map_err(internal)?;
    if inserted.rows_affected() == 0 {
        drop(tx);
        let id: Option<i64> = sqlx::query_scalar("SELECT id FROM channels WHERE name = ? AND dm = 1")
            .bind(&name)
            .fetch_optional(&chat.db)
            .await
            .map_err(internal)?;
        return match id {
            Some(id) => Ok(Json(dm_json(id, &name, target))),
            None => Err(ApiError(
                StatusCode::CONFLICT,
                "A channel with this conversation's name is in the way. Ask an admin to rename it.",
            )),
        };
    }
    let id = inserted.last_insert_rowid();
    for person in [user.id, target] {
        sqlx::query("INSERT OR IGNORE INTO channel_members (channel_id, user_id) VALUES (?, ?)")
            .bind(id)
            .bind(person)
            .execute(&mut *tx)
            .await
            .map_err(internal)?;
    }
    tx.commit().await.map_err(internal)?;
    let theirs = dm_json(id, &name, user.id);
    chat.hub
        .publish(json!({ "type": "channel", "channel": theirs, "audience": [target] }));
    chat.hub.publish(json!({
        "type": "channel", "channel": dm_json(id, &name, target), "audience": [user.id],
    }));
    Ok(Json(dm_json(id, &name, target)))
}

#[cfg(test)]
mod dm_tests {
    use super::*;
    use crate::{access::ensure_read, chat::Chat};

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

    async fn setup() -> Arc<AppState> {
        let db = crate::db::open_memory().await.unwrap();
        sqlx::query("INSERT INTO users(id,username,display_name,password_hash,role,created_at) VALUES (1,'alice','Alice','x','member',0),(2,'bob','Bob','x','member',0)")
            .execute(&db)
            .await
            .unwrap();
        Arc::new(AppState {
            chat: Arc::new(Chat::new(db, "code".into())),
        })
    }

    async fn open(state: &Arc<AppState>, who: i64, with: i64) -> Result<i64, StatusCode> {
        open_dm(State(state.clone()), user(who), Json(NewDirect { user_id: with }))
            .await
            .map(|Json(v)| v["id"].as_i64().unwrap())
            .map_err(|ApiError(status, _)| status)
    }

    #[tokio::test]
    async fn opening_a_dm_from_both_sides_at_once_gives_one_readable_channel() {
        let state = setup().await;
        let (a, b) = tokio::join!(open(&state, 1, 2), open(&state, 2, 1));
        let (a, b) = (a.unwrap(), b.unwrap());
        assert_eq!(a, b);
        let chat = &state.chat;
        for who in [1, 2] {
            assert!(ensure_read(chat, &user(who), a).await.is_ok());
        }
        assert_eq!(open(&state, 1, 2).await.unwrap(), a);
    }

    #[tokio::test]
    async fn a_channel_in_the_way_is_a_clear_refusal_not_a_server_error() {
        let state = setup().await;
        let chat = &state.chat;
        sqlx::query("INSERT INTO channels(name,created_at) VALUES ('dm-1-2',0)")
            .execute(&chat.db)
            .await
            .unwrap();
        assert_eq!(open(&state, 1, 2).await, Err(StatusCode::CONFLICT));
    }

    #[test]
    fn names_the_server_uses_itself_are_kept_back() {
        for kept in ["dm-1-2", "dm-10-200", "server-3-general", "server-12-a-b"] {
            assert!(crate::channels::reserved_channel_name(kept), "{kept}");
        }
        for free in [
            "dm",
            "dm-",
            "dm-1",
            "dm-a-b",
            "dms-1-2",
            "server",
            "server-news",
            "server-x-1",
            "general",
        ] {
            assert!(!crate::channels::reserved_channel_name(free), "{free}");
        }
    }
}
