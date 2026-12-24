//! Channels and messages, the live-event hub, and the small rate limiter that
//! protects sign-in and sending. Accounts are in `accounts.rs`; the WebSocket
//! that delivers events is in `ws.rs`.

use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex, RwLock},
    time::{Duration, Instant},
};

use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use serde_json::json;
use sqlx::{Row, SqlitePool, sqlite::SqliteRow};
use tokio::sync::broadcast;

use crate::{AppState, accounts::AuthUser, db::now_ms, settings::Settings};

pub const MAX_MESSAGE_CHARS: usize = 4000;
const HISTORY_DEFAULT: i64 = 50;
const HISTORY_MAX: i64 = 100;
const HUB_CAPACITY: usize = 256;

/// An error answered as `{"error": "..."}` with the given status.
#[derive(Debug)]
pub struct ApiError(pub StatusCode, pub &'static str);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "error": self.1 }))).into_response()
    }
}

pub type ApiResult<T> = Result<Json<T>, ApiError>;

pub(crate) fn internal(error: sqlx::Error) -> ApiError {
    eprintln!("database error: {error}");
    ApiError(StatusCode::INTERNAL_SERVER_ERROR, "The server had a database problem. Try again in a moment.")
}

/// Everything chat needs: the database, live events, and rate limits.
pub struct Chat {
    pub db: SqlitePool,
    pub hub: Hub,
    settings: RwLock<Arc<Settings>>,
    /// Only one change to the settings at a time.
    pub changing: tokio::sync::Mutex<()>,
    /// The address to answer on is another one now.
    pub moved: tokio::sync::Notify,
    pub calls: crate::calls::Calls,
    /// Lets someone set up a server that has no accounts yet.
    pub setup_code: Mutex<Option<String>>,
    pub setting_up: tokio::sync::Mutex<()>,
    /// Where everything is kept. Tests have none.
    pub data_dir: Option<std::path::PathBuf>,
    /// Where attachments are kept on disk.
    pub media_dir: std::path::PathBuf,
    /// Usernames (lowercase) that are owners: permanent admins nobody can demote.
    pub owners: Vec<String>,
    limiter: Mutex<Limiter>,
}

impl Chat {
    #[cfg(test)]
    pub fn new(db: SqlitePool, invite_code: String) -> Self {
        Self::with(db, Settings::plain(invite_code))
    }

    pub fn with(db: SqlitePool, settings: Settings) -> Self {
        // A private folder per instance until told otherwise (tests); the real
        // server sets it next to its database.
        let mut random = [0u8; 8];
        rand::fill(&mut random);
        let suffix: String = random.iter().map(|b| format!("{b:02x}")).collect();
        Self {
            db,
            hub: Hub::new(),
            settings: RwLock::new(Arc::new(settings)),
            changing: Default::default(),
            moved: Default::default(),
            calls: Default::default(),
            setup_code: Mutex::new(None),
            setting_up: Default::default(),
            data_dir: None,
            media_dir: std::env::temp_dir().join(format!("chat-media-{suffix}")),
            owners: Vec::new(),
            limiter: Mutex::new(Limiter::default()),
        }
    }

    /// The settings as they are now.
    pub fn settings(&self) -> Arc<Settings> {
        self.settings.read().unwrap_or_else(|e| e.into_inner()).clone()
    }
    pub fn set_settings(&self, new: Settings) {
        *self.settings.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(new);
    }
    #[cfg(test)]
    pub fn having(self, f: impl FnOnce(&mut Settings)) -> Self {
        let mut s = (*self.settings()).clone();
        f(&mut s);
        self.set_settings(s);
        self
    }

    pub fn with_media_dir(mut self, dir: std::path::PathBuf) -> Self {
        self.media_dir = dir;
        self
    }

    pub fn with_owners(mut self, names: Vec<String>) -> Self {
        self.owners = names
            .into_iter()
            .map(|name| name.trim().to_lowercase())
            .filter(|name| !name.is_empty())
            .collect();
        self
    }

    /// Counts one use of `key`; false once it has been used `max` times within `window`.
    pub fn allow(&self, key: &str, max: usize, window: Duration) -> bool {
        self.limiter
            .lock()
            .map_or(true, |mut limiter| limiter.allow(key, max, window))
    }

    /// True when `key` already has `max` failures within `window` (does not count one).
    pub fn blocked(&self, key: &str, max: usize, window: Duration) -> bool {
        self.limiter
            .lock()
            .is_ok_and(|mut limiter| limiter.count(key, window) >= max)
    }

    pub fn record_failure(&self, key: &str, window: Duration) {
        if let Ok(mut limiter) = self.limiter.lock() {
            limiter.record(key, window);
        }
    }

    pub fn clear(&self, key: &str) {
        if let Ok(mut limiter) = self.limiter.lock() {
            limiter.hits.remove(key);
        }
    }
}

#[derive(Default)]
struct Limiter {
    /// Each key's uses, and the window it was last counted with.
    hits: HashMap<String, (Duration, VecDeque<Instant>)>,
}

impl Limiter {
    fn trim(queue: &mut VecDeque<Instant>, now: Instant, window: Duration) {
        while queue
            .front()
            .is_some_and(|at| now.duration_since(*at) > window)
        {
            queue.pop_front();
        }
    }

    fn count(&mut self, key: &str, window: Duration) -> usize {
        let now = Instant::now();
        self.hits.get_mut(key).map_or(0, |(_, queue)| {
            Self::trim(queue, now, window);
            queue.len()
        })
    }

    fn record(&mut self, key: &str, window: Duration) {
        let now = Instant::now();
        if self.hits.len() > 5000 {
            // Forget old keys so a flood of different names cannot grow this forever.
            // Each key is trimmed with its own window: a short one (typing) must not
            // wipe a long one (failed sign-ins).
            self.hits.retain(|_, (kept, queue)| {
                Self::trim(queue, now, *kept);
                !queue.is_empty()
            });
        }
        let (kept, queue) = self.hits.entry(key.to_owned()).or_default();
        *kept = window;
        Self::trim(queue, now, window);
        queue.push_back(now);
    }

