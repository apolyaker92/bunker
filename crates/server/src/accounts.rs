//! Accounts: register with the community's invite code, sign in with a username
//! and password, and keep a session token. No email address is needed or stored.
//!
//! Passwords are hashed with Argon2id. Only a SHA-256 hash of each session token
//! is stored. Repeated failures are throttled per username and per address.

use crate::passwords::hash_password;
use crate::passwords::valid_password;
use crate::passwords::verify_password;
use crate::{
    AppState,
    chat::{Chat, chat},
    db::now_ms,
    error::{ApiError, ApiResult, internal},
};
use axum::{
    Json,
    extract::{ConnectInfo, FromRequestParts, State},
    http::{StatusCode, header, request::Parts},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use sqlx::Row;
use std::{
    net::{IpAddr, SocketAddr},
    sync::Arc,
    time::Duration,
};

const SESSION_DAYS: i64 = 30;

const FAILURE_WINDOW: Duration = Duration::from_secs(5 * 60);

/// For one name from one address: a stranger must not be able to keep someone else out.
const MAX_USER_FAILURES: usize = 8;

/// For one name from anywhere.
const MAX_NAME_FAILURES: usize = 200;

const MAX_ADDRESS_FAILURES: usize = 30;

#[test]
fn an_ipv6_network_counts_as_one_visitor() {
    let one = |ip: &str| one_visitor(ip.parse().unwrap());
    assert_eq!(one("2001:db8:1:2:3::4"), one("2001:db8:1:2:ffff::9"));
    assert_ne!(one("2001:db8:1:2::4"), one("2001:db8:1:3::4"));
    assert_eq!(one("::ffff:192.0.2.7"), "192.0.2.7");
}

#[test]
fn names_cannot_turn_the_text_around_them() {
    assert_eq!(clean_display_name("\u{202e} Ann\u{200f}").as_deref(), Some("Ann"));
    assert_eq!(clean_display_name("\u{202e}"), None);
}

#[derive(Clone, Debug)]
pub struct AuthUser {
    pub id: i64,
    pub username: String,
    pub display_name: String,
    pub role: String,
    pub avatar_at: Option<i64>,
    pub session: String,
    pub timeout_until: Option<i64>,
    pub owner: bool,
}

impl AuthUser {
    pub fn require_admin(&self) -> Result<(), ApiError> {
        if self.role == "admin" {
            Ok(())
        } else {
            Err(ApiError(StatusCode::FORBIDDEN, "Only an admin can do that."))
        }
    }

    pub fn timed_out(&self) -> Option<i64> {
        self.timeout_until.filter(|until| *until > now_ms())
    }

    pub fn public(&self) -> serde_json::Value {
        json!({
            "id": self.id,
            "username": self.username,
            "displayName": self.display_name,
            "role": self.role,
            "avatarAt": self.avatar_at,
            "timeoutUntil": self.timed_out(),
            "owner": self.owner,
        })
    }
}

/// Compares in time that depends only on length, not on where a mismatch is.
pub(crate) fn secrets_match(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn token_hash(token: &str) -> String {
    Sha256::digest(token.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

pub fn invite_hash(code: &str) -> String {
    let normal: String = code
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_uppercase())
        .collect();
    token_hash(&normal)
}

fn new_token() -> String {
    let mut bytes = [0u8; 32];
    rand::fill(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

fn valid_username(name: &str) -> bool {
    (3..=24).contains(&name.len())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.' || c == '-')
}

/// Characters nobody sees that change the direction of the text around them. With one, "photo\u{202e}gnp.exe" looks
/// like a picture.
pub(crate) fn turns_text(c: char) -> bool {
    matches!(c, '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

pub(crate) fn clean_display_name(raw: &str) -> Option<String> {
    let name = raw.replace(turns_text, "");
    let name = name.trim();
    (!name.is_empty() && name.chars().count() <= 32 && !name.chars().any(char::is_control)).then(|| name.to_owned())
}

/// Whoever has one IPv6 address has a whole network of them, and all of those count as one.
fn one_visitor(ip: IpAddr) -> String {
    match ip.to_canonical() {
        IpAddr::V6(ip) => {
            let [a, b, c, d, ..] = ip.segments();
            format!("{a:x}:{b:x}:{c:x}:{d:x}::/64")
        }
        ip => ip.to_string(),
    }
}

/// Who is calling, as an address string. Tests that call the router directly
/// have no address and all count as "local".
pub struct ClientAddress(pub String);

impl<S: Send + Sync> FromRequestParts<S> for ClientAddress {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        let address = parts
            .extensions
            .get::<ConnectInfo<SocketAddr>>()
            .map_or_else(|| "local".to_owned(), |info| one_visitor(info.0.ip()));
        Ok(Self(address))
    }
}

async fn start_session(chat: &Chat, user_id: i64) -> Result<String, ApiError> {
    let token = new_token();
    let now = now_ms();
    sqlx::query("INSERT INTO sessions (token_hash, user_id, created_at, expires_at) VALUES (?, ?, ?, ?)")
        .bind(token_hash(&token))
        .bind(user_id)
        .bind(now)
        .bind(now + SESSION_DAYS * 24 * 60 * 60 * 1000)
        .execute(&chat.db)
        .await
        .map_err(|error| {
            eprintln!("database error: {error}");
            ApiError(
                StatusCode::INTERNAL_SERVER_ERROR,
                "The server had a database problem. Try again in a moment.",
            )
        })?;
    Ok(token)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegisterRequest {
    username: String,
    password: String,
    display_name: Option<String>,
    invite_code: String,
}

impl RegisterRequest {
    pub fn new(username: String, password: String, invite_code: String) -> Self {
        Self {
            username,
            password,
            display_name: None,
            invite_code,
        }
    }
}

pub async fn register(
    State(state): State<Arc<AppState>>,
    address: ClientAddress,
    Json(request): Json<RegisterRequest>,
) -> ApiResult<serde_json::Value> {
    let chat = chat(&state);
    // The first account gets the server, so it is made with the setup code
    if chat.setup_code.lock().map_or(true, |code| code.is_some()) {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "This server is not set up yet. Whoever runs it has to do that first.",
        ));
    }
    create_account(chat, address, request).await
}

/// Refuses the names in `CHAT_OWNERS`: whoever had one would own the server.
async fn ensure_not_reserved(chat: &Chat, name: &str) -> Result<(), ApiError> {
    if !chat.owners.contains(&name.to_lowercase()) {
        return Ok(());
    }
    let first = sqlx::query_scalar::<_, i64>("SELECT NOT EXISTS (SELECT 1 FROM users)")
        .fetch_one(&chat.db)
        .await
        .map_err(internal)?;
    if first != 0 {
        Ok(())
    } else {
        Err(ApiError(
            StatusCode::FORBIDDEN,
            "That username is reserved for the server's owner.",
        ))
    }
}

pub(crate) async fn create_account(
    chat: &Chat,
    ClientAddress(address): ClientAddress,
    request: RegisterRequest,
) -> ApiResult<serde_json::Value> {
    if !chat.allow(&format!("register:{address}"), 10, Duration::from_secs(3600)) {
        return Err(ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            "Too many attempts. Try again later.",
        ));
    }
    let master = secrets_match(&request.invite_code, &chat.settings().invite_code);
    let invite = invite_hash(&request.invite_code);
    if !master {
        let known = sqlx::query("SELECT 1 FROM invites WHERE code_hash = ? AND used_at IS NULL")
            .bind(&invite)
            .fetch_optional(&chat.db)
            .await
            .map_err(|error| {
                eprintln!("database error: {error}");
                ApiError(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "The server had a database problem. Try again in a moment.",
                )
            })?;
        if known.is_none() {
            return Err(ApiError(StatusCode::FORBIDDEN, "That invite code is not right."));
        }
    }
    if !valid_username(&request.username) {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "Usernames are 3 to 24 letters, digits, dots, dashes or underscores.",
        ));
    }
    if !valid_password(&request.password) {
        return Err(ApiError(StatusCode::BAD_REQUEST, "Passwords are 8 to 128 characters."));
    }
    ensure_not_reserved(chat, &request.username).await?;
    let display_name = match &request.display_name {
        Some(name) => clean_display_name(name).ok_or(ApiError(
            StatusCode::BAD_REQUEST,
            "Display names are 1 to 32 characters.",
        ))?,
        None => request.username.clone(),
    };

    // Claim the one-time code before creating anything, so two people cannot
    // both use it; give it back if the account then fails to be created.
    if !master {
        let claimed = sqlx::query("UPDATE invites SET used_at = ? WHERE code_hash = ? AND used_at IS NULL")
            .bind(now_ms())
            .bind(&invite)
            .execute(&chat.db)
            .await
            .map(|done| done.rows_affected() == 1)
            .unwrap_or(false);
        if !claimed {
            return Err(ApiError(StatusCode::FORBIDDEN, "That invite code is not right."));
        }
    }
    let release = || async {
        if !master {
            let _ = sqlx::query("UPDATE invites SET used_at = NULL WHERE code_hash = ?")
                .bind(&invite)
                .execute(&chat.db)
                .await;
        }
    };
    let hash = match hash_password(request.password).await {
        Ok(hash) => hash,
        Err(error) => {
            release().await;
            return Err(error);
        }
    };
    // The first account becomes the admin, decided inside the insert itself so
    // two simultaneous sign-ups cannot both claim it.
    let inserted = sqlx::query(
        "INSERT INTO users (username, display_name, password_hash, role, created_at) \
         VALUES (?, ?, ?, (SELECT CASE WHEN COUNT(*) = 0 THEN 'admin' ELSE 'member' END FROM users), ?) \
         RETURNING id, role",
    )
    .bind(&request.username)
    .bind(&display_name)
    .bind(&hash)
    .bind(now_ms())
    .fetch_one(&chat.db)
    .await;
    let row = match inserted {
        Ok(row) => row,
        Err(sqlx::Error::Database(error)) if error.is_unique_violation() => {
            release().await;
            return Err(ApiError(StatusCode::CONFLICT, "That username is taken."));
        }
        Err(error) => {
            release().await;
            eprintln!("database error: {error}");
            return Err(ApiError(
                StatusCode::INTERNAL_SERVER_ERROR,
                "The server had a database problem. Try again in a moment.",
            ));
        }
    };
    let id: i64 = row.get("id");
    if !master {
        let _ = sqlx::query("UPDATE invites SET used_by = ? WHERE code_hash = ?")
            .bind(id)
            .bind(&invite)
            .execute(&chat.db)
            .await;
    }
    // What was said before they came is not news to them
    let _ = sqlx::query(
        "INSERT OR IGNORE INTO read_state (user_id, channel_id, last_read_id) \
         SELECT ?, channel_id, MAX(id) FROM messages GROUP BY channel_id",
    )
    .bind(id)
    .execute(&chat.db)
    .await;
    let token = start_session(chat, id).await?;
    Ok(Json(json!({
        "token": token,
        "user": {
            "id": id,
            "username": request.username,
            "displayName": display_name,
            "role": row.get::<String, _>("role"),
            "avatarAt": serde_json::Value::Null,
        },
    })))
}

#[derive(Deserialize)]
pub struct LoginRequest {
    username: String,
    password: String,
}

pub async fn login(
    State(state): State<Arc<AppState>>,
    ClientAddress(address): ClientAddress,
    Json(request): Json<LoginRequest>,
) -> ApiResult<serde_json::Value> {
    let chat = chat(&state);
    let wrong = ApiError(StatusCode::UNAUTHORIZED, "Wrong username or password.");
    let too_many = ApiError(
        StatusCode::TOO_MANY_REQUESTS,
        "Too many attempts. Wait a few minutes and try again.",
    );
    // Counted before the check and taken back if it was right, so that guesses sent all at once count too
    let address_key = format!("login-address:{address}");
    if !chat.allow(&address_key, MAX_ADDRESS_FAILURES, FAILURE_WINDOW) {
        return Err(too_many);
    }
    if !valid_username(&request.username) {
        return Err(wrong);
    }
    let name = request.username.to_lowercase();
    let (user_key, name_key) = (format!("login:{address}:{name}"), format!("login-name:{name}"));
    if !chat.allow(&user_key, MAX_USER_FAILURES, FAILURE_WINDOW)
        || !chat.allow(&name_key, MAX_NAME_FAILURES, FAILURE_WINDOW)
    {
        return Err(too_many);
    }
    let found = sqlx::query(
        "SELECT id, username, display_name, role, avatar_at, disabled_at, password_hash, timeout_until, owner FROM users WHERE username = ?",
    )
    .bind(&request.username)
    .fetch_optional(&chat.db)
    .await
    .map_err(|error| {
        eprintln!("database error: {error}");
        ApiError(StatusCode::INTERNAL_SERVER_ERROR, "The server had a database problem. Try again in a moment.")
    })?;
    let stored = found.as_ref().map(|row| row.get::<String, _>("password_hash"));
    let correct = verify_password(request.password, stored).await;
    let Some(row) = found.filter(|_| correct) else {
        return Err(wrong);
    };
    chat.clear(&user_key);
    chat.take_back(&name_key);
    chat.take_back(&address_key);
    if row.get::<Option<i64>, _>("disabled_at").is_some() {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "This account has been disabled. Ask an admin.",
        ));
    }
    let id: i64 = row.get("id");
    let token = start_session(chat, id).await?;
    Ok(Json(json!({
        "token": token,
        "user": {
            "id": id,
            "username": row.get::<String, _>("username"),
            "displayName": row.get::<String, _>("display_name"),
            "role": row.get::<String, _>("role"),
            "avatarAt": row.get::<Option<i64>, _>("avatar_at"),
            "timeoutUntil": row.get::<Option<i64>, _>("timeout_until").filter(|until| *until > now_ms()),
            "owner": row.get::<i64, _>("owner") != 0,
        },
    })))
}

