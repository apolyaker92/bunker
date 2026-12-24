//! Hashing and checking passwords.

use crate::error::ApiError;
use argon2::{
    Argon2,
    password_hash::{PasswordHasher, PasswordVerifier, phc::PasswordHash},
};
use axum::http::StatusCode;
use std::sync::OnceLock;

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
    let hashed = hashing(move || {
        Argon2::default()
            .hash_password(password.as_bytes())
            .map(|hash| hash.to_string())
    })
    .await;
    hashed
        .and_then(|h| h.map_err(|error| eprintln!("password hashing failed: {error}")).ok())
        .ok_or(ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "The server could not process that password. Try again in a moment.",
        ))
}

/// Without a stored hash (no such account) this is as slow, so that it does not reveal which names exist.
pub(crate) async fn verify_password(password: String, stored: Option<String>) -> bool {
    hashing(move || {
        let known = stored.is_some();
        let stored = stored.unwrap_or_else(|| dummy_hash().to_owned());
        let right = PasswordHash::new(&stored)
            .is_ok_and(|parsed| Argon2::default().verify_password(password.as_bytes(), &parsed).is_ok());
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

pub(crate) fn valid_password(password: &str) -> bool {
    (8..=128).contains(&password.chars().count())
}
