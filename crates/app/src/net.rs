//! Talking to the chat server: signing in, asking for things, and the live connection that brings news.
//! It knows nothing about the interface.

use iced::futures::channel::mpsc::{Sender, UnboundedSender, unbounded};
use iced::futures::{SinkExt, Stream, StreamExt};
use reqwest::{Method, RequestBuilder, Url};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::net::{IpAddr, Ipv4Addr};
use std::sync::{Arc, LazyLock};
use std::time::Duration;
use tokio::time::{Instant, sleep, timeout};
use tokio_tungstenite::tungstenite::Message as Frame;

/// The biggest picture that is fetched to show in a channel.
pub const PICTURE_BYTES: u64 = 16 << 20;
/// How long the live connection may be silent. We ask for an answer more often than that.
const SILENCE: Duration = Duration::from_secs(45);

static HTTP: LazyLock<reqwest::Client> = LazyLock::new(|| {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(30))
        // The session goes to the server the person chose, never to wherever it points
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("set up the network")
});

#[derive(Clone, Debug, PartialEq)]
pub struct Fail {
    /// The session is over: only signing in again helps.
    pub signed_out: bool,
    pub why: String,
}

impl From<&str> for Fail {
    fn from(why: &str) -> Self {
        Fail { signed_out: false, why: why.into() }
    }
}

pub type Answer<T> = Result<T, Fail>;