pub async fn logout(State(state): State<Arc<AppState>>, user: AuthUser) -> ApiResult<serde_json::Value> {
    let chat = chat(&state);
    sqlx::query("DELETE FROM sessions WHERE token_hash = ?")
        .bind(&user.session)
        .execute(&chat.db)
        .await
        .map_err(|error| {
            eprintln!("database error: {error}");
            ApiError(
                StatusCode::INTERNAL_SERVER_ERROR,
                "The server had a database problem. Try again in a moment.",
            )
        })?;
    chat.hub.publish(json!({
        "type": "sessions_revoked", "userId": user.id, "only": user.session,
    }));
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangePassword {
    current_password: String,
    new_password: String,
}

/// Signs every other device out.
pub async fn change_password(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Json(request): Json<ChangePassword>,
) -> ApiResult<serde_json::Value> {
    let chat = chat(&state);
    let key = format!("pwchange:{}", user.id);
    if !valid_password(&request.new_password) {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "The new password needs 8 to 128 characters.",
        ));
    }
    if !chat.allow(&key, 5, Duration::from_secs(15 * 60)) {
        return Err(ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            "Too many wrong tries. Wait a few minutes and try again.",
        ));
    }
    let stored = sqlx::query("SELECT password_hash FROM users WHERE id = ?")
        .bind(user.id)
        .fetch_one(&chat.db)
        .await
        .map_err(|error| {
            eprintln!("database error: {error}");
            ApiError(
                StatusCode::INTERNAL_SERVER_ERROR,
                "The server had a database problem. Try again in a moment.",
            )
        })?
        .get::<String, _>("password_hash");
    if !verify_password(request.current_password.clone(), Some(stored)).await {
        return Err(ApiError(StatusCode::FORBIDDEN, "That is not your current password."));
    }
    chat.clear(&key);
    if request.new_password == request.current_password {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "Pick a password that is different from the current one.",
        ));
    }
    let hash = hash_password(request.new_password).await?;
    let failed = |error: sqlx::Error| {
        eprintln!("database error: {error}");
        ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "The server had a database problem. Try again in a moment.",
        )
    };
    sqlx::query("UPDATE users SET password_hash = ? WHERE id = ?")
        .bind(hash)
        .bind(user.id)
        .execute(&chat.db)
        .await
        .map_err(failed)?;
    sqlx::query("DELETE FROM sessions WHERE user_id = ? AND token_hash != ?")
        .bind(user.id)
        .bind(&user.session)
        .execute(&chat.db)
        .await
        .map_err(failed)?;
    chat.hub.publish(json!({
        "type": "sessions_revoked", "userId": user.id, "keep": user.session,
    }));
    Ok(Json(json!({ "ok": true })))
}

