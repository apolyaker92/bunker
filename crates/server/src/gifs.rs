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

/// Giphy keys in the order to try them: `GIPHY_API_KEYS` (several, separated by
/// commas or spaces) and/or `GIPHY_API_KEY`.
fn keys() -> Vec<String> {
    let mut all: Vec<String> = Vec::new();
    for name in ["GIPHY_API_KEYS", "GIPHY_API_KEY"] {
        let Ok(value) = std::env::var(name) else {
            continue;
        };
        for key in value.split(|c: char| c == ',' || c.is_whitespace()) {
            let key = key.trim();
            if !key.is_empty() && !all.iter().any(|known| known == key) {
                all.push(key.to_owned());
            }
        }
    }
    all
}

/// A free Giphy key allows about 100 searches an hour. A key that has been told
/// "too many" (or refused) rests for an hour while the next key is used.
const REST: Duration = Duration::from_secs(60 * 60);

pub(crate) struct GiphyConfig {
    base: String,
    keys: Vec<String>,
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
            keys,
            resting: Mutex::default(),
        }
    }

    pub(crate) fn from_env() -> Self {
        Self::new(
            std::env::var("GIPHY_API_BASE").unwrap_or_else(|_| "https://api.giphy.com".into()),
            keys(),
        )
    }

    fn usable_keys(&self) -> Vec<String> {
        let Ok(mut resting) = self.resting.lock() else {
            return self.keys.clone();
        };
        resting.retain(|_, until| *until > Instant::now());
        self.keys
            .iter()
            .filter(|key| !resting.contains_key(*key))
            .cloned()
            .collect()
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
        json!({ "search": !giphy.keys.is_empty(), "provider": "giphy" }),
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
    // GIFs sent in chat and GIFs someone favorited, newest first; the cursor is a
    // time. A GIF that is both appears once.
    let rows = sqlx::query(
        "SELECT media_id, size, by_name, MAX(ts) AS ts, MAX(fav) AS fav FROM ( \
           SELECT a.id AS media_id, a.size AS size, u.display_name AS by_name, \
                  MAX(m.created_at) AS ts, 0 AS fav \
           FROM messages m \
           JOIN media a ON a.id = m.attachment_id \
           JOIN users u ON u.id = m.user_id \
           JOIN channels c ON c.id = m.channel_id \
           WHERE a.mime = 'image/gif' AND m.deleted_at IS NULL \
             AND c.private = 0 AND c.dm = 0 \
           GROUP BY a.id \
           UNION ALL \
           SELECT a.id, a.size, u.display_name, f.created_at, 1 \
           FROM gif_favorites f \
           JOIN media a ON a.id = f.media_id \
           JOIN users u ON u.id = f.user_id \
         ) GROUP BY media_id HAVING MAX(ts) < ? ORDER BY ts DESC LIMIT ?",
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
                "favorite": row.get::<i64, _>("fav") != 0,
            })
        })
        .collect();
    let next = (gifs.len() == RESULTS)
        .then(|| gifs.last().and_then(|g| g["at"].as_i64()))
        .flatten();
    Ok(Json(json!({ "gifs": gifs, "next": next })))
}

/// `GET /api/gifs/favorites`: the GIFs members starred, newest star first (the
/// Server favorites tab of the GIF browser).
pub async fn favorites(
    State(state): State<Arc<AppState>>,
    _user: AuthUser,
    Query(query): Query<SharedQuery>,
) -> ApiResult<Value> {
    let chat = chat(&state);
    let rows = sqlx::query(
        "SELECT a.id AS media_id, a.size AS size, u.display_name AS by_name, f.created_at AS ts \
         FROM gif_favorites f \
         JOIN media a ON a.id = f.media_id \
         JOIN users u ON u.id = f.user_id \
         WHERE f.created_at < ? \
         ORDER BY f.created_at DESC LIMIT ?",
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
                "favorite": true,
            })
        })
        .collect();
    let next = (gifs.len() == RESULTS)
        .then(|| gifs.last().and_then(|g| g["at"].as_i64()))
        .flatten();
    Ok(Json(json!({ "gifs": gifs, "next": next })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FavoriteRequest {
    media_id: String,
}

/// `POST /api/gifs/favorites`: adds a GIF to everyone's "Shared here" list. It must
/// be one you uploaded or one that is already shared, so nobody can publish
/// someone else's private upload.
pub async fn add_favorite(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Json(request): Json<FavoriteRequest>,
) -> ApiResult<Value> {
    crate::moderation::ensure_active(&user)?;
    let chat = chat(&state);
    let row =
        sqlx::query("SELECT kind, mime, created_by FROM media WHERE id = ?")
            .bind(&request.media_id)
            .fetch_optional(&chat.db)
            .await
            .map_err(internal)?;
    let Some(row) = row.filter(|row| {
        row.get::<String, _>("kind") == "attachment"
            && row.get::<Option<String>, _>("mime").as_deref() == Some("image/gif")
    }) else {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "Only GIFs can be favorited.",
        ));
    };
    let mut allowed = row.get::<i64, _>("created_by") == user.id;
    if !allowed {
        allowed = sqlx::query(
            "SELECT 1 FROM messages WHERE attachment_id = ?1 AND deleted_at IS NULL \
             UNION SELECT 1 FROM gif_favorites WHERE media_id = ?1 LIMIT 1",
        )
        .bind(&request.media_id)
        .fetch_optional(&chat.db)
        .await
        .map_err(internal)?
        .is_some();
    }
    if !allowed {
        return Err(ApiError(StatusCode::BAD_REQUEST, "No such GIF."));
    }
    sqlx::query(
        "INSERT OR IGNORE INTO gif_favorites (media_id, user_id, created_at) VALUES (?, ?, ?)",
    )
    .bind(&request.media_id)
    .bind(user.id)
    .bind(crate::db::now_ms())
    .execute(&chat.db)
    .await
    .map_err(internal)?;
    Ok(Json(json!({ "ok": true })))
}

/// `DELETE /api/gifs/favorites/{id}`: takes a GIF off the favorites (the person
/// who favorited it, or an admin).
pub async fn remove_favorite(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    axum::extract::Path(media_id): axum::extract::Path<String>,
) -> ApiResult<Value> {
    let chat = chat(&state);
    let row = sqlx::query("SELECT user_id FROM gif_favorites WHERE media_id = ?")
        .bind(&media_id)
        .fetch_optional(&chat.db)
        .await
        .map_err(internal)?
        .ok_or(ApiError(
            StatusCode::NOT_FOUND,
            "That GIF is not a favorite.",
        ))?;
    if row.get::<i64, _>("user_id") != user.id && user.role != "admin" {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "Only the person who favorited it, or an admin, can remove it.",
        ));
    }
    sqlx::query("DELETE FROM gif_favorites WHERE media_id = ?")
        .bind(&media_id)
        .execute(&chat.db)
        .await
        .map_err(internal)?;
    Ok(Json(json!({ "ok": true })))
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
    if giphy.keys.is_empty() {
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