    fn allow(&mut self, key: &str, max: usize, window: Duration) -> bool {
        if self.count(key, window) >= max {
            return false;
        }
        self.record(key, window);
        true
    }
}

/// Fan-out of live events to every connected client, and who is online.
pub struct Hub {
    events: broadcast::Sender<Arc<String>>,
    connections: Mutex<HashMap<i64, HashMap<String, ClientPresence>>>,
    voice: Mutex<HashMap<i64, VoiceState>>,
}

#[derive(Default)]
struct ClientPresence {
    count: usize,
    status: String,
    mobile: bool,
    foreground: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct UserPresence {
    online: bool,
    status: &'static str,
    mobile: bool,
}

impl UserPresence {
    fn from_clients(clients: &HashMap<String, ClientPresence>) -> Self {
        let online = clients.values().any(|client| client.count > 0);
        let mut active_desktop = false;
        let mut active_mobile = false;
        let mut dnd = false;
        let mut available = false;
        let mut away = false;
        for client in clients.values().filter(|client| !online || client.count > 0) {
            let active = !client.mobile || client.foreground;
            dnd |= client.status == "dnd";
            away |= client.status == "away" || !active;
            if active && client.status != "away" {
                available = true;
                active_mobile |= client.mobile;
                active_desktop |= !client.mobile;
            }
        }
        Self {
            online,
            status: if dnd { "dnd" } else if !available && away { "away" } else { "online" },
            mobile: online && active_mobile && !active_desktop,
        }
    }
}

/// Who is in which voice channel, and what their microphone and headphones are
/// doing. Reported by each app over its live connection; cleared when it drops.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct VoiceState {
    pub channel_id: i64,
    pub muted: bool,
    pub deafened: bool,
    pub sharing: bool,
}

pub fn voice_event(user_id: i64, state: Option<VoiceState>) -> serde_json::Value {
    json!({
        "type": "voice",
        "userId": user_id,
        "channelId": state.map(|s| s.channel_id),
        "muted": state.is_some_and(|s| s.muted),
        "deafened": state.is_some_and(|s| s.deafened),
        "sharing": state.is_some_and(|s| s.sharing),
    })
}

/// Someone leaving a call for a reason other than hanging up: "kicked",
/// "timed out" or "disconnected". Other apps use it for the spoken line.
pub fn voice_left(user_id: i64, reason: &str) -> serde_json::Value {
    let mut event = voice_event(user_id, None);
    event["reason"] = json!(reason);
    event
}

impl Hub {
    fn new() -> Self {
        Self {
            events: broadcast::channel(HUB_CAPACITY).0,
            connections: Mutex::new(HashMap::new()),
            voice: Mutex::new(HashMap::new()),
        }
    }

    pub fn set_status(&self, user_id: i64, session: &str, status: &str) {
        let mut connections = self.connections.lock().unwrap();
        let clients = connections.entry(user_id).or_default();
        let before = UserPresence::from_clients(clients);
        if status == "online" && clients.get(session).is_none_or(|client| client.count == 0) {
            clients.remove(session);
        } else {
            clients.entry(session.to_owned()).or_default().status = status.to_owned();
        }
        let after = UserPresence::from_clients(clients);
        if clients.is_empty() {
            connections.remove(&user_id);
        }
        self.publish_presence(user_id, before, after);
    }

    pub fn status_of(&self, user_id: i64) -> String {
        self.connections.lock().unwrap().get(&user_id)
            .map_or("online", |clients| UserPresence::from_clients(clients).status)
            .to_owned()
    }

    pub fn online_ids(&self) -> Vec<i64> {
        self.connections.lock().unwrap().iter()
            .filter(|(_, clients)| clients.values().any(|client| client.count > 0))
            .map(|(&id, _)| id)
            .collect()
    }

    pub fn presence_snapshot(&self) -> (Vec<i64>, HashMap<i64, &'static str>, Vec<i64>) {
        let mut online = Vec::new();
        let mut statuses = HashMap::new();
        let mut mobile = Vec::new();
        for (&id, clients) in self.connections.lock().unwrap().iter() {
            let presence = UserPresence::from_clients(clients);
            if presence.online {
                online.push(id);
            }
            if presence.status != "online" {
                statuses.insert(id, presence.status);
            }
            if presence.mobile {
                mobile.push(id);
            }
        }
        (online, statuses, mobile)
    }

    fn publish_presence(&self, user_id: i64, before: UserPresence, after: UserPresence) {
        if before.online != after.online || before.mobile != after.mobile {
            self.publish(json!({
                "type": "presence", "userId": user_id, "online": after.online, "mobile": after.mobile,
            }));
        }
        if before.status != after.status {
            self.publish(json!({"type": "status", "userId": user_id, "status": after.status}));
        }
    }

    pub fn set_mobile_foreground(&self, user_id: i64, session: &str, foreground: bool) {
        let mut connections = self.connections.lock().unwrap();
        if let Some(clients) = connections.get_mut(&user_id) {
            let before = UserPresence::from_clients(clients);
            if let Some(client) = clients.get_mut(session).filter(|client| client.mobile) {
                client.foreground = foreground;
            }
            self.publish_presence(user_id, before, UserPresence::from_clients(clients));
        }
    }

    pub fn voice_of(&self, user_id: i64) -> Option<VoiceState> {
        self.voice.lock().ok()?.get(&user_id).copied()
    }

    /// Sets or clears someone's voice state. Returns true when it changed.
    pub fn set_voice(&self, user_id: i64, state: Option<VoiceState>) -> bool {
        let Ok(mut voice) = self.voice.lock() else {
            return false;
        };
        let before = voice.get(&user_id).copied();
        match state {
            Some(next) => {
                voice.insert(user_id, next);
            }
            None => {
                voice.remove(&user_id);
            }
        }
        before != state
    }

