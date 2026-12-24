//! The server's settings. They are kept in the database, where the setup page and the dashboard change them while
//! the server runs. An environment variable wins, for people who set servers up with those, and can then not be
//! changed from the dashboard.

use std::{collections::HashMap, net::SocketAddr, sync::Arc};

use axum::{Extension, Json, extract::State, http::StatusCode};
use serde_json::{Value, json};
use sqlx::{Row, SqlitePool};

use crate::{
    AppState,
    accounts::AuthUser,
    chat::{ApiError, ApiResult, Chat, chat, internal},
    gifs::GiphyConfig,
    voice::VoiceConfig,
};

/// Loopback by default. Answering other computers must be a deliberate choice.
pub const DEFAULT_ADDR: &str = "127.0.0.1:3001";
const MIN_INVITE_CODE: usize = 12;
const GB: u64 = 1 << 30;

/// Every setting: its name in the database and the dashboard, and its environment variable.
const KEYS: [(&str, &str); 12] = [
    ("name", "CHAT_NAME"),
    ("inviteCode", "CHAT_INVITE_CODE"),
    ("addr", "CHAT_ADDR"),
    ("retentionDays", "CHAT_RETENTION_DAYS"),
    ("maxUploadMb", "CHAT_MAX_UPLOAD_MB"),
    ("burstGb", "CHAT_UPLOAD_BURST_GB"),
    ("burstMinutes", "CHAT_UPLOAD_BURST_MINUTES"),
    ("giphyKeys", "GIPHY_API_KEYS"),
    ("livekitKeys", "LIVEKIT_KEYS"),
    ("livekitUrl", "LIVEKIT_PUBLIC_URL"),
    ("livekitPort", "LIVEKIT_PORT"),
    // `1` when this server runs the call server itself (see `calls`)
    ("livekitOwn", "LIVEKIT_OWN"),
];

type Values = HashMap<&'static str, String>;

#[derive(Clone)]
pub struct Settings {
    pub name: String,
    pub invite_code: String,
    pub addr: SocketAddr,
    /// Messages and files older than this many days are deleted (0: never).
    pub retention_days: i64,
    /// The biggest file, in bytes (0: any).
    pub max_upload: u64,
    /// Uploads stop when this many bytes arrive within the window (0: never).
    pub burst_bytes: u64,
    pub burst_window_ms: i64,
    pub giphy_keys: Vec<String>,
    /// `None` when LiveKit is not set up: calls are then off.
    pub voice: Option<VoiceConfig>,
    pub run_livekit: bool,
    /// What the environment says. The dashboard can't change these.
    fixed: Values,
}

impl Settings {
    /// No limits, no extras.
    pub fn plain(invite_code: String) -> Self {
        Self {
            name: "Bunker".into(),
            invite_code,
            addr: DEFAULT_ADDR.parse().expect("an address"),
            retention_days: 0,
            max_upload: 0,
            burst_bytes: 0,
            burst_window_ms: 60 * 60 * 1000,
            giphy_keys: vec![],
            voice: None,
            run_livekit: false,
            fixed: Values::new(),
        }
    }

