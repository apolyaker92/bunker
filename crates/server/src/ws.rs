//! The live connection: sign in with the first message, then receive new
//! messages, deletions, typing and who is online as they happen.
//!
//! The session token travels in the first frame, not the URL, so it never shows
//! up in an address or a log line.

use crate::{
    AppState, access,
    accounts::authenticate,
    chat::Chat,
    error::ApiError,
    hub::{VoiceState, voice_event, voice_left},
};
use axum::{
    extract::{
        State, WebSocketUpgrade,
        ws::{Message, WebSocket},
    },
    http::StatusCode,
    response::Response,
};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{sync::broadcast::error::RecvError, time::timeout};

const AUTH_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_FRAME_BYTES: usize = 16 * 1024;
/// Apps say something every 15 seconds. One that says nothing for this long is gone.
const SILENCE: Duration = Duration::from_secs(if cfg!(test) { 2 } else { 60 });
/// How often a connection is looked at: whether it still lives, and whether its session does.
const CHECK: Duration = Duration::from_millis(if cfg!(test) { 200 } else { 20_000 });

pub async fn upgrade(State(state): State<Arc<AppState>>, upgrade: WebSocketUpgrade) -> Response {
    upgrade
        .max_message_size(MAX_FRAME_BYTES)
        .max_frame_size(MAX_FRAME_BYTES)
        .on_upgrade(move |socket| serve(state, socket))
}

async fn send(socket: &mut WebSocket, value: Value) -> bool {
    send_text(socket, &value.to_string()).await
}

async fn send_text(socket: &mut WebSocket, text: &str) -> bool {
    timeout(SILENCE, socket.send(Message::Text(text.into())))
        .await
        .is_ok_and(|sent| sent.is_ok())
}

/// Tells those who may see the channel who is in its call.
pub async fn announce(chat: &Chat, user_id: i64, state: Option<VoiceState>) {
    match state {
        Some(s) => access::publish(chat, s.channel_id, voice_event(user_id, state)).await,
        None => chat.hub.publish(voice_event(user_id, None)),
    }
}