    pub fn voice_snapshot(&self) -> Vec<serde_json::Value> {
        self.voice.lock().map_or_else(
            |_| Vec::new(),
            |voice| {
                voice
                    .iter()
                    .map(|(user, state)| voice_event(*user, Some(*state)))
                    .collect()
            },
        )
    }

    /// Everyone currently in one voice channel.
    pub fn voice_members(&self, channel_id: i64) -> Vec<i64> {
        self.voice.lock().map_or_else(
            |_| Vec::new(),
            |voice| {
                voice
                    .iter()
                    .filter(|(_, state)| state.channel_id == channel_id)
                    .map(|(user, _)| *user)
                    .collect()
            },
        )
    }

    pub fn publish(&self, event: serde_json::Value) {
        // No receivers is fine: nobody is connected.
        let _ = self.events.send(Arc::new(event.to_string()));
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Arc<String>> {
        self.events.subscribe()
    }

    #[cfg(test)]
    pub fn connect(&self, user_id: i64) {
        self.connect_session(user_id, "", false, true);
    }

    pub fn connect_session(&self, user_id: i64, session: &str, mobile: bool, foreground: bool) {
        let mut connections = self.connections.lock().unwrap();
        let clients = connections.entry(user_id).or_default();
        let before = UserPresence::from_clients(clients);
        let client = clients.entry(session.to_owned()).or_default();
        client.count += 1;
        client.mobile = mobile;
        client.foreground = foreground;
        self.publish_presence(user_id, before, UserPresence::from_clients(clients));
    }

    /// Returns true when that was the person's last connection.
    pub fn disconnect(&self, user_id: i64, session: &str) -> bool {
        let mut connections = self.connections.lock().unwrap();
        let Some(clients) = connections.get_mut(&user_id) else { return false };
        let before = UserPresence::from_clients(clients);
        let Some(client) = clients.get_mut(session) else { return false };
        if client.count == 0 { return false }
        client.count -= 1;
        if client.count == 0 {
            clients.remove(session);
        }
        let last = !clients.values().any(|client| client.count > 0);
        if last {
            connections.remove(&user_id);
        }
        let after = connections.get(&user_id)
            .map_or_else(|| UserPresence { online: false, status: "online", mobile: false }, UserPresence::from_clients);
        self.publish_presence(user_id, before, after);
        last
    }

}

#[cfg(test)]
mod limiter_tests {
    use super::Limiter;
    use std::time::Duration;

    #[test]
    fn cleanup_keeps_long_window_counts_when_a_short_window_key_triggers_it() {
        let mut limiter = Limiter::default();
        let long = Duration::from_secs(300);
        for _ in 0..3 {
            limiter.record("login:victim", long);
        }
        for n in 0..5001 {
            limiter.record(&format!("flood:{n}"), long);
        }
        std::thread::sleep(Duration::from_millis(5));
        // A short window, past the 5000-key mark, sweeps every key.
        limiter.record("typing:1", Duration::from_millis(1));
        assert_eq!(limiter.count("login:victim", long), 3);
    }
}

#[cfg(test)]
mod edit_access_tests {
    use super::*;

    fn user(id: i64) -> AuthUser {
        AuthUser {
            id,
            username: format!("user{id}"),
            display_name: format!("User {id}"),
            role: "member".into(),
            avatar_at: None,
            session: "test".into(),
            timeout_until: None,
            owner: false,
        }
    }

    async fn edit(state: &Arc<AppState>, who: i64, text: &str) -> StatusCode {
        match edit_message(
            State(state.clone()),
            user(who),
            Path(1),
            Json(EditMessage {
                content: text.into(),
            }),
        )
        .await
        {
            Ok(_) => StatusCode::OK,
            Err(ApiError(status, _)) => status,
        }
    }

    #[tokio::test]
    async fn someone_removed_from_a_server_cannot_edit_what_they_said_there() {
        let db = crate::db::open_memory().await.unwrap();
        for sql in [
            "INSERT INTO users(id,username,display_name,password_hash,role,created_at) VALUES (1,'alice','Alice','x','member',0),(2,'bob','Bob','x','member',0)",
            "INSERT INTO servers(id,name,owner_id,created_at) VALUES (1,'Friends',1,0)",
            "INSERT INTO server_members(server_id,user_id) VALUES (1,1),(1,2)",
            "INSERT INTO channels(id,name,created_at,server_id) VALUES (900,'s1-general',0,1)",
            "INSERT INTO messages(id,channel_id,user_id,content,created_at) VALUES (1,900,2,'hello',0)",
        ] {
            sqlx::query(sql).execute(&db).await.unwrap();
        }
        let chat = Arc::new(Chat::new(db, "code".into()));
        let state = Arc::new(AppState {
            chat: chat.clone(),
        });
        assert_eq!(edit(&state, 2, "hello again").await, StatusCode::OK);
        sqlx::query("DELETE FROM server_members WHERE server_id=1 AND user_id=2")
            .execute(&chat.db)
            .await
            .unwrap();
        assert_ne!(edit(&state, 2, "rewritten").await, StatusCode::OK);
        let content: String = sqlx::query_scalar("SELECT content FROM messages WHERE id=1")
            .fetch_one(&chat.db)
            .await
            .unwrap();
        assert_eq!(content, "hello again");
    }
}

#[cfg(test)]
mod presence_tests {
    use super::Hub;

