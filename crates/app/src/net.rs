//! Talking to the chat server: signing in, asking for things, and the live connection that brings news.
//! It knows nothing about the interface.

mod data;
mod files;

pub use data::*;
pub use files::*;

use crate::keep::Key;
use iced::futures::channel::mpsc::{Sender, UnboundedSender, unbounded};
use iced::futures::channel::oneshot;
use iced::futures::{SinkExt, Stream, StreamExt};
use reqwest::{Method, RequestBuilder, Response, Url};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::time::{Instant, sleep, timeout};
use tokio_tungstenite::tungstenite::{Message as Frame, protocol::WebSocketConfig};

pub const PICTURE_BYTES: u64 = 16 << 20;

/// How long the live connection may be silent. We ask for an answer more often than that.
const SILENCE: Duration = Duration::from_secs(45);

/// The most the server may say at once, so that a broken one can't fill the memory.
const ANSWER_BYTES: u64 = 16 << 20;
const NEWS_BYTES: usize = 4 << 20;

const STALL: Duration = Duration::from_secs(60);

/// A file may take as long as it needs, as long as it moves.
const NO_HURRY: Duration = Duration::from_secs(30 * 24 * 60 * 60);

const REPORT: Duration = Duration::from_millis(100);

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
    pub signed_out: bool,
    pub why: String,
}

impl From<&str> for Fail {
    fn from(why: &str) -> Self {
        Fail {
            signed_out: false,
            why: why.into(),
        }
    }
}

impl From<String> for Fail {
    fn from(why: String) -> Self {
        Fail { signed_out: false, why }
    }
}

pub type Answer<T> = Result<T, Fail>;

#[derive(Clone)]
pub struct Session {
    base: Arc<str>,
    token: Arc<str>,
    pub me: i64,
    pub title: String,
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Session of {} at {}", self.me, self.base)
    }
}

/// Opens a page in the browser. Only addresses that are written in this program come here.
pub fn browse(url: &'static str) -> std::io::Result<()> {
    let (program, args): (&str, &[&str]) = if cfg!(windows) {
        ("rundll32", &["url.dll,FileProtocolHandler"])
    } else if cfg!(target_os = "macos") {
        ("open", &[])
    } else {
        ("xdg-open", &[])
    };
    std::process::Command::new(program)
        .args(args)
        .arg(url)
        .spawn()
        .map(drop)
}