    /// Makes sense of what was typed, or says what is wrong with it.
    fn read(stored: &Values, fixed: Values) -> Result<Self, &'static str> {
        let get = |key: &str| fixed.get(key).or(stored.get(key)).map_or("", |v| v.trim());
        let number = |key: &str, default: u64, most: u64, wrong: &'static str| match get(key) {
            "" => Ok(default),
            v => v.parse().ok().filter(|n| *n <= most).ok_or(wrong),
        };
        let name = Some(get("name")).filter(|n| !n.is_empty()).unwrap_or("Bunker");
        if name.chars().count() > 40 || name.chars().any(char::is_control) {
            return Err("The name is up to 40 characters.");
        }
        let invite_code = get("inviteCode");
        if invite_code.len() < MIN_INVITE_CODE || invite_code.len() > 100 || invite_code.chars().any(char::is_control) {
            return Err("The invite code needs 12 to 100 characters, so that nobody can guess it.");
        }
        let addr = Some(get("addr")).filter(|a| !a.is_empty()).unwrap_or(DEFAULT_ADDR);
        let livekit_port = number("livekitPort", 7880, 65533, "The LiveKit port is a number up to 65533.")? as u16;
        let url = get("livekitUrl");
        if !url.is_empty() && !reqwest::Url::parse(url).is_ok_and(|u| matches!(u.scheme(), "ws" | "wss") && u.has_host()) {
            return Err("LiveKit's address looks like wss://calls.example.com.");
        }
        let voice = match get("livekitKeys") {
            "" => None,
            keys => {
                let (api_key, api_secret) = crate::voice::parse_keys(keys)?;
                Some(VoiceConfig { api_key, api_secret, public_url: (!url.is_empty()).then(|| url.to_owned()), livekit_port })
            }
        };
        Ok(Self {
            name: name.into(),
            invite_code: invite_code.into(),
            addr: addr.parse().map_err(|_| "The address to answer on looks like 0.0.0.0:3001.")?,
            retention_days: number("retentionDays", 0, 36_500, "Days are a whole number. 0 keeps everything.")? as i64,
            max_upload: number("maxUploadMb", 0, 1 << 30, "The biggest file is a whole number of MB. 0 means no limit.")? << 20,
            burst_bytes: number("burstGb", 10, 1 << 20, "The upload limit is a whole number of GB. 0 means none.")? * GB,
            burst_window_ms: number("burstMinutes", 60, 100_000, "Minutes are a whole number.")?.max(1) as i64 * 60_000,
            giphy_keys: get("giphyKeys").split(|c: char| c == ',' || c.is_whitespace()).filter(|k| !k.is_empty()).map(str::to_owned).collect(),
            voice,
            run_livekit: get("livekitOwn") == "1",
            fixed,
        })
    }

    /// Whether the environment decides this one.
    pub fn is_fixed(&self, key: &str) -> bool {
        self.fixed.contains_key(key)
    }

    pub fn other_computers(&self) -> bool {
        !self.addr.ip().is_loopback()
    }

    /// For the dashboard. Keys and secrets never leave the server: it only says that they are there.
    fn shown(&self) -> Value {
        json!({
            "name": self.name,
            "inviteCode": self.invite_code,
            "addr": self.addr.to_string(),
            "retentionDays": self.retention_days,
            "maxUploadMb": self.max_upload >> 20,
            "burstGb": self.burst_bytes / GB,
            "burstMinutes": self.burst_window_ms / 60_000,
            "giphyKeys": self.giphy_keys.len(),
            "calls": self.voice.is_some(),
            "livekitUrl": self.voice.as_ref().and_then(|v| v.public_url.clone()).unwrap_or_default(),
            "livekitPort": self.voice.as_ref().map_or(7880, |v| v.livekit_port),
            "livekitOwn": self.run_livekit,
            "fixed": self.fixed.keys().collect::<Vec<_>>(),
        })
    }
}

/// A code that is hard to guess and easy to type: 80 random bits.
pub fn new_code() -> String {
    // No letters or digits that look alike
    const LETTERS: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    let mut random = [0u8; 16];
    rand::fill(&mut random);
    let all: Vec<char> = random.iter().map(|b| LETTERS[usize::from(b % 32)] as char).collect();
    all.chunks(4).map(|four| four.iter().collect::<String>()).collect::<Vec<_>>().join("-")
}

async fn stored(db: &SqlitePool) -> Result<Values, sqlx::Error> {
    let rows = sqlx::query("SELECT key, value FROM settings").fetch_all(db).await?;
    let known = |name: String| KEYS.iter().find(|k| k.0 == name).map(|k| k.0);
    Ok(rows.iter().filter_map(|row| Some((known(row.get("key"))?, row.get("value")))).collect())
}

async fn store(db: &SqlitePool, values: &Values) -> Result<(), sqlx::Error> {
    let mut all = db.begin().await?;
    for (key, value) in values {
        sqlx::query("INSERT INTO settings (key, value) VALUES (?, ?) ON CONFLICT (key) DO UPDATE SET value = excluded.value")
            .bind(key)
            .bind(value)
            .execute(&mut *all)
            .await?;
    }
    all.commit().await
}