    #[test]
    fn combines_desktop_and_foreground_mobile_sessions() {
        let hub = Hub::new();
        hub.connect_session(1, "mac", false, true);
        hub.connect_session(1, "windows", false, true);
        hub.set_status(1, "mac", "away");
        assert_eq!(hub.status_of(1), "online");

        hub.set_status(1, "windows", "away");
        assert_eq!(hub.status_of(1), "away");
        hub.connect_session(1, "phone", true, true);
        assert_eq!(hub.status_of(1), "online");
        assert_eq!(hub.presence_snapshot().2, vec![1]);

        hub.set_status(1, "mac", "online");
        assert!(hub.presence_snapshot().2.is_empty());
        assert!(!hub.disconnect(1, "mac"));
        assert_eq!(hub.presence_snapshot().2, vec![1]);
        hub.set_mobile_foreground(1, "phone", false);
        assert_eq!(hub.status_of(1), "away");
        assert!(hub.presence_snapshot().2.is_empty());

        assert!(!hub.disconnect(1, "windows"));
        assert!(hub.disconnect(1, "phone"));
        assert!(hub.online_ids().is_empty());
    }
}

pub(crate) fn chat(state: &AppState) -> &Arc<Chat> {
    &state.chat
}

fn message_json(row: &SqliteRow) -> serde_json::Value {
    json!({
        "id": row.get::<i64, _>("id"),
        "channelId": row.get::<i64, _>("channel_id"),
        "content": row.get::<String, _>("content"),
        "createdAt": row.get::<i64, _>("created_at"),
        "author": {
            "id": row.get::<i64, _>("uid"),
            "username": row.get::<String, _>("username"),
            "displayName": row.get::<String, _>("display_name"),
            "avatarAt": row.get::<Option<i64>, _>("avatar_at"),
        },
        "sticker": row.get::<Option<i64>, _>("sticker_id").map(|id| json!({
            "id": id,
            "name": row.get::<Option<String>, _>("sticker_name"),
            "mediaId": row.get::<Option<String>, _>("sticker_media"),
        })),
        "attachment": row.get::<Option<String>, _>("attachment_id").map(|id| json!({
            "id": id,
            "mime": row.get::<Option<String>, _>("attachment_mime"),
            "size": row.get::<Option<i64>, _>("attachment_size"),
            "name": row.get::<Option<String>, _>("attachment_name"),
        })),
        "reactions": [],
        "editedAt": row.get::<Option<i64>, _>("edited_at"),
        "replyTo": row.get::<Option<i64>, _>("reply_to").map(|id| {
            let deleted = row.get::<Option<i64>, _>("reply_deleted").is_some()
                || row.get::<Option<String>, _>("reply_author").is_none();
            let text = row.get::<Option<String>, _>("reply_content").unwrap_or_default();
            json!({
                "id": id,
                "deleted": deleted,
                "author": row.get::<Option<String>, _>("reply_author"),
                "content": if deleted { String::new() } else { text.chars().take(120).collect::<String>() },
                "hasMedia": !deleted && (row.get::<Option<String>, _>("reply_media").is_some()
                    || row.get::<Option<i64>, _>("reply_sticker").is_some()),
            })
        }),
    })
}

const MESSAGE_SELECT: &str = "SELECT m.id, m.channel_id, m.content, m.created_at, \
     u.id AS uid, u.username, u.display_name, u.avatar_at, \
     m.sticker_id, s.name AS sticker_name, s.media_id AS sticker_media, \
     m.attachment_id, a.mime AS attachment_mime, a.size AS attachment_size, \
     a.name AS attachment_name, m.edited_at, m.reply_to, \
     r.content AS reply_content, r.deleted_at AS reply_deleted, \
     r.attachment_id AS reply_media, r.sticker_id AS reply_sticker, \
     ru.display_name AS reply_author \
     FROM messages m JOIN users u ON u.id = m.user_id \
     LEFT JOIN stickers s ON s.id = m.sticker_id \
     LEFT JOIN media a ON a.id = m.attachment_id \
     LEFT JOIN messages r ON r.id = m.reply_to \
     LEFT JOIN users ru ON ru.id = r.user_id";

// ------------------------------------------------------------------ users

pub async fn users(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
) -> ApiResult<serde_json::Value> {
    let chat = chat(&state);
    let rows = sqlx::query(
        "SELECT id, username, display_name, role, avatar_at, disabled_at, timeout_until, owner FROM users ORDER BY display_name COLLATE NOCASE",
    )
    .fetch_all(&chat.db)
    .await
    .map_err(internal)?;
    let online = chat.hub.online_ids();
    let users: Vec<_> = rows
        .iter()
        .map(|row| {
            let id = row.get::<i64, _>("id");
            json!({
                "id": id,
                "username": row.get::<String, _>("username"),
                "displayName": row.get::<String, _>("display_name"),
                "role": row.get::<String, _>("role"),
                "avatarAt": row.get::<Option<i64>, _>("avatar_at"),
                "disabled": row.get::<Option<i64>, _>("disabled_at").is_some(),
                "online": online.contains(&id),
                "status": chat.hub.status_of(id),
                "owner": row.get::<i64, _>("owner") != 0,
                // Who is timed out is for admins (and the person) to know.
                "timeoutUntil": (user.role == "admin")
                    .then(|| row.get::<Option<i64>, _>("timeout_until"))
                    .flatten()
                    .filter(|until| *until > crate::db::now_ms()),
            })
        })
        .collect();
    Ok(Json(json!({ "users": users })))
}

// --------------------------------------------------------------- channels

pub async fn channels(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
) -> ApiResult<serde_json::Value> {
    let chat = chat(&state);
    let rows = sqlx::query(
        "SELECT c.id, COALESCE(c.server_channel_name, c.name) AS name, c.server_id, c.topic, c.kind, c.private, c.readonly, c.dm, c.pins, \
           (SELECT cm.user_id FROM channel_members cm \
              WHERE cm.channel_id = c.id AND cm.user_id != ?1 LIMIT 1) AS peer_id, \
           (SELECT COUNT(*) FROM messages m WHERE m.channel_id = c.id \
              AND m.deleted_at IS NULL AND m.user_id != ?1 \
              AND m.id > COALESCE((SELECT last_read_id FROM read_state r \
                                   WHERE r.user_id = ?1 AND r.channel_id = c.id), 0)) AS unread, \
           COALESCE((SELECT MAX(id) FROM messages m \
                     WHERE m.channel_id = c.id AND m.deleted_at IS NULL), 0) AS last_id \
         FROM channels c \
         WHERE ((c.private = 0 AND c.dm = 0) OR EXISTS (SELECT 1 FROM server_members sm WHERE sm.server_id = c.server_id AND sm.user_id = ?1) \
            OR EXISTS (SELECT 1 FROM channel_members m WHERE m.channel_id = c.id AND m.user_id = ?1) \
            OR (c.dm = 0 AND ?2 = 1)) \
         AND (c.server_id IS NULL OR EXISTS (SELECT 1 FROM server_members sm WHERE sm.server_id = c.server_id AND sm.user_id = ?1)) \
         ORDER BY c.id",
    )
    .bind(user.id)
    .bind(i64::from(user.role == "admin"))
    .fetch_all(&chat.db)
    .await
    .map_err(internal)?;
    let channels: Vec<_> = rows
        .iter()
        .map(|row| {
            json!({
                "id": row.get::<i64, _>("id"),
                "serverId": row.get::<Option<i64>, _>("server_id"),
                "name": row.get::<String, _>("name"),
                "topic": row.get::<String, _>("topic"),
                "kind": row.get::<String, _>("kind"),
                "private": row.get::<i64, _>("private") != 0,
                "readonly": row.get::<i64, _>("readonly") != 0,
                "dm": row.get::<i64, _>("dm") != 0,
                "pins": row.get::<i64, _>("pins") != 0,
                "peerId": row.get::<Option<i64>, _>("peer_id"),
                "unread": row.get::<i64, _>("unread"),
                "lastMessageId": row.get::<i64, _>("last_id"),
            })
        })
        .collect();
    Ok(Json(json!({ "channels": channels })))
}

#[derive(Deserialize)]
pub struct NewChannel {
    name: String,
    topic: Option<String>,
    /// "text" (default) or "voice".
    kind: Option<String>,
}

pub(crate) fn valid_channel_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphanumeric())
        && name.len() <= 32
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// Names the server gives channels of its own: `dm-1-2` for a direct message and
/// `server-3-name` for a channel in a server. Channel names are unique, so a
/// top-level channel called one of these would block that DM or server channel.
pub(crate) fn reserved_channel_name(name: &str) -> bool {
    let number = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    if let Some(rest) = name.strip_prefix("dm-") {
        return rest
            .split_once('-')
            .is_some_and(|(a, b)| number(a) && number(b));
    }
    if let Some(rest) = name.strip_prefix("server-") {
        return rest.split_once('-').is_some_and(|(id, _)| number(id));
    }
    false
}