async fn serve(state: Arc<AppState>, mut socket: WebSocket) {
    let chat = state.chat.clone();

    let first = timeout(AUTH_TIMEOUT, socket.recv()).await;
    let auth = match first {
        Ok(Some(Ok(Message::Text(text)))) => serde_json::from_str::<Value>(&text)
            .ok()
            .filter(|value| value["type"] == "auth"),
        _ => None,
    };
    let token = auth
        .and_then(|value| value["token"].as_str().map(str::to_owned))
        .unwrap_or_default();
    let user = authenticate(&chat, &token).await.ok();
    let Some(mut user) = user else {
        let _ = send(&mut socket, json!({ "type": "error", "message": "unauthorized" })).await;
        return;
    };

    // Subscribe before announcing, so nothing sent in between is missed.
    let mut events = chat.hub.subscribe();
    chat.hub.connect_session(user.id, &user.session);
    let number = chat.hub.number();
    let mut visible_voice = Vec::new();
    // Those whom this app shows in a call. It hears when they leave, and nothing about calls it can't see.
    let mut shown = HashSet::new();
    for event in chat.hub.voice_snapshot() {
        if let Some(id) = event["channelId"].as_i64()
            && access::ensure_read(&chat, &user, id).await.is_ok()
        {
            shown.extend(event["userId"].as_i64());
            visible_voice.push(event);
        }
    }
    let (online, statuses) = chat.hub.presence_snapshot();
    let ready = json!({
        "type": "ready",
        "user": user.public(),
        "online": online,
        "voice": visible_voice,
        "statuses": statuses,
    });
    if !send(&mut socket, ready).await {
        chat.hub.disconnect(user.id, &user.session);
        return;
    }

    let mut heard = Instant::now();
    let mut check = tokio::time::interval(CHECK);
    loop {
        tokio::select! {
            _ = check.tick() => {
                if heard.elapsed() > SILENCE {
                    break;
                }
                match authenticate(&chat, &token).await {
                    Ok(now) => user = now,
                    Err(ApiError(StatusCode::UNAUTHORIZED, _)) => {
                        let _ = send(&mut socket, json!({ "type": "error", "message": "unauthorized" })).await;
                        break;
                    }
                    Err(_) => {}
                }
            }
            incoming = socket.recv() => {
                let Some(Ok(message)) = incoming else { break };
                heard = Instant::now();
                match message {
                    Message::Text(text) => {
                        let Ok(frame) = serde_json::from_str::<Value>(&text) else { continue };
                        match frame["type"].as_str() {
                            Some("ping") => {
                                if !send(&mut socket, json!({ "type": "pong" })).await { break }
                            }
                            Some("voice") => {
                                if !chat.allow(&format!("voice:{}", user.id), 30, Duration::from_secs(10)) {
                                    continue;
                                }
                                let next = match frame["channelId"].as_i64() {
                                    None => None,
                                    Some(channel_id) => {
                                        let is_voice = sqlx::query_scalar::<_, i64>(
                                            "SELECT (kind = 'voice' OR dm = 1) FROM channels WHERE id = ?",
                                        )
                                        .bind(channel_id)
                                        .fetch_optional(&chat.db)
                                        .await
                                        .ok()
                                        .flatten()
                                        .is_some_and(|callable| callable == 1);
                                        if crate::access::ensure_read(&chat, &user, channel_id).await.is_err() || !is_voice
                                            || crate::moderation::is_timed_out(&chat, user.id).await
                                        {
                                            continue;
                                        }
                                        Some(VoiceState {
                                            channel_id,
                                            muted: frame["muted"].as_bool().unwrap_or(false),
                                            sharing: frame["sharing"].as_bool().unwrap_or(false),
                                        })
                                    }
                                };
                                if let Some(seen) = chat.hub.voice_from(user.id, number, next) {
                                    announce(&chat, user.id, seen).await;
                                }
                            }
                            Some("typing") => {
                                let Some(channel_id) = frame["channelId"].as_i64() else { continue };
                                if chat.allow(&format!("typing:{}", user.id), 1, Duration::from_secs(2))
                                    && access::ensure_text(&chat, &user, channel_id).await.is_ok()
                                {
                                    access::publish(&chat, channel_id, json!({
                                        "type": "typing", "channelId": channel_id, "userId": user.id,
                                    })).await;
                                }
                            }
                            _ => {}
                        }
                    }
                    Message::Close(_) => break,
                    _ => {}
                }
            }
            event = events.recv() => {
                match event {
                    Ok(sent) => {
                        let event = &sent.event;
                        if event["type"] == "account_disabled" && event["userId"] == user.id {
                            break;
                        }
                        // Only for this server: connections of a session that was signed out end too
                        if event["type"] == "sessions_revoked" {
                            if event["userId"] == user.id {
                                let revoked = match event["only"].as_str() {
                                    Some(only) => only == user.session,
                                    None => event["keep"].as_str() != Some(user.session.as_str()),
                                };
                                if revoked {
                                    if event["only"].is_null() {
                                        let _ = send(&mut socket, json!({ "type": "error", "message": "unauthorized" })).await;
                                    }
                                    break;
                                }
                            }
                            continue;
                        }
                        let for_us = event["audience"]
                            .as_array()
                            .is_none_or(|people| people.iter().any(|id| *id == user.id));
                        if event["type"] == "voice"
                            && let Some(who) = event["userId"].as_i64()
                        {
                            if for_us && event["channelId"].is_i64() {
                                shown.insert(who);
                            } else if !shown.remove(&who) {
                                continue;
                            } else if !for_us {
                                // They went to a call that this person can't see
                                if !send(&mut socket, voice_event(who, None)).await { break }
                                continue;
                            }
                        }
                        if for_us && !send_text(&mut socket, &sent.text).await { break }
                    }
                    // Too far behind to catch up: let the client reconnect and resync.
                    Err(RecvError::Lagged(_)) => {
                        let _ = send(&mut socket, json!({ "type": "error", "message": "resync" })).await;
                        break;
                    }
                    Err(RecvError::Closed) => break,
                }
            }
        }
    }

    chat.hub.disconnect(user.id, &user.session);
    match chat.hub.voice_from(user.id, number, None) {
        Some(None) => chat.hub.publish(voice_left(user.id, "disconnected")),
        Some(seen) => announce(&chat, user.id, seen).await,
        None => {}
    }
}

#[cfg(test)]
mod revoked_session_tests {
    use super::*;
    use axum::{
        body::{Body, to_bytes},
        http::Request,
    };
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message as Frame;
    use tower::ServiceExt;

    type Client = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

    async fn post(app: &axum::Router, uri: &str, token: Option<&str>, body: Value) -> Value {
        let mut request = Request::builder()
            .method("POST")
            .uri(uri)
            .header("content-type", "application/json");
        if let Some(token) = token {
            request = request.header("authorization", format!("Bearer {token}"));
        }
        let res = app
            .clone()
            .oneshot(request.body(Body::from(body.to_string())).unwrap())
            .await
            .unwrap();
        assert!(res.status().is_success(), "{uri}: {}", res.status());
        serde_json::from_slice(&to_bytes(res.into_body(), 1 << 20).await.unwrap()).unwrap_or(Value::Null)
    }

    async fn connect(addr: std::net::SocketAddr, token: &str) -> Client {
        let (mut client, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/api/ws"))
            .await
            .unwrap();
        client
            .send(Frame::Text(json!({"type":"auth","token":token}).to_string().into()))
            .await
            .unwrap();
        loop {
            let msg = client.next().await.unwrap().unwrap();
            if let Ok(text) = msg.to_text()
                && serde_json::from_str::<Value>(text).is_ok_and(|v| v["type"] == "ready")
            {
                return client;
            }
        }
    }

    async fn outcome(client: &mut Client) -> &'static str {
        loop {
            match tokio::time::timeout(Duration::from_millis(500), client.next()).await {
                Err(_) => return "open",
                Ok(None) | Ok(Some(Err(_))) => return "closed",
                Ok(Some(Ok(Frame::Close(_)))) => return "closed",
                Ok(Some(Ok(msg))) => {
                    if let Ok(text) = msg.to_text()
                        && serde_json::from_str::<Value>(text).is_ok_and(|v| v["message"] == "unauthorized")
                    {
                        return "unauthorized";
                    }
                }
            }
        }
    }