/// The settings at start. A server that never had an invite code gets a random one.
pub async fn load(db: &SqlitePool, env: impl Fn(&str) -> Option<String>) -> Result<Settings, Box<dyn std::error::Error>> {
    let mut fixed: Values = KEYS.iter().filter_map(|(key, name)| Some((*key, env(name).filter(|v| !v.trim().is_empty())?))).collect();
    if let Some(one) = env("GIPHY_API_KEY").filter(|v| !v.trim().is_empty()) {
        let all = fixed.entry("giphyKeys").or_default();
        *all = format!("{all} {one}").trim().to_owned();
    }
    let mut values = stored(db).await?;
    if !fixed.contains_key("inviteCode") && !values.contains_key("inviteCode") {
        values.insert("inviteCode", new_code());
        store(db, &values).await?;
    }
    Ok(Settings::read(&values, fixed)?)
}

fn can_answer(new: std::net::SocketAddr, old: std::net::SocketAddr) -> std::io::Result<()> {
    // Our own port is taken, by us
    let at = std::net::SocketAddr::new(new.ip(), if new.port() == old.port() { 0 } else { new.port() });
    let socket = if at.is_ipv4() { tokio::net::TcpSocket::new_v4()? } else { tokio::net::TcpSocket::new_v6()? };
    #[cfg(unix)]
    socket.set_reuseaddr(true)?;
    socket.bind(at)
}

/// Changes settings: all of them, or none if something is wrong. They count at once.
pub async fn change(chat: &Chat, new: Values) -> Result<(), ApiError> {
    let _one = chat.changing.lock().await;
    let old = chat.settings();
    if new.keys().any(|key| old.fixed.contains_key(key)) {
        return Err(ApiError(StatusCode::CONFLICT, "That is set by an environment variable on the server. Change it there."));
    }
    let mut values = stored(&chat.db).await.map_err(internal)?;
    values.entry("inviteCode").or_insert_with(|| old.invite_code.clone());
    values.extend(new.clone());
    let read = Settings::read(&values, old.fixed.clone()).map_err(|why| ApiError(StatusCode::BAD_REQUEST, why))?;
    let moved = read.addr != old.addr;
    if moved {
        // Kept without trying, a bad one would stop the server from starting again
        can_answer(read.addr, old.addr).map_err(|_| ApiError(StatusCode::BAD_REQUEST, "The server can't use that port. Another program may have it already."))?;
    }
    store(&chat.db, &new).await.map_err(internal)?;
    chat.set_settings(read);
    chat.calls.changed.notify_one();
    if moved {
        chat.moved.notify_one();
    }
    Ok(())
}

fn require_admin(user: &AuthUser) -> Result<(), ApiError> {
    if user.role == "admin" { Ok(()) } else { Err(ApiError(StatusCode::FORBIDDEN, "Only an admin can do that.")) }
}

/// `GET /api/admin/settings` (admin).
pub async fn get(State(state): State<Arc<AppState>>, user: AuthUser) -> ApiResult<Value> {
    require_admin(&user)?;
    Ok(Json(chat(&state).settings().shown()))
}

/// `PATCH /api/admin/settings` (admin): the settings to change, as text or numbers.
pub async fn update(
    State(state): State<Arc<AppState>>,
    Extension(giphy): Extension<Arc<GiphyConfig>>,
    user: AuthUser,
    Json(request): Json<serde_json::Map<String, Value>>,
) -> ApiResult<Value> {
    require_admin(&user)?;
    let chat = chat(&state);
    let mut new = Values::new();
    for (name, value) in request {
        let key = KEYS.iter().find(|k| k.0 == name).ok_or(ApiError(StatusCode::BAD_REQUEST, "There is no such setting."))?.0;
        let value = match value {
            Value::String(s) => s,
            Value::Number(n) => n.to_string(),
            _ => return Err(ApiError(StatusCode::BAD_REQUEST, "A setting is text or a number.")),
        };
        new.insert(key, value);
    }
    // Only the names: what they were set to may be secret
    let mut names: Vec<_> = new.keys().copied().collect();
    names.sort_unstable();
    change(chat, new).await?;
    giphy.set_keys(chat.settings().giphy_keys.clone());
    crate::moderation::audit(chat, user.id, "settings", None, &names.join(", ")).await;
    Ok(Json(chat.settings().shown()))
}

