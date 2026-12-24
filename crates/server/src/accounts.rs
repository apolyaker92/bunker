//! Accounts: register with the community's invite code, sign in with a username
//! and password, and keep a session token. No email address is needed or stored.
//!
//! Passwords are hashed with Argon2id. Only a SHA-256 hash of each session token
//! is stored. Repeated failures are throttled per username and per address.

use std::{
    net::SocketAddr,
    sync::{Arc, OnceLock},
    time::Duration,
};

use argon2::{
    Argon2,
    password_hash::{PasswordHasher, PasswordVerifier, phc::PasswordHash},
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

use crate::{
    chat::{ApiError, ApiResult, Chat, chat, internal},
    db::now_ms,
    AppState,
};

const SESSION_DAYS: i64 = 30;
const FAILURE_WINDOW: Duration = Duration::from_secs(5 * 60);
const MAX_USER_FAILURES: usize = 8;
const MAX_ADDRESS_FAILURES: usize = 30;

/// The signed-in person for a request.
#[derive(Clone, Debug)]
pub struct AuthUser {
    pub id: i64,
    pub username: String,
    pub display_name: String,
    pub role: String,
    pub avatar_at: Option<i64>,
    /// Hash of the session token this request used.
    pub session: String,
    pub timeout_until: Option<i64>,
    /// An owner: an admin whose rights cannot be taken away.
    pub owner: bool,
}

impl AuthUser {
    /// When the current timeout ends, if there is one.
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

/// Invite codes are matched ignoring case, dashes and spaces.
pub fn invite_hash(code: &str) -> String {
    let normal: String = code
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_uppercase())
        .collect();
    token_hash(&normal)
}

/// Adds invite hashes (one per line) from a file; ones already known are skipped.
pub async fn import_invites(chat: &Chat, text: &str) -> usize {
    let mut added = 0;
    for line in text.lines().map(str::trim) {
        if line.len() != 64 || !line.chars().all(|c| c.is_ascii_hexdigit()) {
            continue;
        }
        let done =
            sqlx::query("INSERT OR IGNORE INTO invites (code_hash, created_at) VALUES (?, ?)")
                .bind(line.to_ascii_lowercase())
                .bind(now_ms())
                .execute(&chat.db)
                .await;
        added += done.map_or(0, |done| done.rows_affected() as usize);
    }
    added
}

fn new_token() -> String {
    let mut bytes = [0u8; 32];
    rand::fill(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

/// One check takes 19 MB, so only a few run at a time.
static HASHING: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(3);

async fn hashing<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    let turn = HASHING.acquire().await.ok()?;
    tokio::task::spawn_blocking(move || {
        // Kept until the work is done, even if whoever asked has hung up
        let _turn = turn;
        f()
    })
    .await
    .map_err(|error| eprintln!("password hashing task failed: {error}"))
    .ok()
}

pub(crate) async fn hash_password(password: String) -> Result<String, ApiError> {
    let hashed = hashing(move || Argon2::default().hash_password(password.as_bytes()).map(|hash| hash.to_string())).await;
    hashed.and_then(|h| h.map_err(|error| eprintln!("password hashing failed: {error}")).ok()).ok_or(ApiError(
        StatusCode::INTERNAL_SERVER_ERROR,
        "The server could not process that password. Try again in a moment.",
    ))
}

/// Without a stored hash (no such account) this is as slow, so that it does not reveal which names exist.
async fn verify_password(password: String, stored: Option<String>) -> bool {
    hashing(move || {
        let known = stored.is_some();
        let stored = stored.unwrap_or_else(|| dummy_hash().to_owned());
        let right = PasswordHash::new(&stored).is_ok_and(|parsed| Argon2::default().verify_password(password.as_bytes(), &parsed).is_ok());
        right && known
    })
    .await
    .unwrap_or(false)
}

fn dummy_hash() -> &'static str {
    static HASH: OnceLock<String> = OnceLock::new();
    HASH.get_or_init(|| {
        Argon2::default()
            .hash_password(b"not-a-real-password")
            .map(|hash| hash.to_string())
            .unwrap_or_default()
    })
}

fn valid_username(name: &str) -> bool {
    (3..=24).contains(&name.len())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.' || c == '-')
}

pub(crate) fn clean_display_name(raw: &str) -> Option<String> {
    let name = raw.trim();
    (!name.is_empty() && name.chars().count() <= 32 && !name.chars().any(char::is_control))
        .then(|| name.to_owned())
}

pub(crate) fn valid_password(password: &str) -> bool {
    (8..=128).contains(&password.chars().count())
}

/// Who is calling, as an address string. Tests that call the router directly
/// have no address and all count as "local".
pub struct ClientAddress(String);

impl<S: Send + Sync> FromRequestParts<S> for ClientAddress {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        let address = parts
            .extensions
            .get::<ConnectInfo<SocketAddr>>()
            .map_or_else(|| "local".to_owned(), |info| info.0.ip().to_string());
        Ok(Self(address))
    }
}