/// A computer at home or on a private network, where a certificate is rarely possible.
fn nearby(host: &str) -> bool {
    let host = host.trim_matches(['[', ']']);
    match host.parse() {
        Ok(IpAddr::V4(ip)) => {
            ip.is_loopback() || ip.is_private() || u32::from(ip) >> 22 == u32::from(Ipv4Addr::new(100, 64, 0, 0)) >> 22
        }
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
    let mut url = if typed.contains("://") {
        read(typed)?
    } else {
        read(&format!("http://{typed}"))?
    };
    if !typed.contains("://") && !nearby(url.host_str().unwrap_or_default()) {
        url = read(&format!("https://{typed}"))?;
    }
    if !matches!(url.scheme(), "http" | "https") || !url.username().is_empty() {
        return Err(WRONG);
    }
    Ok(url.origin().ascii_serialization())
}

async fn whole(mut answer: Response, most: u64) -> Answer<Vec<u8>> {
    let mut all = Vec::new();
    while let Some(part) = answer.chunk().await.map_err(|_| "The server stopped answering.")? {
        all.extend_from_slice(&part);
        if all.len() as u64 > most {
            return Err("The server's answer is too long.".into());
        }
    }
    Ok(all)
}

async fn ask<T: DeserializeOwned>(r: RequestBuilder) -> Answer<T> {
    let answer = r.send().await.map_err(|_| "Can't reach the server.")?;
    let status = answer.status();
    let body = whole(answer, ANSWER_BYTES).await?;
    if status.is_success() {
        return serde_json::from_slice(&body)
            .map_err(|_| "The server gave an answer this app does not understand.".into());
    }
    #[derive(Deserialize)]
    struct Refusal {
        error: String,
    }
    let why = serde_json::from_slice::<Refusal>(&body)
        .map_or_else(|_| format!("The server answered \"{status}\"."), |r| r.error);
    Err(Fail {
        signed_out: status == 401,
        why,
    })
}

#[derive(Deserialize)]
struct Health {
    #[serde(default)]
    name: String,
}

/// Asked first, so that a wrong address never sees the password or the key.
async fn health(base: &str) -> Answer<Health> {
    ask(HTTP.get(format!("{base}/health"))).await.map_err(|f| {
        if f.why.starts_with("Can't") {
            f
        } else {
            "There is no chat server at that address.".into()
        }
    })
}

#[derive(Deserialize)]
struct Id {
    id: i64,
}

/// Goes on with a session from before. `signed_out` in the answer means that it is over.
pub async fn resume(key: Key) -> Answer<Session> {
    #[derive(Deserialize)]
    struct Me {
        user: Id,
    }
    let health = health(&key.server).await?;
    let mut s = Session {
        base: key.server,
        token: key.token,
        me: 0,
        title: health.name,
    };
    s.me = ask::<Me>(s.request(Method::GET, "auth/me")).await?.user.id;
    Ok(s)
}

pub async fn enter(server: String, user: String, pass: String, invite: Option<String>) -> Answer<Session> {
    #[derive(Deserialize)]
    struct Entered {
        token: String,
        user: Id,
    }
    let base = address(&server)?;
    let health = health(&base).await?;
    let (path, body) = match invite {
        Some(code) => (
            "register",
            json!({ "username": user.trim(), "password": pass, "inviteCode": code.trim() }),
        ),
        None => ("login", json!({ "username": user.trim(), "password": pass })),
    };
    let done: Entered = ask(HTTP.post(format!("{base}/api/auth/{path}")).json(&body)).await?;
    Ok(Session {
        base: base.into(),
        token: done.token.into(),
        me: done.user.id,
        title: health.name,
    })
}

#[derive(Deserialize)]
struct Stored {
    id: String,
}

impl Session {
    pub fn key(&self) -> Key {
        Key {
            server: self.base.clone(),
            token: self.token.clone(),
        }
    }

    pub fn request(&self, method: Method, path: &str) -> RequestBuilder {
        HTTP.request(method, format!("{}/api/{path}", self.base))
            .bearer_auth(&self.token)
    }

    pub async fn act(&self, method: Method, path: &str, body: Value) -> Answer<Value> {
        let r = self.request(method, path);
        ask(if body.is_null() { r } else { r.json(&body) }).await
    }

    /// The address other people use too, when the server is on the internet.
    pub fn public(&self) -> Option<String> {
        self.base.strip_prefix("https://").map(str::to_owned)
    }

    pub fn far(&self) -> bool {
        let here = |u: Url| {
            u.host_str().is_some_and(|h| {
                h == "localhost"
                    || h.trim_matches(['[', ']'])
                        .parse::<IpAddr>()
                        .is_ok_and(|ip| ip.is_loopback())
            })
        };
        self.public().is_none() && !Url::parse(&self.base).is_ok_and(here)
    }

    /// Our address for the server after it moved to another port. `None` if we reach it some other way.
    pub fn at_port(&self, old: &str, new: &str) -> Option<String> {
        self.base
            .strip_prefix("http://")?
            .strip_suffix(old)?
            .strip_suffix(':')
            .map(|host| format!("{host}:{new}"))
    }

    pub async fn ring(self, channel: i64, user: i64) -> Answer<()> {
        ask::<Value>(
            self.request(Method::POST, "voice/ring")
                .json(&json!({ "channelId": channel, "userId": user })),
        )
        .await
        .map(drop)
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
        let (c, g) = tokio::try_join!(
            ask::<Channels>(self.request(Method::GET, "channels")),
            ask::<Groups>(self.request(Method::GET, "servers"))
        )?;
        Ok((c.channels, g.servers))
    }

    /// The newest messages, or the ones before a message.
    pub async fn history(self, channel: i64, before: Option<i64>) -> Answer<Page> {
        let before = before.map_or(String::new(), |id| format!("&before={id}"));
        ask(self.request(Method::GET, &format!("channels/{channel}/messages?limit=50{before}"))).await
    }

    /// Sends a message. The server takes one file with each, so more files become more messages.
    pub fn say(self, channel: i64, mut post: Post, turn: Turn) -> impl Stream<Item = Step> + Send + 'static {
        iced::stream::channel(16, async move |mut out: Sender<Step>| {
            let Turn { before, _done } = turn;
            if let Some(before) = before {
                let _ = before.await;
            }
            let mut before = 0;
            loop {
                let id = match (&post.gif, post.files.first()) {
                    (Some(Gif::Here { media_id }), _) => Ok(Some(media_id.clone())),
                    (Some(Gif::Giphy { title, url, .. }), _) => self.copy(title, url).await.map(Some),
                    (None, Some(f)) => self.upload(f, before, &mut out).await.map(Some),
                    (None, None) => Ok(None),
                };
                let sent = match id {
                    Ok(id) => {
                        let nonce = (!post.nonce.is_empty()).then(|| format!("{}-{}", post.nonce, post.part));
                        let body =
                            json!({ "content": post.text, "replyTo": post.reply, "attachmentId": id, "nonce": nonce });
                        ask(self
                            .request(Method::POST, &format!("channels/{channel}/messages"))
                            .json(&body))
                        .await
                    }
                    Err(f) => Err(f),
                };
                match sent {
                    Ok(m) => drop(out.send(Step::Sent(m)).await),
                    Err(f) => return drop(out.send(Step::Returned(post, f)).await),
                }
                before += post.files.first().map_or(0, |f| f.size);
                post.went();
                if post.files.is_empty() {
                    return;
                }
            }
        })
    }

    pub async fn emojis(self) -> Answer<Vec<Emoji>> {
        #[derive(Deserialize)]
        struct Emojis {
            emojis: Vec<Emoji>,
        }
        ask::<Emojis>(self.request(Method::GET, "emojis"))
            .await
            .map(|a| a.emojis)
    }

    pub async fn make_emoji(self, name: String, picture: Vec<u8>) -> Answer<Emoji> {
        ask(self
            .request(Method::POST, "emojis")
            .query(&[("name", name)])
            .body(picture))
        .await
    }

    pub async fn remove_emoji(self, id: i64) -> Answer<()> {
        ask::<Value>(self.request(Method::DELETE, &format!("emojis/{id}")))
            .await
            .map(drop)
    }

    pub async fn set_face(self, picture: Option<Vec<u8>>) -> Answer<Option<i64>> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Set {
            avatar_at: Option<i64>,
        }
        let to = |how| self.request(how, "users/me/avatar");
        ask::<Set>(match picture {
            Some(p) => to(Method::PUT).body(p),
            None => to(Method::DELETE),
        })
        .await
        .map(|a| a.avatar_at)
    }

    pub async fn can_search(self) -> Answer<bool> {
        #[derive(Deserialize)]
        struct Setup {
            search: bool,
        }
        ask::<Setup>(self.request(Method::GET, "gifs/config"))
            .await
            .map(|s| s.search)
    }

    pub async fn gifs(self, words: String, from: Option<i64>) -> Answer<Gifs> {
        let (path, place) = if words.is_empty() {
            ("gifs/shared", "before")
        } else {
            ("gifs/search", "offset")
        };
        let mut r = self.request(Method::GET, path);
        if !words.is_empty() {
            r = r.query(&[("q", words)]);
        }
        if let Some(from) = from {
            r = r.query(&[(place, from)]);
        }
        ask(r).await
    }

    pub async fn edit(self, message: i64, text: String) -> Answer<()> {
        ask::<Value>(
            self.request(Method::PATCH, &format!("messages/{message}"))
                .json(&json!({ "content": text })),
        )
        .await
        .map(drop)
    }

    pub async fn delete(self, message: i64) -> Answer<()> {
        ask::<Value>(self.request(Method::DELETE, &format!("messages/{message}")))
            .await
            .map(drop)
    }

    pub async fn read(self, channel: i64, message: i64) -> Answer<()> {
        ask::<Value>(
            self.request(Method::POST, &format!("channels/{channel}/read"))
                .json(&json!({ "messageId": message })),
        )
        .await
        .map(drop)
    }

    pub async fn react(self, message: i64, emoji: String, on: bool) -> Answer<()> {
        ask::<Value>(
            self.request(Method::PUT, &format!("messages/{message}/reaction"))
                .json(&json!({ "emoji": emoji, "on": on })),
        )
        .await
        .map(drop)
    }

    pub async fn vote(self, message: i64, option: usize, on: bool) -> Answer<()> {
        ask::<Value>(
            self.request(Method::PUT, &format!("messages/{message}/vote"))
                .json(&json!({ "option": option, "on": on })),
        )
        .await
        .map(drop)
    }

    pub async fn direct(self, user: i64) -> Answer<Channel> {
        ask(self.request(Method::POST, "dms").json(&json!({ "userId": user }))).await
    }

    pub async fn pass(self, channel: i64) -> Answer<Pass> {
        ask(self
            .request(Method::POST, "voice/token")
            .json(&json!({ "channelId": channel })))
        .await
    }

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
                wait = if started.elapsed() > Duration::from_secs(30) {
                    1
                } else {
                    (wait * 2).min(30)
                };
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
        let limits = WebSocketConfig::default()
            .max_message_size(Some(NEWS_BYTES))
            .max_frame_size(Some(NEWS_BYTES));
        let Ok(Ok((mut socket, _))) = timeout(
            Duration::from_secs(15),
            tokio_tungstenite::connect_async_with_config(url, Some(limits), false),
        )
        .await
        else {
            return End::Dropped;
        };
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
    Closed,
}

pub struct Line(UnboundedSender<String>);

impl Line {
    pub fn voice(&self, channel: Option<i64>, muted: bool, sharing: bool) {
        let _ = self.0.unbounded_send(
            json!({ "type": "voice", "channelId": channel, "muted": muted, "sharing": sharing }).to_string(),
        );
    }
}

#[cfg(test)]
mod tests;
