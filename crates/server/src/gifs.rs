//! A GIF browser: the GIFs the group has already shared, and, when the server
//! has a Giphy key, a search of Giphy.
//!
//! Search words go to Giphy through the server (so the key stays here). A GIF that
//! someone picks is copied onto this server by their app, so everyone else sees
//! it without ever contacting Giphy.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};

use axum::{
    Extension, Json,
    extract::{Query, State},
    http::StatusCode,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;

use crate::{
    accounts::AuthUser,
    chat::{ApiError, ApiResult, chat, internal},
    AppState,
};

const RESULTS: usize = 24;

/// A free Giphy key allows about 100 searches an hour. A key that has been told
/// "too many" (or refused) rests for an hour while the next key is used.
const REST: Duration = Duration::from_secs(60 * 60);

pub(crate) struct GiphyConfig {
    base: String,
    /// In the order to try them.
    keys: Mutex<Vec<String>>,
    resting: Mutex<HashMap<String, Instant>>,
}

impl Default for GiphyConfig {
    fn default() -> Self {
        Self::new("https://api.giphy.com".into(), Vec::new())
    }
}

impl GiphyConfig {
    pub(crate) fn new(base: String, keys: Vec<String>) -> Self {
        Self {
            base,
            keys: Mutex::new(keys),
            resting: Mutex::default(),
        }
    }

    pub(crate) fn set_keys(&self, keys: Vec<String>) {
        *self.keys.lock().unwrap_or_else(|e| e.into_inner()) = keys;
    }

    fn keys(&self) -> Vec<String> {
        self.keys.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn usable_keys(&self) -> Vec<String> {
        let Ok(mut resting) = self.resting.lock() else {
            return self.keys();
        };
        resting.retain(|_, until| *until > Instant::now());
        self.keys().into_iter().filter(|key| !resting.contains_key(key)).collect()
    }

    fn rest_key(&self, key: &str) {
        if let Ok(mut resting) = self.resting.lock() {
            resting.insert(key.to_owned(), Instant::now() + REST);
        }
    }
}

fn client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .timeout(Duration::from_secs(8))
            .build()
            .expect("an HTTP client")
    })
}

/// Only Giphy's own picture hosts: apps download from these addresses, so a
/// result must never point anywhere else.
pub fn allowed_host(url: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return false;
    };
    if parsed.scheme() != "https" {
        return false;
    }
    let Some(host) = parsed.host_str() else {
        return false;
    };
    host == "i.giphy.com"
        || (host.starts_with("media")
            && host.ends_with(".giphy.com")
            && host[..host.len() - ".giphy.com".len()]
                .chars()
                .all(|c| c.is_ascii_alphanumeric()))
}

/// One Giphy result in the shape the app uses, or nothing if it is not usable.
fn map_gif(item: &Value) -> Option<Value> {
    let images = &item["images"];
    let preview = images["fixed_height_small"]["url"]
        .as_str()
        .or_else(|| images["fixed_height"]["url"].as_str())?;
    let full = images["downsized"]["url"]
        .as_str()
        .or_else(|| images["fixed_height"]["url"].as_str())?;
    if !allowed_host(preview) || !allowed_host(full) {
        return None;
    }
    Some(json!({
        "id": item["id"].as_str()?,
        "title": item["title"].as_str().unwrap_or("").chars().take(120).collect::<String>(),
        "previewUrl": preview,
        "url": full,
    }))
}

/// `GET /api/gifs/config`: whether web search is set up here.
pub async fn config(
    Extension(giphy): Extension<Arc<GiphyConfig>>,
    _user: AuthUser,
) -> ApiResult<Value> {
    Ok(Json(
        json!({ "search": !giphy.keys().is_empty(), "provider": "giphy" }),
    ))
}

#[derive(Deserialize)]
pub struct SharedQuery {
    before: Option<i64>,
}