pub async fn me(user: AuthUser) -> ApiResult<serde_json::Value> {
    Ok(Json(json!({ "user": user.public() })))
}

pub async fn authenticate(chat: &Chat, token: &str) -> Result<AuthUser, ApiError> {
    let hash = token_hash(token);
    let row = sqlx::query(
        "SELECT u.id, u.username, u.display_name, u.role, u.avatar_at, u.timeout_until, u.owner FROM sessions s \
         JOIN users u ON u.id = s.user_id WHERE s.token_hash = ? AND s.expires_at > ? \
         AND u.disabled_at IS NULL",
    )
    .bind(&hash)
    .bind(now_ms())
    .fetch_optional(&chat.db)
    .await
    .map_err(|error| {
        eprintln!("database error: {error}");
        ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "The server had a database problem. Try again in a moment.",
        )
    })?
    .ok_or(ApiError(StatusCode::UNAUTHORIZED, "Please sign in again."))?;
    Ok(AuthUser {
        id: row.get("id"),
        username: row.get("username"),
        display_name: row.get("display_name"),
        role: row.get("role"),
        avatar_at: row.get("avatar_at"),
        session: hash,
        timeout_until: row.get("timeout_until"),
        owner: row.get::<i64, _>("owner") != 0,
    })
}

impl FromRequestParts<Arc<AppState>> for AuthUser {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &Arc<AppState>) -> Result<Self, Self::Rejection> {
        let chat = chat(state);
        let token = parts
            .headers
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.strip_prefix("Bearer "))
            .ok_or(ApiError(StatusCode::UNAUTHORIZED, "Please sign in."))?;
        authenticate(chat, token).await
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileRequest {
    username: Option<String>,
    display_name: Option<String>,
}

