//! The live connection: sign in with the first message, then receive new
//! messages, deletions, typing and who is online as they happen.
//!
//! The session token travels in the first frame, not the URL, so it never shows
//! up in an address or a log line.

use std::{sync::Arc, time::Duration};

use axum::{
    extract::{
        State, WebSocketUpgrade,
        ws::{Message, WebSocket},
    },
    response::Response,
};
use serde_json::{Value, json};
use tokio::{sync::broadcast::error::RecvError, time::timeout};

use crate::{
    access,
    accounts::authenticate,
    chat::{VoiceState, voice_event},
    AppState,
};

const AUTH_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_FRAME_BYTES: usize = 16 * 1024;

pub async fn upgrade(State(state): State<Arc<AppState>>, upgrade: WebSocketUpgrade) -> Response {
    upgrade
        .max_message_size(MAX_FRAME_BYTES)
        .max_frame_size(MAX_FRAME_BYTES)
        .on_upgrade(move |socket| serve(state, socket))
}

async fn send(socket: &mut WebSocket, value: Value) -> bool {
    socket
        .send(Message::Text(value.to_string().into()))
        .await
        .is_ok()
}

async fn serve(state: Arc<AppState>, mut socket: WebSocket) {
    let chat = state.chat.clone();

    // The first frame must be {"type":"auth","token":"..."}.
    let first = timeout(AUTH_TIMEOUT, socket.recv()).await;
    let auth = match first {
        Ok(Some(Ok(Message::Text(text)))) => serde_json::from_str::<Value>(&text)
            .ok()
            .filter(|value| value["type"] == "auth"),
        _ => None,
    };
    let user = match auth.as_ref().and_then(|value| value["token"].as_str()) {
        Some(token) => authenticate(&chat, token).await.ok(),
        None => None,
    };
    let mobile = auth.as_ref().is_some_and(|value| value["client"] == "mobile");
    let Some(user) = user else {
        let _ = send(
            &mut socket,
            json!({ "type": "error", "message": "unauthorized" }),
        )
        .await;
        return;
    };

    // Subscribe before announcing, so nothing sent in between is missed.
    let mut events = chat.hub.subscribe();
    let foreground = auth.as_ref().and_then(|value| value["foreground"].as_bool()).unwrap_or(true);
    chat.hub.connect_session(user.id, &user.session, mobile, foreground);
    let mut visible_voice = Vec::new();
    for event in chat.hub.voice_snapshot() {
        if let Some(id) = event["channelId"].as_i64() {
            if access::ensure_read(&chat, &user, id).await.is_ok() {
                visible_voice.push(event);
            }
        }
    }
    let (online, statuses, mobile_users) = chat.hub.presence_snapshot();
    let ready = json!({
        "type": "ready",
        "user": user.public(),
        "online": online,
        "voice": visible_voice,
        "statuses": statuses,
        "mobile": mobile_users,
    });
    if !send(&mut socket, ready).await {
        chat.hub.disconnect(user.id, &user.session);
        return;
    }

    loop {
        tokio::select! {
            incoming = socket.recv() => {
                let Some(Ok(message)) = incoming else { break };
                match message {
                    Message::Text(text) => {
                        let Ok(frame) = serde_json::from_str::<Value>(&text) else { continue };
                        match frame["type"].as_str() {
                            Some("foreground") if mobile => {
                                if let Some(active) = frame["active"].as_bool()
                                    && chat.allow(&format!("foreground:{}", user.id), 10, Duration::from_secs(10))
                                {
                                    chat.hub.set_mobile_foreground(user.id, &user.session, active);
                                }
                            }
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
                                            deafened: frame["deafened"].as_bool().unwrap_or(false),
                                            sharing: frame["sharing"].as_bool().unwrap_or(false),
                                        })
                                    }
                                };
                                let updating = next.is_none() && frame["channelId"].is_null() && frame["reason"] == "updating";
                                if chat.hub.set_voice(user.id, next) {
                                    let mut event = voice_event(user.id, next);
                                    if updating { event["reason"] = json!("updating"); }
                                    chat.hub.publish(event);
                                }
                                if updating {
                                    if let Some(id) = frame["requestId"].as_str().filter(|id| id.len() <= 64) {
                                        if !send(&mut socket,json!({"type":"voice_update_ack","requestId":id})).await { break }
                                    }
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
                    Ok(text) => {
                        // Parsed once: every event used to be decoded up to
                        // three times per connected client.
                        let event = serde_json::from_str::<Value>(&text).ok();
                        if let Some(event) = &event {
                            // An admin disabling this account ends this connection.
                            if event["type"] == "account_disabled" && event["userId"] == user.id {
                                break;
                            }
                            // Sessions signed out (a password change or reset, or signing out):
                            // their connections end too, instead of going on receiving events
                            // until they next reconnect. Only for this server; never sent on.
                            if event["type"] == "sessions_revoked" {
                                if event["userId"] == user.id {
                                    let revoked = match event["only"].as_str() {
                                        Some(only) => only == user.session,
                                        None => event["keep"].as_str() != Some(user.session.as_str()),
                                    };
                                    if revoked {
                                        // Signing out needs no telling; a password change elsewhere does.
                                        if event["only"].is_null() {
                                            let _ = send(&mut socket, json!({ "type": "error", "message": "unauthorized" })).await;
                                        }
                                        break;
                                    }
                                }
                                continue;
                            }
                            // Voice presence in a server is visible only to its members.
                            if event["type"] == "voice" {
                                if let Some(id) = event["channelId"].as_i64() {
                                    if access::ensure_read(&chat, &user, id).await.is_err() { continue; }
                                }
                            }
                            // Events about a private channel or a direct message name who
                            // may hear them.
                            if event["audience"]
                                .as_array()
                                .is_some_and(|people| !people.iter().any(|id| *id == user.id))
                            {
                                continue;
                            }
                        }
                        if socket.send(Message::Text(text.as_str().into())).await.is_err() { break }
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

    if chat.hub.disconnect(user.id, &user.session) {
        // Their last connection is gone: they are offline and out of any call.
        if chat.hub.set_voice(user.id, None) {
            chat.hub.publish(crate::chat::voice_left(user.id, "disconnected"));
        }
    }
}

#[cfg(test)]
mod update_tests {
    use super::*;
    use axum::{body::{Body,to_bytes},http::Request};
    use futures_util::{SinkExt,StreamExt};
    use tower::ServiceExt;
    #[tokio::test]
    async fn update_departure_is_acknowledged_once_and_cannot_name_another_user() {
        let db=crate::db::open_memory().await.unwrap();
        let chat=Arc::new(crate::chat::Chat::new(db,"update-test".into()));
        let app=crate::router(Arc::new(AppState{chat:chat.clone()}));
        let res=app.clone().oneshot(Request::builder().method("POST").uri("/api/auth/register").header("content-type","application/json").body(Body::from(json!({"username":"updater","password":"correct horse battery","inviteCode":"update-test"}).to_string())).unwrap()).await.unwrap();
        let data:Value=serde_json::from_slice(&to_bytes(res.into_body(),1<<20).await.unwrap()).unwrap();
        let id=data["user"]["id"].as_i64().unwrap();
        let listener=tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr=listener.local_addr().unwrap();
        let server=tokio::spawn(async move {axum::serve(listener,app).await.unwrap();});
        let (mut client,_)=tokio_tungstenite::connect_async(format!("ws://{addr}/api/ws")).await.unwrap();
        client.send(tokio_tungstenite::tungstenite::Message::Text(json!({"type":"auth","token":data["token"]}).to_string().into())).await.unwrap();
        loop {let msg=client.next().await.unwrap().unwrap();if let Ok(text)=msg.to_text(){if serde_json::from_str::<Value>(text).unwrap()["type"]=="ready"{break}}}
        let state=crate::chat::VoiceState{channel_id:7,muted:false,deafened:false,sharing:false};
        chat.hub.set_voice(id,Some(state));chat.hub.set_voice(id+100,Some(state));
        let mut events=chat.hub.subscribe();
        client.send(tokio_tungstenite::tungstenite::Message::Text(json!({"type":"voice","channelId":null,"reason":"updating","requestId":"test-update","userId":id+100}).to_string().into())).await.unwrap();
        let event=tokio::time::timeout(Duration::from_secs(2),events.recv()).await.unwrap().unwrap();
        let event:Value=serde_json::from_str(&event).unwrap();
        assert_eq!(event["type"],"voice");assert_eq!(event["userId"],id);assert_eq!(event["reason"],"updating");
        assert!(chat.hub.voice_of(id).is_none());assert!(chat.hub.voice_of(id+100).is_some());
        loop {let msg=client.next().await.unwrap().unwrap();if let Ok(text)=msg.to_text(){let frame:Value=serde_json::from_str(text).unwrap();if frame["type"]=="voice_update_ack"{assert_eq!(frame["requestId"],"test-update");break}}}
        // The ordinary shutdown frame after the update notice must not emit another leave.
        client.send(tokio_tungstenite::tungstenite::Message::Text(json!({"type":"voice","channelId":null}).to_string().into())).await.unwrap();
        assert!(tokio::time::timeout(Duration::from_millis(75),events.recv()).await.is_err());
        chat.hub.set_voice(id,Some(state));
        client.send(tokio_tungstenite::tungstenite::Message::Text(json!({"type":"voice","channelId":null,"reason":"unknown"}).to_string().into())).await.unwrap();
        let event=tokio::time::timeout(Duration::from_secs(2),events.recv()).await.unwrap().unwrap();
        assert!(serde_json::from_str::<Value>(&event).unwrap()["reason"].is_null());
        server.abort();
    }
}

#[cfg(test)]
mod revoked_session_tests {
    use super::*;
    use axum::{body::{Body, to_bytes}, http::Request};
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message as Frame;
    use tower::ServiceExt;

    type Client = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

    async fn post(app: &axum::Router, uri: &str, token: Option<&str>, body: Value) -> Value {
        let mut request = Request::builder().method("POST").uri(uri).header("content-type", "application/json");
        if let Some(token) = token {
            request = request.header("authorization", format!("Bearer {token}"));
        }
        let res = app.clone().oneshot(request.body(Body::from(body.to_string())).unwrap()).await.unwrap();
        assert!(res.status().is_success(), "{uri}: {}", res.status());
        serde_json::from_slice(&to_bytes(res.into_body(), 1 << 20).await.unwrap()).unwrap_or(Value::Null)
    }

    async fn connect(addr: std::net::SocketAddr, token: &str) -> Client {
        let (mut client, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/api/ws")).await.unwrap();
        client.send(Frame::Text(json!({"type":"auth","token":token}).to_string().into())).await.unwrap();
        loop {
            let msg = client.next().await.unwrap().unwrap();
            if let Ok(text) = msg.to_text() {
                if serde_json::from_str::<Value>(text).is_ok_and(|v| v["type"] == "ready") {
                    return client;
                }
            }
        }
    }

    /// What the connection does next: told it is signed out (and closed), closed, or still open.
    async fn outcome(client: &mut Client) -> &'static str {
        loop {
            match tokio::time::timeout(Duration::from_millis(500), client.next()).await {
                Err(_) => return "open",
                Ok(None) | Ok(Some(Err(_))) => return "closed",
                Ok(Some(Ok(Frame::Close(_)))) => return "closed",
                Ok(Some(Ok(msg))) => {
                    if let Ok(text) = msg.to_text() {
                        if serde_json::from_str::<Value>(text).is_ok_and(|v| v["message"] == "unauthorized") {
                            return "unauthorized";
                        }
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
        let first = post(&app, "/api/auth/register", None, json!({"username":"revoker","password":"correct horse battery","inviteCode":"revoke-test"})).await;
        let first = first["token"].as_str().unwrap().to_owned();
        let second = post(&app, "/api/auth/login", None, json!({"username":"revoker","password":"correct horse battery"})).await;
        let second = second["token"].as_str().unwrap().to_owned();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let served = app.clone();
        let server = tokio::spawn(async move { axum::serve(listener, served).await.unwrap() });

        let mut here = connect(addr, &first).await;
        let mut elsewhere = connect(addr, &second).await;
        post(&app, "/api/auth/password", Some(&first), json!({"currentPassword":"correct horse battery","newPassword":"another long password"})).await;
        assert_eq!(outcome(&mut elsewhere).await, "unauthorized");
        assert_eq!(outcome(&mut here).await, "open");

        post(&app, "/api/auth/logout", Some(&first), json!({})).await;
        assert_eq!(outcome(&mut here).await, "closed");
        server.abort();
    }
}