/// `GET /api/gifs/shared`: GIFs that were sent in chat, newest first.
pub async fn shared(
    State(state): State<Arc<AppState>>,
    _user: AuthUser,
    Query(query): Query<SharedQuery>,
) -> ApiResult<Value> {
    let chat = chat(&state);
    let rows = sqlx::query(
        "SELECT a.id AS media_id, a.size AS size, u.display_name AS by_name, MAX(m.created_at) AS ts \
         FROM messages m \
         JOIN media a ON a.id = m.attachment_id \
         JOIN users u ON u.id = m.user_id \
         JOIN channels c ON c.id = m.channel_id \
         WHERE a.mime = 'image/gif' AND m.deleted_at IS NULL AND c.private = 0 AND c.dm = 0 \
         GROUP BY a.id HAVING ts < ? ORDER BY ts DESC LIMIT ?",
    )
    .bind(query.before.unwrap_or(i64::MAX))
    .bind(RESULTS as i64)
    .fetch_all(&chat.db)
    .await
    .map_err(internal)?;
    let gifs: Vec<_> = rows
        .iter()
        .map(|row| {
            json!({
                "mediaId": row.get::<String, _>("media_id"),
                "size": row.get::<i64, _>("size"),
                "by": row.get::<String, _>("by_name"),
                "at": row.get::<i64, _>("ts"),
            })
        })
        .collect();
    let next = (gifs.len() == RESULTS)
        .then(|| gifs.last().and_then(|g| g["at"].as_i64()))
        .flatten();
    Ok(Json(json!({ "gifs": gifs, "next": next })))
}

#[derive(Deserialize)]
pub struct SearchQuery {
    q: Option<String>,
    offset: Option<u32>,
}

/// `GET /api/gifs/search?q=...&offset=...`: Giphy results (trending when there
/// are no words).
pub async fn search(
    State(state): State<Arc<AppState>>,
    Extension(giphy): Extension<Arc<GiphyConfig>>,
    user: AuthUser,
    Query(query): Query<SearchQuery>,
) -> ApiResult<Value> {
    let chat = chat(&state);
    if giphy.keys().is_empty() {
        return Err(ApiError(
            StatusCode::SERVICE_UNAVAILABLE,
            "GIF search is not set up. An admin adds a Giphy key to the server.",
        ));
    }
    if !chat.allow(
        &format!("gifsearch:{}", user.id),
        40,
        Duration::from_secs(60),
    ) {
        return Err(ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            "Searching too fast. Try again in a moment.",
        ));
    }
    let words: String = query
        .q
        .unwrap_or_default()
        .chars()
        .filter(|c| !c.is_control())
        .take(80)
        .collect();
    let words = words.trim();
    let offset = query.offset.unwrap_or(0).min(4000);
    let path = if words.is_empty() {
        "/v1/gifs/trending"
    } else {
        "/v1/gifs/search"
    };
    let unavailable = || {
        ApiError(
            StatusCode::BAD_GATEWAY,
            "GIF search is not available right now.",
        )
    };
    let used_up = || {
        ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            "GIF search has hit Giphy's hourly limit. Try again in a while.",
        )
    };
    let candidates = giphy.usable_keys();
    if candidates.is_empty() {
        return Err(used_up());
    }
    let mut body: Option<Value> = None;
    for key in candidates {
        let mut request = client().get(format!("{}{path}", giphy.base)).query(&[
            ("api_key", key.as_str()),
            ("limit", &RESULTS.to_string()),
            ("offset", &offset.to_string()),
            ("rating", "pg-13"),
        ]);
        if !words.is_empty() {
            request = request.query(&[("q", words)]);
        }
        let response = request.send().await.map_err(|_| unavailable())?;
        let status = response.status();
        if matches!(status.as_u16(), 429 | 401 | 403) {
            // Over its hourly limit (or refused): let it rest and use the next key.
            eprintln!("giphy: a key hit its limit or was refused ({status}); trying the next");
            giphy.rest_key(&key);
            continue;
        }
        if !status.is_success() {
            return Err(unavailable());
        }
        body = Some(response.json().await.map_err(|_| unavailable())?);
        break;
    }
    let Some(body) = body else {
        return Err(used_up());
    };
    let gifs: Vec<Value> = body["data"]
        .as_array()
        .map(|items| items.iter().filter_map(map_gif).collect())
        .unwrap_or_default();
    let next = (!gifs.is_empty()).then_some(offset + RESULTS as u32);
    Ok(Json(json!({ "gifs": gifs, "next": next })))
}