pub async fn update_me(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Json(request): Json<ProfileRequest>,
) -> ApiResult<serde_json::Value> {
    crate::moderation::ensure_active(&user)?;
    let chat = chat(&state);
    if request.username.is_none() && request.display_name.is_none() {
        return Err(ApiError(StatusCode::BAD_REQUEST, "Nothing to change."));
    }
    let username = match request.username.as_deref().map(str::trim) {
        Some(name) if !valid_username(name) => {
            return Err(ApiError(
                StatusCode::BAD_REQUEST,
                "Usernames are 3 to 24 letters, digits, dots, dashes or underscores.",
            ));
        }
        Some(name) => Some(name.to_owned()),
        None => None,
    };
    let display_name = match request.display_name.as_deref() {
        Some(name) => Some(clean_display_name(name).ok_or(ApiError(
            StatusCode::BAD_REQUEST,
            "Display names are 1 to 32 characters.",
        ))?),
        None => None,
    };
    if !chat.allow(&format!("profile:{}", user.id), 10, Duration::from_secs(60)) {
        return Err(ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            "Slow down. Try again in a minute.",
        ));
    }
    if let Some(name) = username.as_deref().filter(|_| !user.owner) {
        ensure_not_reserved(chat, name).await?;
    }
    let result = sqlx::query(
        "UPDATE users SET username = COALESCE(?, username), \
         display_name = COALESCE(?, display_name) WHERE id = ?",
    )
    .bind(&username)
    .bind(&display_name)
    .bind(user.id)
    .execute(&chat.db)
    .await;
    match result {
        Ok(_) => {}
        Err(sqlx::Error::Database(error)) if error.is_unique_violation() => {
            return Err(ApiError(StatusCode::CONFLICT, "That username is taken."));
        }
        Err(error) => {
            eprintln!("database error: {error}");
            return Err(ApiError(
                StatusCode::INTERNAL_SERVER_ERROR,
                "The server had a database problem. Try again in a moment.",
            ));
        }
    }
    let username = username.unwrap_or(user.username);
    let display_name = display_name.unwrap_or(user.display_name);
    chat.hub.publish(json!({
        "type": "user_update",
        "userId": user.id,
        "username": username,
        "displayName": display_name,
    }));
    Ok(Json(json!({
        "user": {
            "id": user.id,
            "username": username,
            "displayName": display_name,
            "role": user.role,
            "avatarAt": user.avatar_at,
        },
    })))
}