/// `POST /api/admin/invite-code` (admin): a new code for everyone. The old one stops working.
pub async fn new_invite_code(State(state): State<Arc<AppState>>, user: AuthUser) -> ApiResult<Value> {
    require_admin(&user)?;
    let chat = chat(&state);
    change(chat, Values::from([("inviteCode", new_code())])).await?;
    crate::moderation::audit(chat, user.id, "settings", None, "inviteCode").await;
    Ok(Json(json!({ "ok": true })))
}

/// `POST /api/admin/calls` (admin): makes new keys for a call server that this server runs itself.
pub async fn set_up_calls(State(state): State<Arc<AppState>>, user: AuthUser) -> ApiResult<Value> {
    require_admin(&user)?;
    let chat = chat(&state);
    let secret = format!("{}{}{}", new_code(), new_code(), new_code()).replace('-', "");
    let keys = format!("API{}: {secret}", &new_code().replace('-', "")[..12]);
    change(chat, Values::from([("livekitKeys", keys), ("livekitOwn", "1".into())])).await?;
    crate::moderation::audit(chat, user.id, "settings", None, "calls").await;
    Ok(Json(chat.settings().shown()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_settings_are_checked() {
        let read = |pairs: &[(&'static str, &str)]| {
            let mut all = Values::from([("inviteCode", "long-enough-code".to_owned())]);
            all.extend(pairs.iter().map(|(k, v)| (*k, v.to_string())));
            Settings::read(&all, Values::new())
        };
        let plain = read(&[]).ok().unwrap();
        assert!(!plain.other_computers() && plain.voice.is_none());
        assert_eq!(plain.burst_bytes, 10 * GB);
        for bad in [
            ("inviteCode", "short"),
            ("addr", "everywhere"),
            ("retentionDays", "-1"),
            ("retentionDays", "a week"),
            ("maxUploadMb", "99999999999999999999"),
            ("livekitKeys", "no colon"),
            ("livekitUrl", "http://calls.example.com"),
            ("livekitPort", "65534"),
            ("name", "a\nb"),
        ] {
            assert!(read(&[bad]).is_err(), "{bad:?}");
        }
        let all = read(&[("addr", "0.0.0.0:80"), ("giphyKeys", "a, b"), ("livekitKeys", "k: s"), ("livekitUrl", "wss://x.example")]).ok().unwrap();
        assert!(all.other_computers() && all.giphy_keys == ["a", "b"] && all.voice.is_some());
        let shown = all.shown().to_string();
        assert!(!shown.contains("k: s") && shown.contains("\"giphyKeys\":2"));
    }

    #[tokio::test]
    async fn the_environment_wins_and_a_code_is_made_once() {
        let db = crate::db::open_memory().await.unwrap();
        let first = load(&db, |_| None).await.unwrap();
        assert_eq!(first.invite_code.len(), 19);
        assert_eq!(load(&db, |_| None).await.unwrap().invite_code, first.invite_code);
        let env = |name: &str| (name == "CHAT_INVITE_CODE").then(|| "from-the-environment".to_owned());
        let settings = load(&db, env).await.unwrap();
        assert_eq!(settings.invite_code, "from-the-environment");
        let chat = Chat::with(db, settings);
        let set = |key, value: &str| change(&chat, Values::from([(key, value.to_owned())]));
        assert!(set("inviteCode", "another-long-code").await.is_err());
        set("name", "Friends").await.unwrap();
        assert_eq!((chat.settings().name.as_str(), chat.settings().invite_code.as_str()), ("Friends", "from-the-environment"));
        let bad = Values::from([("name", "New".to_owned()), ("retentionDays", "x".to_owned())]);
        assert!(change(&chat, bad).await.is_err());
        assert_eq!(chat.settings().name, "Friends", "all or nothing");
    }
}