async fn start_session(chat: &Chat, user_id: i64) -> Result<String, ApiError> {
    let token = new_token();
    let now = now_ms();
    sqlx::query(
        "INSERT INTO sessions (token_hash, user_id, created_at, expires_at) VALUES (?, ?, ?, ?)",
    )
    .bind(token_hash(&token))
    .bind(user_id)
    .bind(now)
    .bind(now + SESSION_DAYS * 24 * 60 * 60 * 1000)
    .execute(&chat.db)
    .await
    .map_err(|error| {
        eprintln!("database error: {error}");
        ApiError(StatusCode::INTERNAL_SERVER_ERROR, "The server had a database problem. Try again in a moment.")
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
        Self { username, password, display_name: None, invite_code }
    }
}

pub async fn register(State(state): State<Arc<AppState>>, address: ClientAddress, Json(request): Json<RegisterRequest>) -> ApiResult<serde_json::Value> {
    let chat = chat(&state);
    // The first account gets the server, so it is made with the setup code
    if chat.setup_code.lock().map_or(true, |code| code.is_some()) {
        return Err(ApiError(StatusCode::FORBIDDEN, "This server is not set up yet. Whoever runs it has to do that first."));
    }
    create_account(chat, address, request).await
}

/// Refuses the names in `CHAT_OWNERS`: whoever had one would own the server.
async fn ensure_not_reserved(chat: &Chat, name: &str) -> Result<(), ApiError> {
    if !chat.owners.contains(&name.to_lowercase()) {
        return Ok(());
    }
    let first = sqlx::query_scalar::<_, i64>("SELECT NOT EXISTS (SELECT 1 FROM users)").fetch_one(&chat.db).await.map_err(internal)?;
    if first != 0 { Ok(()) } else { Err(ApiError(StatusCode::FORBIDDEN, "That username is reserved for the server's owner.")) }
}

pub(crate) async fn create_account(chat: &Chat, ClientAddress(address): ClientAddress, request: RegisterRequest) -> ApiResult<serde_json::Value> {
    if !chat.allow(
        &format!("register:{address}"),
        10,
        Duration::from_secs(3600),
    ) {
        return Err(ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            "Too many attempts. Try again later.",
        ));
    }
    // The shared access code always works; otherwise it must be an unused one-time code.
    let master = secrets_match(&request.invite_code, &chat.settings().invite_code);
    let invite = invite_hash(&request.invite_code);
    if !master {
        let known = sqlx::query("SELECT 1 FROM invites WHERE code_hash = ? AND used_at IS NULL")
            .bind(&invite)
            .fetch_optional(&chat.db)
            .await
            .map_err(|error| {
                eprintln!("database error: {error}");
                ApiError(StatusCode::INTERNAL_SERVER_ERROR, "The server had a database problem. Try again in a moment.")
            })?;
        if known.is_none() {
            return Err(ApiError(
                StatusCode::FORBIDDEN,
                "That invite code is not right.",
            ));
        }
    }
    if !valid_username(&request.username) {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "Usernames are 3 to 24 letters, digits, dots, dashes or underscores.",
        ));
    }
    if !valid_password(&request.password) {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "Passwords are 8 to 128 characters.",
        ));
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
        let claimed =
            sqlx::query("UPDATE invites SET used_at = ? WHERE code_hash = ? AND used_at IS NULL")
                .bind(now_ms())
                .bind(&invite)
                .execute(&chat.db)
                .await
                .map(|done| done.rows_affected() == 1)
                .unwrap_or(false);
        if !claimed {
            return Err(ApiError(
                StatusCode::FORBIDDEN,
                "That invite code is not right.",
            ));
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
    let too_many = ApiError(StatusCode::TOO_MANY_REQUESTS, "Too many attempts. Wait a few minutes and try again.");
    // Counted before the check and taken back if it was right, so that guesses sent all at once count too
    let address_key = format!("login-address:{address}");
    if !chat.allow(&address_key, MAX_ADDRESS_FAILURES, FAILURE_WINDOW) {
        return Err(too_many);
    }
    if !valid_username(&request.username) {
        return Err(wrong);
    }
    let user_key = format!("login:{}", request.username.to_lowercase());
    if !chat.allow(&user_key, MAX_USER_FAILURES, FAILURE_WINDOW) {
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

pub async fn logout(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
) -> ApiResult<serde_json::Value> {
    let chat = chat(&state);
    sqlx::query("DELETE FROM sessions WHERE token_hash = ?")
        .bind(&user.session)
        .execute(&chat.db)
        .await
        .map_err(|error| {
            eprintln!("database error: {error}");
            ApiError(StatusCode::INTERNAL_SERVER_ERROR, "The server had a database problem. Try again in a moment.")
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

/// `POST /api/auth/password`: change your own password. Needs the current one,
/// and signs every other device out (this one stays signed in).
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
            ApiError(StatusCode::INTERNAL_SERVER_ERROR, "The server had a database problem. Try again in a moment.")
        })?
        .get::<String, _>("password_hash");
    if !verify_password(request.current_password.clone(), Some(stored)).await {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "That is not your current password.",
        ));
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
        ApiError(StatusCode::INTERNAL_SERVER_ERROR, "The server had a database problem. Try again in a moment.")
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

/// Looks a session token up. Used by the extractor and by the WebSocket.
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
        ApiError(StatusCode::INTERNAL_SERVER_ERROR, "The server had a database problem. Try again in a moment.")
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

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<AppState>,
    ) -> Result<Self, Self::Rejection> {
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

/// `PATCH /api/users/me`: change my username (what I sign in with) and/or my
/// display name (what people see). Signed-in sessions stay valid.
pub async fn update_me(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Json(request): Json<ProfileRequest>,
) -> ApiResult<serde_json::Value> {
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