pub async fn create_channel(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Json(request): Json<NewChannel>,
) -> ApiResult<serde_json::Value> {
    let chat = chat(&state);
    if user.role != "admin" {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "Only an admin can create channels.",
        ));
    }
    if !valid_channel_name(&request.name) {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "Channel names use lowercase letters, digits and dashes (up to 32).",
        ));
    }
    if reserved_channel_name(&request.name) {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "That name is kept for direct messages and servers. Choose another.",
        ));
    }
    let kind = request.kind.as_deref().unwrap_or("text");
    if !matches!(kind, "text" | "voice") {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "A channel is text or voice.",
        ));
    }
    let topic = request.topic.unwrap_or_default();
    if topic.chars().count() > 120 || topic.chars().any(char::is_control) {
        return Err(ApiError(StatusCode::BAD_REQUEST, "The topic is too long."));
    }
    let result =
        sqlx::query("INSERT INTO channels (name, topic, kind, created_at) VALUES (?, ?, ?, ?)")
            .bind(&request.name)
            .bind(&topic)
            .bind(kind)
            .bind(now_ms())
            .execute(&chat.db)
            .await;
    let id = match result {
        Ok(done) => done.last_insert_rowid(),
        Err(sqlx::Error::Database(error)) if error.is_unique_violation() => {
            return Err(ApiError(
                StatusCode::CONFLICT,
                "That channel already exists.",
            ));
        }
        Err(error) => return Err(internal(error)),
    };
    let channel = json!({
        "id": id, "name": request.name, "topic": topic, "kind": kind, "unread": 0, "lastMessageId": 0,
    });
    chat.hub
        .publish(json!({ "type": "channel", "channel": channel }));
    crate::moderation::audit(chat, user.id, "channel_create", None, &request.name).await;
    Ok(Json(channel))
}

// --------------------------------------------------------------- messages

#[derive(Deserialize)]
pub struct HistoryQuery {
    before: Option<i64>,
    after: Option<i64>,
    limit: Option<i64>,
}