// What the server says. Anything it adds later is ignored.

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct User {
    pub id: i64,
    pub display_name: String,
    #[serde(default)]
    pub avatar_at: Option<i64>,
    #[serde(default)]
    pub online: bool,
    #[serde(default)]
    pub disabled: bool,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Channel {
    pub id: i64,
    #[serde(default)]
    pub server_id: Option<i64>,
    pub name: String,
    #[serde(default)]
    pub topic: String,
    pub kind: String,
    #[serde(default)]
    pub dm: bool,
    #[serde(default)]
    pub peer_id: Option<i64>,
    #[serde(default)]
    pub unread: u32,
}

/// A private server: a named group of channels.
#[derive(Clone, Debug, Deserialize)]
pub struct Group {
    pub id: i64,
    pub name: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Msg {
    pub id: i64,
    pub channel_id: i64,
    pub content: String,
    pub created_at: i64,
    pub author: User,
    #[serde(default)]
    pub sticker: Option<Sticker>,
    #[serde(default)]
    pub attachment: Option<File>,
    #[serde(default)]
    pub reactions: Vec<Reaction>,
    #[serde(default)]
    pub edited_at: Option<i64>,
    #[serde(default)]
    pub reply_to: Option<Quote>,
    #[serde(default)]
    pub poll: Option<Poll>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Sticker {
    pub media_id: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct File {
    pub id: String,
    pub mime: Option<String>,
    pub size: Option<u64>,
    pub name: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Reaction {
    /// An emoji, or `gif:` or `sticker:` and the id of a picture.
    pub emoji: String,
    pub user_ids: Vec<i64>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Quote {
    pub deleted: bool,
    pub author: Option<String>,
    pub content: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Poll {
    pub options: Vec<Choice>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Choice {
    pub text: String,
    pub user_ids: Vec<i64>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Page {
    pub messages: Vec<Msg>,
    pub has_more: bool,
}

/// Where someone is talking. No channel means nowhere.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Voice {
    pub user_id: i64,
    pub channel_id: Option<i64>,
}

/// A pass into a call.
#[derive(Clone, Deserialize)]
pub struct Pass {
    pub url: String,
    pub token: String,
}

impl std::fmt::Debug for Pass {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Pass for {}", self.url)
    }
}

/// News from the live connection.
#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", rename_all_fields = "camelCase")]
pub enum Live {
    /// Connected, at first or again. Things may have been missed in between.
    Ready { online: Vec<i64>, voice: Vec<Voice> },
    Message { message: Msg },
    MessageEdit { channel_id: i64, id: i64, content: String, edited_at: i64 },
    MessageDelete { channel_id: i64, id: i64 },
    Reaction { channel_id: i64, message_id: i64, user_id: i64, emoji: String, on: bool },
    Poll { channel_id: i64, id: i64, poll: Poll },
    /// Messages older than this were cleared.
    Purge {},
    Presence { user_id: i64, online: bool },
    Profile { user_id: i64, avatar_at: Option<i64> },
    UserUpdate { user_id: i64, display_name: Option<String>, disabled: Option<bool> },
    Voice(Voice),
    VoiceAdmin { action: String, user_id: i64 },
    Channel {},
    ChannelUpdate {},
    ChannelsChanged {},
    ChannelDelete { id: i64 },
    Error { message: String },
    /// The connection dropped. It is tried again by itself.
    #[serde(skip)]
    Offline,
    /// The server no longer knows this session.
    #[serde(skip)]
    SignedOut,
    #[serde(other)]
    Other,
}

#[derive(Clone)]
pub struct Session {
    base: Arc<str>,
    token: Arc<str>,
    pub me: i64,
    /// What the community is called.
    pub title: String,
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Session of {} at {}", self.me, self.base)
    }
}

/// A computer at home or on a private network, where a certificate is rarely possible.
fn nearby(host: &str) -> bool {
    let host = host.trim_matches(['[', ']']);
    match host.parse() {
        Ok(IpAddr::V4(ip)) => ip.is_loopback() || ip.is_private() || u32::from(ip) >> 22 == u32::from(Ipv4Addr::new(100, 64, 0, 0)) >> 22,
        Ok(IpAddr::V6(ip)) => ip.is_loopback() || ip.is_unique_local(),
        Err(_) => !host.contains('.') || host.ends_with(".local") || host.ends_with(".localhost"),
    }
}

/// The server's address from what someone typed. Without `http://` or `https://`, only nearby
/// addresses go unencrypted, so a password never crosses the internet in the open by accident.
pub fn address(typed: &str) -> Result<String, &'static str> {
    const WRONG: &str = "That is not a server address.";
    let typed = typed.trim();
    if typed.is_empty() {
        return Err("Type the server's address.");
    }
    let read = |url: &str| Url::parse(url).ok().filter(|u| u.host().is_some()).ok_or(WRONG);
    let mut url = if typed.contains("://") { read(typed)? } else { read(&format!("http://{typed}"))? };
    if !typed.contains("://") && !nearby(url.host_str().unwrap_or_default()) {
        url = read(&format!("https://{typed}"))?;
    }
    if !matches!(url.scheme(), "http" | "https") || !url.username().is_empty() {
        return Err(WRONG);
    }
    Ok(url.origin().ascii_serialization())
}

async fn ask<T: DeserializeOwned>(r: RequestBuilder) -> Answer<T> {
    let answer = r.send().await.map_err(|_| "Can't reach the server.")?;
    let status = answer.status();
    let body = answer.bytes().await.map_err(|_| "The server stopped answering.")?;
    if status.is_success() {
        return serde_json::from_slice(&body).map_err(|_| "The server gave an answer this app does not understand.".into());
    }
    #[derive(Deserialize)]
    struct Refusal {
        error: String,
    }
    let why = serde_json::from_slice::<Refusal>(&body).map_or_else(|_| format!("The server answered \"{status}\"."), |r| r.error);
    Err(Fail { signed_out: status == 401, why })
}

/// Signs in, or makes an account first when there is an invite code.
pub async fn enter(server: String, user: String, pass: String, invite: Option<String>) -> Answer<Session> {
    #[derive(Deserialize)]
    struct Health {
        #[serde(default)]
        name: String,
    }
    #[derive(Deserialize)]
    struct Id {
        id: i64,
    }
    #[derive(Deserialize)]
    struct Entered {
        token: String,
        user: Id,
    }
    let base = address(&server)?;
    // Asked first, so that a wrong address never sees the password
    let health: Health = ask(HTTP.get(format!("{base}/health"))).await.map_err(|f| if f.why.starts_with("Can't") { f } else { "There is no chat server at that address.".into() })?;
    let (path, body) = match invite {
        Some(code) => ("register", json!({ "username": user.trim(), "password": pass, "inviteCode": code.trim() })),
        None => ("login", json!({ "username": user.trim(), "password": pass })),
    };
    let done: Entered = ask(HTTP.post(format!("{base}/api/auth/{path}")).json(&body)).await?;
    Ok(Session { base: base.into(), token: done.token.into(), me: done.user.id, title: health.name })
}

impl Session {
    pub fn request(&self, method: Method, path: &str) -> RequestBuilder {
        HTTP.request(method, format!("{}/api/{path}", self.base)).bearer_auth(&self.token)
    }

    pub async fn sign_out(self) {
        let _ = ask::<Value>(self.request(Method::POST, "auth/logout")).await;
    }
    pub async fn users(self) -> Answer<Vec<User>> {
        #[derive(Deserialize)]
        struct Users {
            users: Vec<User>,
        }
        ask::<Users>(self.request(Method::GET, "users")).await.map(|a| a.users)
    }
    pub async fn channels(self) -> Answer<(Vec<Channel>, Vec<Group>)> {
        #[derive(Deserialize)]
        struct Channels {
            channels: Vec<Channel>,
        }
        #[derive(Deserialize)]
        struct Groups {
            servers: Vec<Group>,
        }
        let (c, g) = tokio::try_join!(ask::<Channels>(self.request(Method::GET, "channels")), ask::<Groups>(self.request(Method::GET, "servers")))?;
        Ok((c.channels, g.servers))
    }
    /// The newest messages, or the ones before a message.
    pub async fn history(self, channel: i64, before: Option<i64>) -> Answer<Page> {
        let before = before.map_or(String::new(), |id| format!("&before={id}"));
        ask(self.request(Method::GET, &format!("channels/{channel}/messages?limit=50{before}"))).await
    }
    pub async fn say(self, channel: i64, text: String) -> Answer<Msg> {
        ask(self.request(Method::POST, &format!("channels/{channel}/messages")).json(&json!({ "content": text }))).await
    }
    pub async fn read(self, channel: i64, message: i64) -> Answer<()> {
        ask::<Value>(self.request(Method::POST, &format!("channels/{channel}/read")).json(&json!({ "messageId": message }))).await.map(drop)
    }
    pub async fn react(self, message: i64, emoji: String, on: bool) -> Answer<()> {
        ask::<Value>(self.request(Method::PUT, &format!("messages/{message}/reaction")).json(&json!({ "emoji": emoji, "on": on }))).await.map(drop)
    }
    pub async fn vote(self, message: i64, option: usize, on: bool) -> Answer<()> {
        ask::<Value>(self.request(Method::PUT, &format!("messages/{message}/vote")).json(&json!({ "option": option, "on": on }))).await.map(drop)
    }
    /// Opens the direct messages with someone.
    pub async fn direct(self, user: i64) -> Answer<Channel> {
        ask(self.request(Method::POST, "dms").json(&json!({ "userId": user }))).await
    }
    pub async fn pass(self, channel: i64) -> Answer<Pass> {
        ask(self.request(Method::POST, "voice/token").json(&json!({ "channelId": channel }))).await
    }
    /// A picture's file, unless it is missing or too big.
    pub async fn picture(self, path: String) -> Option<Vec<u8>> {
        let mut answer = self.request(Method::GET, &path).send().await.ok()?.error_for_status().ok()?;
        let mut all = Vec::new();
        while let Some(part) = answer.chunk().await.ok()? {
            all.extend_from_slice(&part);
            if all.len() as u64 > PICTURE_BYTES {
                return None;
            }
        }
        Some(all)
    }

    /// Opens the live connection and keeps it open. Dropping the `Line` ends it.
    pub fn live(&self) -> (Line, impl Stream<Item = Live> + Send + 'static) {
        let (line, mut frames) = unbounded::<String>();
        let s = self.clone();
        let news = iced::stream::channel(64, async move |mut out: Sender<Live>| {
            let mut wait = 1;
            loop {
                let started = Instant::now();
                match s.listen(&mut frames, &mut out).await {
                    End::Dropped => {}
                    End::SignedOut => {
                        let _ = out.send(Live::SignedOut).await;
                        return;
                    }
                    End::Closed => return,
                }
                if out.send(Live::Offline).await.is_err() {
                    return;
                }
                // A connection that lasted was fine, so the next try is quick again
                wait = if started.elapsed() > Duration::from_secs(30) { 1 } else { (wait * 2).min(30) };
                let again = sleep(Duration::from_secs(wait));
                tokio::pin!(again);
                loop {
                    tokio::select! {
                        _ = &mut again => break,
                        // What was said while offline is out of date by the time we are back
                        f = frames.next() => if f.is_none() { return },
                    }
                }
            }
        });
        (Line(line), news)
    }

    async fn listen(&self, frames: &mut (impl Stream<Item = String> + Unpin), out: &mut Sender<Live>) -> End {
        let url = format!("ws{}/api/ws", self.base.strip_prefix("http").unwrap_or(&self.base));
        let Ok(Ok((mut socket, _))) = timeout(Duration::from_secs(15), tokio_tungstenite::connect_async(url)).await else { return End::Dropped };
        let hello = json!({ "type": "auth", "token": &*self.token }).to_string();
        if socket.send(Frame::text(hello)).await.is_err() {
            return End::Dropped;
        }
        let mut heard = Instant::now();
        let mut beat = tokio::time::interval(SILENCE / 3);
        loop {
            tokio::select! {
                f = socket.next() => {
                    heard = Instant::now();
                    match f {
                        Some(Ok(Frame::Text(t))) => match serde_json::from_str(&t) {
                            Ok(Live::Error { message }) => return if message == "unauthorized" { End::SignedOut } else { End::Dropped },
                            Ok(Live::Other) | Err(_) => {}
                            Ok(news) => if out.send(news).await.is_err() { return End::Closed },
                        },
                        Some(Ok(Frame::Close(_)) | Err(_)) | None => return End::Dropped,
                        Some(Ok(_)) => {}
                    }
                }
                f = frames.next() => {
                    let Some(f) = f else {
                        let _ = socket.close(None).await;
                        return End::Closed;
                    };
                    if socket.send(Frame::text(f)).await.is_err() { return End::Dropped }
                }
                _ = beat.tick() => {
                    if heard.elapsed() > SILENCE || socket.send(Frame::text(r#"{"type":"ping"}"#)).await.is_err() { return End::Dropped }
                }
            }
        }
    }
}

enum End {
    Dropped,
    SignedOut,
    /// Nobody is listening any more.
    Closed,
}

/// Our side of the live connection.
pub struct Line(UnboundedSender<String>);

impl Line {
    /// Tells everyone which call we are in.
    pub fn voice(&self, channel: Option<i64>, muted: bool, sharing: bool) {
        let _ = self.0.unbounded_send(json!({ "type": "voice", "channelId": channel, "muted": muted, "sharing": sharing }).to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_nearby_servers_go_unencrypted_unless_asked() {
        for (typed, url) in [
            ("chat.example.com", "https://chat.example.com"),
            (" chat.example.com:8443/ ", "https://chat.example.com:8443"),
            ("203.0.113.9", "https://203.0.113.9"),
            ("100.128.0.1", "https://100.128.0.1"),
            ("localhost:3001", "http://localhost:3001"),
            ("192.168.1.20:3001", "http://192.168.1.20:3001"),
            ("100.64.0.9:3001", "http://100.64.0.9:3001"),
            ("[::1]:3001", "http://[::1]:3001"),
            ("nas", "http://nas"),
            ("http://chat.example.com", "http://chat.example.com"),
            ("https://chat.example.com/some/page?x", "https://chat.example.com"),
        ] {
            assert_eq!(address(typed).as_deref(), Ok(url), "{typed}");
        }
        for typed in ["", "ftp://x", "file:///c:/x", "http://", "two words", "http://me@evil.example"] {
            assert!(address(typed).is_err(), "{typed}");
        }
    }

    #[test]
    fn news_this_app_does_not_know_is_skipped() {
        let read = |s| serde_json::from_str::<Live>(s).unwrap();
        assert!(matches!(read(r#"{"type":"something_new","x":1}"#), Live::Other));
        assert!(matches!(read(r#"{"type":"channel","channel":{"id":1}}"#), Live::Channel {}));
        assert!(matches!(read(r#"{"type":"voice","userId":3,"channelId":null,"muted":false}"#), Live::Voice(Voice { user_id: 3, channel_id: None })));
    }
}
