//! Issues short-lived LiveKit join tokens. The LiveKit API secret never leaves this process, and
//! the server, not the app, says who the person in the call is.

use std::{
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode, header},
};
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use serde::{Deserialize, Serialize};

use crate::{
    AppState,
    accounts::AuthUser,
    chat::{ApiError, ApiResult, chat, internal},
};

const TOKEN_TTL_SECS: u64 = 3600;

#[derive(Clone)]
pub struct VoiceConfig {
    pub api_key: String,
    pub api_secret: String,
    /// Overrides the ws:// address worked out from the request, e.g. for wss://.
    pub public_url: Option<String>,
    pub livekit_port: u16,
}

impl VoiceConfig {
    /// `LIVEKIT_KEYS` uses LiveKit's own `"<key>: <secret>"` format, so one `.env` file serves both
    /// the media server and this one. `None` when it is not set: calls are then off.
    pub fn from_env() -> Result<Option<Self>, String> {
        let Ok(keys) = std::env::var("LIVEKIT_KEYS") else { return Ok(None) };
        let (api_key, api_secret) = parse_keys(&keys)?;
        let livekit_port = match std::env::var("LIVEKIT_PORT") {
            Ok(port) => port.parse().map_err(|_| "LIVEKIT_PORT is not a port number")?,
            Err(_) => 7880,
        };
        let public_url = std::env::var("LIVEKIT_PUBLIC_URL").ok().filter(|url| !url.is_empty());
        Ok(Some(Self { api_key, api_secret, public_url, livekit_port }))
    }
}

fn parse_keys(raw: &str) -> Result<(String, String), String> {
    let first = raw.split(',').next().unwrap_or_default();
    let (key, secret) = first.split_once(':').ok_or("LIVEKIT_KEYS must look like \"<key>: <secret>\"")?;
    let (key, secret) = (key.trim(), secret.trim());
    if key.is_empty() || secret.is_empty() {
        return Err("LIVEKIT_KEYS has an empty key or secret".into());
    }
    Ok((key.to_owned(), secret.to_owned()))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenRequest {
    /// A voice channel, or a direct message to call in.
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

/// `192.0.2.4:3001` -> `192.0.2.4`, `[::1]:3001` -> `[::1]`.
fn host_without_port(host: &str) -> &str {
    if host.starts_with('[') {
        return host.split_inclusive(']').next().unwrap_or(host);
    }
    host.rsplit_once(':').map_or(host, |(name, _)| name)
}

/// `POST /api/voice/token`: a pass into one voice channel's LiveKit room.
pub async fn issue_token(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    headers: HeaderMap,
    Json(request): Json<TokenRequest>,
) -> ApiResult<TokenResponse> {
    crate::moderation::ensure_active(&user)?;
    let config = state
        .voice
        .as_ref()
        .ok_or(ApiError(StatusCode::SERVICE_UNAVAILABLE, "Calls are not set up on this server."))?;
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
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |elapsed| elapsed.as_secs());
    let room = format!("voice-{id}");
    let claims = Claims {
        iss: config.api_key.clone(),
        sub: format!("{}-{device}", user.id),
        name,
        nbf: now,
        exp: now + TOKEN_TTL_SECS,
        video: VideoGrant { room: room.clone(), room_join: true, can_publish: true, can_subscribe: true },
    };
    let token = encode(&Header::new(Algorithm::HS256), &claims, &EncodingKey::from_secret(config.api_secret.as_bytes()))
        .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "The server could not sign a call pass."))?;
    // Point people at whichever address they used to reach us.
    let url = config.public_url.clone().unwrap_or_else(|| {
        let host = headers.get(header::HOST).and_then(|value| value.to_str().ok()).map_or("127.0.0.1", host_without_port);
        format!("ws://{host}:{}", config.livekit_port)
    });
    Ok(Json(TokenResponse { url, token, room }))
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
        assert_eq!(parse_keys("APIabc: secretxyz").unwrap(), ("APIabc".into(), "secretxyz".into()));
        assert!(parse_keys("no-colon").is_err());
        assert!(parse_keys(": s").is_err());
    }
}