/// Without parameters: the newest messages. `before=id`: the page of older ones.
/// `after=id`: everything newer (used to catch up after a reconnect).
pub async fn history(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(channel_id): Path<i64>,
    Query(query): Query<HistoryQuery>,
) -> ApiResult<serde_json::Value> {
    let chat = chat(&state);
    crate::access::ensure_text(chat, &user, channel_id).await?;
    let limit = query.limit.unwrap_or(HISTORY_DEFAULT).clamp(1, HISTORY_MAX);

    let (rows, has_more) = if let Some(after) = query.after {
        let rows = sqlx::query(&format!(
            "{MESSAGE_SELECT} WHERE m.channel_id = ? AND m.id > ? AND m.deleted_at IS NULL \
             ORDER BY m.id ASC LIMIT ?"
        ))
        .bind(channel_id)
        .bind(after)
        .bind(limit + 1)
        .fetch_all(&chat.db)
        .await
        .map_err(internal)?;
        let more = rows.len() as i64 > limit;
        (
            rows.into_iter().take(limit as usize).collect::<Vec<_>>(),
            more,
        )
    } else {
        let before = query.before.unwrap_or(i64::MAX);
        let mut rows = sqlx::query(&format!(
            "{MESSAGE_SELECT} WHERE m.channel_id = ? AND m.id < ? AND m.deleted_at IS NULL \
             ORDER BY m.id DESC LIMIT ?"
        ))
        .bind(channel_id)
        .bind(before)
        .bind(limit + 1)
        .fetch_all(&chat.db)
        .await
        .map_err(internal)?;
        let more = rows.len() as i64 > limit;
        rows.truncate(limit as usize);
        rows.reverse();
        (rows, more)
    };
    let mut messages: Vec<_> = rows.iter().map(message_json).collect();
    crate::polls::attach(&chat.db, &mut messages).await?;
    crate::media::attach_reactions(&chat.db, &mut messages).await?;
    Ok(Json(json!({ "messages": messages, "hasMore": has_more })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewMessage {
    content: Option<String>,
    /// A sticker, sent on its own.
    sticker_id: Option<i64>,
    /// A picture or GIF uploaded earlier by the sender, with or without text.
    attachment_id: Option<String>,
    /// The message this one answers (in the same channel).
    reply_to: Option<i64>,
    /// Choices to vote on; the text is the question.
    poll: Option<crate::polls::NewPoll>,
}

/// One message as the apps receive it, without its reactions.
pub(crate) async fn load_message(
    db: &sqlx::SqlitePool,
    id: i64,
) -> Result<serde_json::Value, ApiError> {
    let row = sqlx::query(&format!("{MESSAGE_SELECT} WHERE m.id = ?"))
        .bind(id)
        .fetch_one(db)
        .await
        .map_err(internal)?;
    let mut messages = [message_json(&row)];
    crate::polls::attach(db, &mut messages).await?;
    let [message] = messages;
    Ok(message)
}

fn clean_content(raw: &str) -> Option<String> {
    let text = raw.trim();
    let allowed = |c: char| !c.is_control() || c == '\n' || c == '\t';
    (text.chars().count() <= MAX_MESSAGE_CHARS && text.chars().all(allowed))
        .then(|| text.to_owned())
}

pub async fn send(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(channel_id): Path<i64>,
    Json(request): Json<NewMessage>,
) -> ApiResult<serde_json::Value> {
    crate::moderation::ensure_active(&user)?;
    let chat = chat(&state);
    let Some(content) = clean_content(request.content.as_deref().unwrap_or("")) else {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "A message is up to 4000 characters of text.",
        ));
    };
    if request.sticker_id.is_some() && request.attachment_id.is_some() {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "Send a sticker or a picture, not both.",
        ));
    }
    if request.sticker_id.is_some() && !content.is_empty() {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "A sticker is sent on its own.",
        ));
    }
    if content.is_empty() && request.sticker_id.is_none() && request.attachment_id.is_none() {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "A message needs text, a picture or a sticker.",
        ));
    }
    if let Some(poll) = &request.poll {
        poll.choices()?;
        if content.is_empty() || request.sticker_id.is_some() || request.attachment_id.is_some() {
            return Err(ApiError(
                StatusCode::BAD_REQUEST,
                "A poll is a question and its choices, nothing else.",
            ));
        }
    }
    if !chat.allow(&format!("send:{}", user.id), 10, Duration::from_secs(10)) {
        return Err(ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            "You are sending messages too fast.",
        ));
    }
    let channel_info = crate::access::ensure_text(chat, &user, channel_id).await?;
    if channel_info.readonly && user.role != "admin" {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "Only admins can post in this channel.",
        ));
    }
    if let Some(id) = request.sticker_id {
        let found = sqlx::query("SELECT 1 FROM stickers WHERE id = ? AND deleted_at IS NULL")
            .bind(id)
            .fetch_optional(&chat.db)
            .await
            .map_err(internal)?;
        if found.is_none() {
            return Err(ApiError(StatusCode::BAD_REQUEST, "No such sticker."));
        }
    }
    if let Some(id) = &request.attachment_id {
        let found =
            sqlx::query("SELECT kind, created_by FROM media WHERE id = ? ")
                .bind(id)
                .fetch_optional(&chat.db)
                .await
                .map_err(internal)?;
        // Your own upload, or one that has already been posted (so a GIF
        // someone shared can be sent again from the GIF browser).
        let mut usable = false;
        if let Some(row) = found.filter(|row| row.get::<String, _>("kind") == "attachment") {
            usable = row.get::<i64, _>("created_by") == user.id;
            if !usable {
                usable = sqlx::query("SELECT 1 FROM messages WHERE attachment_id = ? LIMIT 1")
                    .bind(id)
                    .fetch_optional(&chat.db)
                    .await
                    .map_err(internal)?
                    .is_some();
            }
        }
        if !usable {
            return Err(ApiError(StatusCode::BAD_REQUEST, "No such attachment."));
        }
    }
    if let Some(reply) = request.reply_to {
        let found = sqlx::query(
            "SELECT 1 FROM messages WHERE id = ? AND channel_id = ? AND deleted_at IS NULL",
        )
        .bind(reply)
        .bind(channel_id)
        .fetch_optional(&chat.db)
        .await
        .map_err(internal)?;
        if found.is_none() {
            return Err(ApiError(
                StatusCode::BAD_REQUEST,
                "That message is gone, so it cannot be replied to.",
            ));
        }
    }
    let done = sqlx::query(
        "INSERT INTO messages (channel_id, user_id, content, created_at, sticker_id, attachment_id, reply_to) \
         VALUES (?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(channel_id)
    .bind(user.id)
    .bind(&content)
    .bind(now_ms())
    .bind(request.sticker_id)
    .bind(&request.attachment_id)
    .bind(request.reply_to)
    .execute(&chat.db)
    .await
    .map_err(internal)?;
    if let Some(poll) = &request.poll {
        poll.save(&chat.db, done.last_insert_rowid()).await?;
    }
    let message = load_message(&chat.db, done.last_insert_rowid()).await?;
    crate::access::publish(
        chat,
        channel_id,
        json!({ "type": "message", "message": message }),
    )
    .await;
    Ok(Json(message))
}