    #[tokio::test]
    async fn a_password_change_ends_the_other_sessions_live_connections_and_signing_out_ends_its_own() {
        let db = crate::db::open_memory().await.unwrap();
        let chat = Arc::new(crate::chat::Chat::new(db, "revoke-test".into()));
        let app = crate::router(Arc::new(AppState { chat: chat.clone() }));
        let first = post(
            &app,
            "/api/auth/register",
            None,
            json!({"username":"revoker","password":"correct horse battery","inviteCode":"revoke-test"}),
        )
        .await;
        let first = first["token"].as_str().unwrap().to_owned();
        let second = post(
            &app,
            "/api/auth/login",
            None,
            json!({"username":"revoker","password":"correct horse battery"}),
        )
        .await;
        let second = second["token"].as_str().unwrap().to_owned();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let served = app.clone();
        let server = tokio::spawn(async move { axum::serve(listener, served).await.unwrap() });

        let mut here = connect(addr, &first).await;
        let mut elsewhere = connect(addr, &second).await;
        post(
            &app,
            "/api/auth/password",
            Some(&first),
            json!({"currentPassword":"correct horse battery","newPassword":"another long password"}),
        )
        .await;
        assert_eq!(outcome(&mut elsewhere).await, "unauthorized");
        assert_eq!(outcome(&mut here).await, "open");

        post(&app, "/api/auth/logout", Some(&first), json!({})).await;
        assert_eq!(outcome(&mut here).await, "closed");
        server.abort();
    }

    async fn next(client: &mut Client, kind: &str) -> Value {
        loop {
            let frame = tokio::time::timeout(Duration::from_secs(5), client.next()).await;
            let frame = frame.expect("nothing came").unwrap().unwrap();
            if let Some(event) = frame.to_text().ok().and_then(|t| serde_json::from_str::<Value>(t).ok())
                && event["type"] == kind
            {
                return event;
            }
        }
    }

    #[tokio::test]
    async fn calls_end_with_their_connection_and_hidden_ones_look_like_leaving() {
        let db = crate::db::open_memory().await.unwrap();
        let chat = Arc::new(crate::chat::Chat::new(db, "calls-test".into()));
        let app = crate::router(Arc::new(AppState { chat: chat.clone() }));
        let mut who = vec![];
        for name in ["anna", "bert", "cleo"] {
            let body = json!({"username":name,"password":"correct horse battery","inviteCode":"calls-test"});
            let made = post(&app, "/api/auth/register", None, body).await;
            who.push((made["token"].as_str().unwrap().to_owned(), made["user"]["id"].clone()));
        }
        let dm = post(&app, "/api/dms", Some(&who[0].0), json!({ "userId": who[1].1 })).await["id"].clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let served = app.clone();
        let server = tokio::spawn(async move { axum::serve(listener, served).await.unwrap() });
        let mut anna = connect(addr, &who[0].0).await;
        let mut other = connect(addr, &who[0].0).await;
        let mut cleo = connect(addr, &who[2].0).await;
        let join = |channel: Value| Frame::Text(json!({"type":"voice","channelId":channel}).to_string().into());

        anna.send(join(2.into())).await.unwrap();
        assert_eq!(next(&mut cleo, "voice").await["channelId"], 2);
        // Not in a call here says nothing about the other window
        other.send(join(Value::Null)).await.unwrap();
        anna.send(join(dm.clone())).await.unwrap();
        let seen = next(&mut cleo, "voice").await;
        assert_eq!((&seen["userId"], &seen["channelId"]), (&who[0].1, &Value::Null));
        assert_eq!(chat.hub.voice_of(who[0].1.as_i64().unwrap()).unwrap().channel_id, dm);

        // The call was never hers to see, so its end is not either: the next she hears of is the one after
        anna.send(join(Value::Null)).await.unwrap();
        anna.send(join(2.into())).await.unwrap();
        assert_eq!(next(&mut cleo, "voice").await["channelId"], 2);
        drop(anna);
        assert_eq!(next(&mut cleo, "voice").await["reason"], "disconnected");
        assert!(chat.hub.online_ids().contains(&who[0].1.as_i64().unwrap()));

        // Signed out from outside this program
        sqlx::query("DELETE FROM sessions WHERE user_id = ?")
            .bind(who[2].1.as_i64())
            .execute(&chat.db)
            .await
            .unwrap();
        assert_eq!(outcome(&mut cleo).await, "unauthorized");
        // Says nothing any more
        tokio::time::sleep(SILENCE).await;
        while outcome(&mut other).await == "open" {}
        assert!(chat.hub.online_ids().is_empty());
        server.abort();
    }
}
