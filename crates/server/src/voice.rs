//! Issues short-lived LiveKit join tokens. The LiveKit API secret never leaves this process, and
//! the server, not the app, says who the person in the call is.

use crate::{
    AppState,
    accounts::AuthUser,
    chat::{Chat, chat},
    error::{ApiError, ApiResult, internal},
    settings::Settings,
};
use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode, header},
};
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// Only for getting in. LiveKit gives people who are inside new ones.
const TOKEN_TTL_SECS: u64 = 60;
const CHECK_EVERY: Duration = Duration::from_secs(15);

#[derive(Clone)]
pub struct VoiceConfig {
    pub api_key: String,
    pub api_secret: String,
    pub public_url: Option<String>,
    pub livekit_port: u16,
}

/// LiveKit's own `"<key>: <secret>"` format, so one `.env` file serves both servers.
pub(crate) fn parse_keys(raw: &str) -> Result<(String, String), &'static str> {
    let first = raw.split(',').next().unwrap_or_default();
    let (key, secret) = first
        .split_once(':')
        .ok_or("LiveKit's keys look like \"<key>: <secret>\".")?;
    let (key, secret) = (key.trim(), secret.trim());
    if key.is_empty() || secret.is_empty() {
        return Err("LiveKit's key or secret is empty.");
    }
    Ok((key.to_owned(), secret.to_owned()))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenRequest {
    channel_id: i64,
}

#[derive(Serialize)]
pub struct TokenResponse {
    url: String,
    token: String,
    room: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct VideoGrant {
    room: String,
    room_join: bool,
    can_publish: bool,
    can_subscribe: bool,
}

#[derive(Serialize)]
struct Claims {
    iss: String,
    sub: String,
    name: String,
    nbf: u64,
    exp: u64,
    video: VideoGrant,
}

fn host_without_port(host: &str) -> &str {
    if host.starts_with('[') {
        return host.split_inclusive(']').next().unwrap_or(host);
    }
    host.rsplit_once(':').map_or(host, |(name, _)| name)
}

pub async fn issue_token(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    headers: HeaderMap,
    Json(request): Json<TokenRequest>,
) -> ApiResult<TokenResponse> {
    crate::moderation::ensure_active(&user)?;
    let settings = state.chat.settings();
    let config = settings.voice.as_ref().ok_or(ApiError(
        StatusCode::SERVICE_UNAVAILABLE,
        "Calls are not set up on this server.",
    ))?;
    let chat = chat(&state);
    let id = request.channel_id;
    let channel = crate::access::ensure_read(chat, &user, id).await?;
    if channel.kind != "voice" && !channel.dm {
        return Err(ApiError(StatusCode::NOT_FOUND, "No such voice channel."));
    }
    let name: String = sqlx::query_scalar("SELECT display_name FROM users WHERE id = ?")
        .bind(user.id)
        .fetch_one(&chat.db)
        .await
        .map_err(internal)?;
    // The account, then a part that lets someone join from two devices. Apps read the account from it.
    let mut device = [0u8; 4];
    rand::fill(&mut device);
    let device: String = device.iter().map(|b| format!("{b:02x}")).collect();
    let now = now_secs();
    let room = format!("voice-{id}");
    let claims = Claims {
        iss: config.api_key.clone(),
        sub: format!("{}-{device}", user.id),
        name,
        nbf: now,
        exp: now + TOKEN_TTL_SECS,
        video: VideoGrant {
            room: room.clone(),
            room_join: true,
            can_publish: true,
            can_subscribe: true,
        },
    };
    let token = encode(
        &Header::new(Algorithm::HS256),
        &claims,
        &EncodingKey::from_secret(config.api_secret.as_bytes()),
    )
    .map_err(|_| {
        ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "The server could not sign a call pass.",
        )
    })?;
    let url = config.public_url.clone().unwrap_or_else(|| {
        let host = headers
            .get(header::HOST)
            .and_then(|value| value.to_str().ok())
            .map_or("127.0.0.1", host_without_port);
        format!("ws://{host}:{}", config.livekit_port)
    });
    Ok(Json(TokenResponse { url, token, room }))
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

async fn livekit(s: &Settings, what: &str, grant: Value, body: Value) -> Option<Value> {
    static HTTP: std::sync::LazyLock<Option<reqwest::Client>> = std::sync::LazyLock::new(|| {
        reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(5))
            .build()
            .ok()
    });
    let v = s.voice.as_ref()?;
    let base = match v.public_url.as_deref().filter(|_| !s.run_livekit) {
        Some(url) => url.replacen("ws", "http", 1),
        None => format!("http://127.0.0.1:{}", v.livekit_port),
    };
    let claims = json!({ "iss": v.api_key, "nbf": now_secs(), "exp": now_secs() + 60, "video": grant });
    let token = encode(
        &Header::new(Algorithm::HS256),
        &claims,
        &EncodingKey::from_secret(v.api_secret.as_bytes()),
    )
    .ok()?;
    let url = format!("{}/twirp/livekit.RoomService/{what}", base.trim_end_matches('/'));
    HTTP.as_ref()?
        .post(url)
        .bearer_auth(token)
        .json(&body)
        .send()
        .await
        .ok()?
        .error_for_status()
        .ok()?
        .json()
        .await
        .ok()
}

/// Takes someone, or everyone who may not be there, out of a channel's room. Their app is asked to leave as well,
/// but it may not be ours.
async fn clear(chat: &Chat, channel_id: i64, only: Option<i64>) {
    let s = chat.settings();
    let room = format!("voice-{channel_id}");
    let grant = json!({ "roomAdmin": true, "room": room });
    let Some(all) = livekit(&s, "ListParticipants", grant.clone(), json!({ "room": room })).await else {
        return;
    };
    for who in all["participants"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| p["identity"].as_str())
    {
        let Some(id) = who.split('-').next().and_then(|id| id.parse().ok()) else {
            continue;
        };
        let out = match only {
            Some(only) => id == only,
            None => !crate::access::may_stay(chat, id, channel_id).await,
        };
        if out {
            livekit(
                &s,
                "RemoveParticipant",
                grant.clone(),
                json!({ "room": room, "identity": who }),
            )
            .await;
        }
    }
}

pub async fn remove(chat: &Chat, user_id: i64, channel_id: i64) {
    clear(chat, channel_id, Some(user_id)).await;
}

async fn check(chat: &Chat) {
    let Some(all) = livekit(&chat.settings(), "ListRooms", json!({ "roomList": true }), json!({})).await else {
        return;
    };
    for id in all["rooms"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| r["name"].as_str()?.strip_prefix("voice-")?.parse().ok())
    {
        clear(chat, id, None).await;
    }
}

/// Keeps people out of calls they may no longer be in, for as long as this is awaited. LiveKit lets someone back in
/// with a pass they got inside, so asking once is not enough.
pub async fn guard(chat: Arc<Chat>) {
    loop {
        check(&chat).await;
        let _ = tokio::time::timeout(CHECK_EVERY, chat.calls.check.notified()).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_parsing_handles_ports_and_ipv6() {
        assert_eq!(host_without_port("192.0.2.4:3001"), "192.0.2.4");
        assert_eq!(host_without_port("example"), "example");
        assert_eq!(host_without_port("[::1]:3001"), "[::1]");
    }

    #[test]
    fn parses_livekit_key_format() {
        assert_eq!(
            parse_keys("APIabc: secretxyz").unwrap(),
            ("APIabc".into(), "secretxyz".into())
        );
        assert!(parse_keys("no-colon").is_err());
        assert!(parse_keys(": s").is_err());
    }
}