pub async fn delete_message(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(message_id): Path<i64>,
) -> ApiResult<serde_json::Value> {
    let chat = chat(&state);
    let found =
        sqlx::query("SELECT user_id, channel_id FROM messages WHERE id = ? AND deleted_at IS NULL")
            .bind(message_id)
            .fetch_optional(&chat.db)
            .await
            .map_err(internal)?
            .ok_or(ApiError(StatusCode::NOT_FOUND, "No such message."))?;
    let author: i64 = found.get("user_id");
    let channel_id: i64 = found.get("channel_id");
    let channel = crate::access::ensure_read(chat, &user, channel_id).await;
    if author != user.id {
        channel?;
    } else if let Ok(channel) = &channel {
        crate::pins::ensure_may_touch(channel, &user)?;
    }
    if author != user.id && user.role != "admin" {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "You can only delete your own messages.",
        ));
    }
    sqlx::query("UPDATE messages SET deleted_at = ? WHERE id = ?")
        .bind(now_ms())
        .bind(message_id)
        .execute(&chat.db)
        .await
        .map_err(internal)?;
    crate::access::publish(
        chat,
        channel_id,
        json!({
            "type": "message_delete", "channelId": channel_id, "id": message_id,
        }),
    )
    .await;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadMarker {
    message_id: i64,
}

pub async fn mark_read(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(channel_id): Path<i64>,
    Json(request): Json<ReadMarker>,
) -> ApiResult<serde_json::Value> {
    let chat = chat(&state);
    crate::access::ensure_read(chat, &user, channel_id).await?;
    sqlx::query(
        "INSERT INTO read_state (user_id, channel_id, last_read_id) VALUES (?, ?, ?) \
         ON CONFLICT(user_id, channel_id) DO UPDATE \
         SET last_read_id = MAX(last_read_id, excluded.last_read_id)",
    )
    .bind(user.id)
    .bind(channel_id)
    .bind(request.message_id.max(0))
    .execute(&chat.db)
    .await
    .map_err(internal)?;
    // Others see "seen by" update live.
    crate::access::publish(
        chat,
        channel_id,
        json!({
            "type": "read", "channelId": channel_id, "userId": user.id,
            "messageId": request.message_id.max(0),
        }),
    )
    .await;
    Ok(Json(json!({ "ok": true })))
}

/// `GET /api/channels/{id}/reads`: how far each person has read, for "seen by".
pub async fn reads(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(channel_id): Path<i64>,
) -> ApiResult<serde_json::Value> {
    let chat = chat(&state);
    crate::access::ensure_read(chat, &user, channel_id).await?;
    let rows = sqlx::query("SELECT user_id, last_read_id FROM read_state WHERE channel_id = ?")
        .bind(channel_id)
        .fetch_all(&chat.db)
        .await
        .map_err(internal)?;
    let reads: Vec<_> = rows
        .iter()
        .map(|row| {
            json!({
                "userId": row.get::<i64, _>("user_id"),
                "messageId": row.get::<i64, _>("last_read_id"),
            })
        })
        .collect();
    Ok(Json(json!({ "reads": reads })))
}

#[derive(Deserialize)]
pub struct EditMessage {
    content: String,
}

/// `PATCH /api/messages/{id}`: the author changes the text of their own message.
pub async fn edit_message(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(message_id): Path<i64>,
    Json(request): Json<EditMessage>,
) -> ApiResult<serde_json::Value> {
    crate::moderation::ensure_active(&user)?;
    let chat = chat(&state);
    let Some(content) = clean_content(&request.content) else {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "A message is up to 4000 characters of text.",
        ));
    };
    let found = sqlx::query(
        "SELECT user_id, channel_id, sticker_id, attachment_id FROM messages \
         WHERE id = ? AND deleted_at IS NULL",
    )
    .bind(message_id)
    .fetch_optional(&chat.db)
    .await
    .map_err(internal)?
    .ok_or(ApiError(StatusCode::NOT_FOUND, "No such message."))?;
    if found.get::<i64, _>("user_id") != user.id {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "You can only edit your own messages.",
        ));
    }
    // Someone taken out of a private channel or server cannot keep rewriting what they
    // said there: everyone still in it would see the changes.
    let channel =
        crate::access::ensure_read(chat, &user, found.get::<i64, _>("channel_id")).await?;
    crate::pins::ensure_may_touch(&channel, &user)?;
    let is_poll = sqlx::query("SELECT 1 FROM polls WHERE message_id = ?")
        .bind(message_id)
        .fetch_optional(&chat.db)
        .await
        .map_err(internal)?
        .is_some();
    if is_poll {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "A poll's question cannot be changed. Delete it instead.",
        ));
    }
    if found.get::<Option<i64>, _>("sticker_id").is_some() {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "A sticker has no text to edit.",
        ));
    }
    if content.is_empty() && found.get::<Option<String>, _>("attachment_id").is_none() {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "A message needs some text. Delete it instead.",
        ));
    }
    if !chat.allow(&format!("edit:{}", user.id), 10, Duration::from_secs(10)) {
        return Err(ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            "You are editing too fast.",
        ));
    }
    let at = now_ms();
    sqlx::query("UPDATE messages SET content = ?, edited_at = ? WHERE id = ?")
        .bind(&content)
        .bind(at)
        .bind(message_id)
        .execute(&chat.db)
        .await
        .map_err(internal)?;
    crate::access::publish(
        chat,
        found.get::<i64, _>("channel_id"),
        json!({
            "type": "message_edit", "channelId": found.get::<i64, _>("channel_id"),
            "id": message_id, "content": content, "editedAt": at,
        }),
    )
    .await;
    Ok(Json(
        json!({ "ok": true, "content": content, "editedAt": at }),
    ))
}

#[derive(Deserialize)]
pub struct SearchQuery {
    q: String,
    channel: Option<i64>,
    limit: Option<i64>,
}

/// `GET /api/search?q=words&channel=id`: messages whose text contains the words.
pub async fn search(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Query(query): Query<SearchQuery>,
) -> ApiResult<serde_json::Value> {
    let chat = chat(&state);
    // A leading-% LIKE cannot use an index, so each search scans the table;
    // keep it occasional like the other expensive lookups.
    if !chat.allow(
        &format!("search:{}", user.id),
        30,
        std::time::Duration::from_secs(60),
    ) {
        return Err(ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            "Searching too fast. Try again in a moment.",
        ));
    }
    let words: Vec<String> = query
        .q
        .split_whitespace()
        .take(6)
        .map(|word| word.chars().take(60).collect())
        .collect();
    if words.is_empty() {
        return Ok(Json(json!({ "messages": [] })));
    }
    // Every word must appear; % _ and \ in the words are matched literally.
    let mut sql = format!(
        "{MESSAGE_SELECT} WHERE m.deleted_at IS NULL AND c.kind = 'text' \
         AND (c.server_id IS NULL OR EXISTS (SELECT 1 FROM server_members sm WHERE sm.server_id = c.server_id AND sm.user_id = ?)) \
         AND ((c.server_id IS NOT NULL) OR (c.private = 0 AND c.dm = 0) \
              OR EXISTS (SELECT 1 FROM channel_members cm WHERE cm.channel_id = c.id AND cm.user_id = ?) \
              OR (c.dm = 0 AND ? = 1))"
    );
    sql = sql.replace(
        "FROM messages m JOIN users u ON u.id = m.user_id",
        "FROM messages m JOIN channels c ON c.id = m.channel_id JOIN users u ON u.id = m.user_id",
    );
    for _ in &words {
        sql.push_str(" AND m.content LIKE ? ESCAPE '\\'");
    }
    if query.channel.is_some() {
        sql.push_str(" AND m.channel_id = ?");
    }
    sql.push_str(" ORDER BY m.id DESC LIMIT ?");
    let mut statement = sqlx::query(&sql)
        .bind(user.id)
        .bind(user.id)
        .bind(i64::from(user.role == "admin"));
    for word in &words {
        let escaped = word
            .replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_");
        statement = statement.bind(format!("%{escaped}%"));
    }
    if let Some(channel) = query.channel {
        statement = statement.bind(channel);
    }
    let rows = statement
        .bind(query.limit.unwrap_or(40).clamp(1, 100))
        .fetch_all(&chat.db)
        .await
        .map_err(internal)?;
    let mut messages: Vec<_> = rows.iter().map(message_json).collect();
    crate::polls::attach(&chat.db, &mut messages).await?;
    Ok(Json(json!({ "messages": messages })))
}

// --------------------------------------------------------------- pictures

const MAX_AVATAR_BYTES: usize = 200 * 1024;
pub const AVATAR_BODY_LIMIT: usize = MAX_AVATAR_BYTES + 1024;

/// The picture's type from its first bytes, so a wrong label cannot pass.
fn image_type(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]) {
        Some("image/png")
    } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        Some("image/jpeg")
    } else if bytes.len() > 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

pub async fn set_avatar(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    body: axum::body::Bytes,
) -> ApiResult<serde_json::Value> {
    let chat = chat(&state);
    if body.len() > MAX_AVATAR_BYTES {
        return Err(ApiError(
            StatusCode::PAYLOAD_TOO_LARGE,
            "That picture is too big. 200 KB at most.",
        ));
    }
    if image_type(&body).is_none() {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "Use a PNG, JPEG or WebP picture.",
        ));
    }
    if !chat.allow(&format!("avatar:{}", user.id), 6, Duration::from_secs(60)) {
        return Err(ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            "Slow down. Try again in a minute.",
        ));
    }
    store_avatar(chat, user.id, Some(&body)).await
}

pub async fn delete_avatar(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
) -> ApiResult<serde_json::Value> {
    store_avatar(chat(&state), user.id, None).await
}

async fn store_avatar(
    chat: &Chat,
    user_id: i64,
    bytes: Option<&[u8]>,
) -> ApiResult<serde_json::Value> {
    let at = bytes.map(|_| now_ms());
    sqlx::query("UPDATE users SET avatar = ?, avatar_at = ? WHERE id = ?")
        .bind(bytes)
        .bind(at)
        .bind(user_id)
        .execute(&chat.db)
        .await
        .map_err(internal)?;
    chat.hub.publish(json!({
        "type": "profile", "userId": user_id, "avatarAt": at,
    }));
    Ok(Json(json!({ "avatarAt": at })))
}

pub async fn get_avatar(
    State(state): State<Arc<AppState>>,
    _user: AuthUser,
    Path(user_id): Path<i64>,
) -> Result<axum::response::Response, ApiError> {
    use axum::{http::header, response::IntoResponse};
    let chat = chat(&state);
    let row = sqlx::query("SELECT avatar FROM users WHERE id = ?")
        .bind(user_id)
        .fetch_optional(&chat.db)
        .await
        .map_err(internal)?;
    let bytes = row
        .and_then(|row| row.get::<Option<Vec<u8>>, _>("avatar"))
        .ok_or(ApiError(StatusCode::NOT_FOUND, "No picture."))?;
    let kind = image_type(&bytes).unwrap_or("application/octet-stream");
    Ok((
        [
            (header::CONTENT_TYPE, kind),
            (header::CACHE_CONTROL, "private, max-age=86400"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        bytes,
    )
        .into_response())
}
