//! Talking to the chat server: signing in, asking for things, and the live connection that brings news.
//! It knows nothing about the interface.

use crate::keep::Key;
use iced::futures::channel::mpsc::{Sender, UnboundedSender, unbounded};
use iced::futures::{SinkExt, Stream, StreamExt};
use reqwest::{Method, RequestBuilder, Url};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::time::{Instant, sleep, timeout};
use tokio_tungstenite::tungstenite::Message as Frame;

/// The biggest picture that is fetched to show in a channel.
pub const PICTURE_BYTES: u64 = 16 << 20;
/// How long the live connection may be silent. We ask for an answer more often than that.
const SILENCE: Duration = Duration::from_secs(45);
/// How long a file on its way may stand still.
const STALL: Duration = Duration::from_secs(60);
/// A file may take as long as it needs, as long as it moves.
const NO_HURRY: Duration = Duration::from_secs(30 * 24 * 60 * 60);
/// How often progress is reported.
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
    /// The session is over: only signing in again helps.
    pub signed_out: bool,
    pub why: String,
}

impl From<&str> for Fail {
    fn from(why: &str) -> Self {
        Fail { signed_out: false, why: why.into() }
    }
}
impl From<String> for Fail {
    fn from(why: String) -> Self {
        Fail { signed_out: false, why }
    }
}

pub type Answer<T> = Result<T, Fail>;

// What the server says. Anything it adds later is ignored.

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct User {
    pub id: i64,
    #[serde(default)]
    pub username: String,
    pub display_name: String,
    #[serde(default)]
    pub avatar_at: Option<i64>,
    #[serde(default)]
    pub online: bool,
    #[serde(default)]
    pub disabled: bool,
    #[serde(default)]
    pub role: String,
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
    /// Only admins write here.
    #[serde(default)]
    pub readonly: bool,
    /// The channel with the pinned messages, which only admins change.
    #[serde(default)]
    pub pins: bool,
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
    /// An emoji, or `gif:`, `stk:` or `emo:` and the id of a picture.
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

/// An emoji someone made. In a message it is written as `:name:`.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Emoji {
    pub id: i64,
    pub name: String,
    pub media_id: String,
    pub created_by: i64,
}

/// A GIF to choose: one that is on the server already, or one Giphy has.
#[derive(Clone, Debug, Deserialize)]
#[serde(untagged, rename_all_fields = "camelCase")]
pub enum Gif {
    Here { media_id: String },
    Giphy { title: String, preview_url: String, url: String },
}

impl Gif {
    /// Where its small picture is.
    pub fn preview(&self) -> String {
        match self {
            Gif::Here { media_id } => format!("media/{media_id}"),
            Gif::Giphy { preview_url, .. } => preview_url.clone(),
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
pub struct Gifs {
    pub gifs: Vec<Gif>,
    /// Where the next ones start.
    pub next: Option<i64>,
}

/// Only Giphy's own addresses are ever asked for a picture that is not on the server.
fn at_giphy(url: &str) -> bool {
    Url::parse(url).is_ok_and(|u| u.scheme() == "https" && u.port().is_none() && u.host_str().is_some_and(|h| h.ends_with(".giphy.com")))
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
    UserUpdate { user_id: i64, username: Option<String>, display_name: Option<String>, disabled: Option<bool>, role: Option<String> },
    Emoji { emoji: Emoji },
    EmojiDelete { id: i64 },
    Voice(Voice),
    /// Someone is in a call and wants us there.
    VoiceRing { channel_id: i64, from_id: i64, from_name: String },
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

/// A file someone chose to send.
#[derive(Clone, Debug, PartialEq)]
pub struct Attached {
    pub path: PathBuf,
    pub name: String,
    pub size: u64,
}

/// What someone wrote, before it is sent.
#[derive(Clone, Debug, Default)]
pub struct Post {
    pub text: String,
    pub reply: Option<i64>,
    pub files: Vec<Attached>,
    /// Goes instead of a file.
    pub gif: Option<Gif>,
}

/// How sending or saving is going.
#[derive(Clone, Debug)]
pub enum Step {
    /// This many bytes are done.
    Moved(u64),
    Sent(Msg),
    /// It did not work, and this part was not sent.
    Returned(Post, Fail),
    Saved(Answer<PathBuf>),
}

#[derive(Clone)]
pub struct Session {
    base: Arc<str>,
    token: Arc<str>,
    pub me: i64,
    /// What the community is called.
    pub title: String,
    /// Bigger files need an admin's approval. 0 means none do.
    pub approval: u64,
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
    std::process::Command::new(program).args(args).arg(url).spawn().map(drop)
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

#[derive(Deserialize)]
struct Health {
    #[serde(default)]
    name: String,
    #[serde(default, rename = "approvalBytes")]
    approval: u64,
}

/// Asked first, so that a wrong address never sees the password or the key.
async fn health(base: &str) -> Answer<Health> {
    ask(HTTP.get(format!("{base}/health"))).await.map_err(|f| if f.why.starts_with("Can't") { f } else { "There is no chat server at that address.".into() })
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
    let mut s = Session { base: key.server, token: key.token, me: 0, title: health.name, approval: health.approval };
    s.me = ask::<Me>(s.request(Method::GET, "auth/me")).await?.user.id;
    Ok(s)
}

/// Signs in, or makes an account first when there is an invite code.
pub async fn enter(server: String, user: String, pass: String, invite: Option<String>) -> Answer<Session> {
    #[derive(Deserialize)]
    struct Entered {
        token: String,
        user: Id,
    }
    let base = address(&server)?;
    let health = health(&base).await?;
    let (path, body) = match invite {
        Some(code) => ("register", json!({ "username": user.trim(), "password": pass, "inviteCode": code.trim() })),
        None => ("login", json!({ "username": user.trim(), "password": pass })),
    };
    let done: Entered = ask(HTTP.post(format!("{base}/api/auth/{path}")).json(&body)).await?;
    Ok(Session { base: base.into(), token: done.token.into(), me: done.user.id, title: health.name, approval: health.approval })
}

/// What the server says about a file it took.
#[derive(Deserialize)]
struct Stored {
    id: String,
}

impl Session {
    pub fn key(&self) -> Key {
        Key { server: self.base.clone(), token: self.token.clone() }
    }

    pub fn request(&self, method: Method, path: &str) -> RequestBuilder {
        HTTP.request(method, format!("{}/api/{path}", self.base)).bearer_auth(&self.token)
    }

    /// Asks for anything, for the dashboard.
    pub async fn act(&self, method: Method, path: &str, body: Value) -> Answer<Value> {
        let r = self.request(method, path);
        ask(if body.is_null() { r } else { r.json(&body) }).await
    }
    /// The address other people use too, when the server is on the internet.
    pub fn public(&self) -> Option<String> {
        self.base.strip_prefix("https://").map(str::to_owned)
    }
    /// The server is on another computer, and not behind a proxy.
    pub fn far(&self) -> bool {
        let here = |u: Url| u.host_str().is_some_and(|h| h == "localhost" || h.trim_matches(['[', ']']).parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback()));
        self.public().is_none() && !Url::parse(&self.base).is_ok_and(here)
    }
    /// Our address for the server after it moved to another port. `None` if we reach it some other way.
    pub fn at_port(&self, old: &str, new: &str) -> Option<String> {
        self.base.strip_prefix("http://")?.strip_suffix(old)?.strip_suffix(':').map(|host| format!("{host}:{new}"))
    }

    /// Lets a call ring for someone. We have to be in it.
    pub async fn ring(self, channel: i64, user: i64) -> Answer<()> {
        ask::<Value>(self.request(Method::POST, "voice/ring").json(&json!({ "channelId": channel, "userId": user }))).await.map(drop)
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
    /// Sends a message. The server takes one file with each, so more files become more messages.
    pub fn say(self, channel: i64, mut post: Post) -> impl Stream<Item = Step> + Send + 'static {
        iced::stream::channel(16, async move |mut out: Sender<Step>| {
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
                        let body = json!({ "content": post.text, "replyTo": post.reply, "attachmentId": id });
                        ask(self.request(Method::POST, &format!("channels/{channel}/messages")).json(&body)).await
                    }
                    Err(f) => Err(f),
                };
                match sent {
                    Ok(m) => drop(out.send(Step::Sent(m)).await),
                    Err(f) => return drop(out.send(Step::Returned(post, f)).await),
                }
                if !post.files.is_empty() {
                    before += post.files.remove(0).size;
                }
                if post.files.is_empty() {
                    return;
                }
                (post.text, post.reply) = (String::new(), None);
            }
        })
    }
    /// Puts a GIF from Giphy on the server, so that nobody else has to go to Giphy to see it.
    async fn copy(&self, title: &str, url: &str) -> Answer<String> {
        let gif = self.clone().picture(url.into()).await.ok_or("Can't get that GIF from Giphy.")?;
        let name = format!("{}.gif", if title.trim().is_empty() { "gif" } else { title.trim() });
        let r = self.request(Method::POST, "media").query(&[("name", name)]).timeout(STALL);
        ask::<Stored>(r.body(gif)).await.map(|s| s.id)
    }
    pub async fn emojis(self) -> Answer<Vec<Emoji>> {
        #[derive(Deserialize)]
        struct Emojis {
            emojis: Vec<Emoji>,
        }
        ask::<Emojis>(self.request(Method::GET, "emojis")).await.map(|a| a.emojis)
    }
    pub async fn make_emoji(self, name: String, picture: Vec<u8>) -> Answer<Emoji> {
        ask(self.request(Method::POST, "emojis").query(&[("name", name)]).body(picture)).await
    }
    pub async fn remove_emoji(self, id: i64) -> Answer<()> {
        ask::<Value>(self.request(Method::DELETE, &format!("emojis/{id}"))).await.map(drop)
    }
    /// Our own picture. `None` takes it away. Says when it was changed.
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
    /// Whether this server can search Giphy.
    pub async fn can_search(self) -> Answer<bool> {
        #[derive(Deserialize)]
        struct Setup {
            search: bool,
        }
        ask::<Setup>(self.request(Method::GET, "gifs/config")).await.map(|s| s.search)
    }
    /// What Giphy has for some words, or without words what was sent here before.
    pub async fn gifs(self, words: String, from: Option<i64>) -> Answer<Gifs> {
        let (path, place) = if words.is_empty() { ("gifs/shared", "before") } else { ("gifs/search", "offset") };
        let mut r = self.request(Method::GET, path);
        if !words.is_empty() {
            r = r.query(&[("q", words)]);
        }
        if let Some(from) = from {
            r = r.query(&[(place, from)]);
        }
        ask(r).await
    }
    /// Sends a file from the disk as it is read, and answers with its id on the server.
    async fn upload(&self, f: &Attached, before: u64, out: &mut Sender<Step>) -> Answer<String> {
        let unreadable = || Fail::from(format!("Can't read {}.", f.name));
        let file = tokio::fs::File::open(&f.path).await.map_err(|_| unreadable())?;
        let (tell, mut told) = tokio::sync::watch::channel((0, true));
        let parts = iced::futures::stream::unfold((file, tell, 0), async |(mut file, tell, mut n)| {
            let mut part = vec![0; 64 << 10];
            let part = match file.read(&mut part).await {
                Ok(0) => return None,
                Ok(k) => {
                    part.truncate(k);
                    n += k as u64;
                    Ok(part)
                }
                Err(e) => Err(e),
            };
            tell.send_replace((n, part.is_ok()));
            Some((part, (file, tell, n)))
        });
        let r = self.request(Method::POST, "media").query(&[("name", &f.name)]).timeout(NO_HURRY);
        let stored = ask::<Stored>(r.body(reqwest::Body::wrap_stream(parts)));
        tokio::pin!(stored);
        let (mut reading, mut reported) = (true, Instant::now());
        loop {
            tokio::select! {
                a = &mut stored => return match a {
                    Err(_) if !told.borrow().1 => Err(unreadable()),
                    a => a.map(|s| s.id),
                },
                more = told.changed(), if reading => {
                    reading = more.is_ok();
                    if reported.elapsed() > REPORT {
                        reported = Instant::now();
                        let n = told.borrow().0;
                        let _ = out.send(Step::Moved(before + n)).await;
                    }
                }
                _ = sleep(STALL) => return Err("The server stopped taking the file.".into()),
            }
        }
    }
    /// Saves a file from the server. Until all of it is there, it has another name.
    pub fn save(self, id: String, to: PathBuf) -> impl Stream<Item = Step> + Send + 'static {
        iced::stream::channel(16, async move |mut out: Sender<Step>| {
            let done = self.fetch(&id, &to, &mut out).await;
            let _ = out.send(Step::Saved(done.map(|()| to))).await;
        })
    }
    async fn fetch(&self, id: &str, to: &Path, out: &mut Sender<Step>) -> Answer<()> {
        const GONE: &str = "The server stopped sending the file.";
        let mut answer = timeout(STALL, self.request(Method::GET, &format!("media/{id}")).timeout(NO_HURRY).send()).await.map_err(|_| GONE)?.map_err(|_| "Can't reach the server.")?;
        match answer.status() {
            s if s.is_success() => {}
            s if s == 404 => return Err("That file is no longer on the server.".into()),
            s => return Err(Fail { signed_out: s == 401, why: format!("The server answered \"{s}\".") }),
        }
        let full = |_| Fail::from("Can't write the file there. The disk may be full.");
        let (part, mut file) = Part::beside(to).await.map_err(full)?;
        let (mut n, mut reported) = (0, Instant::now());
        while let Some(bytes) = timeout(STALL, answer.chunk()).await.map_err(|_| GONE)?.map_err(|_| GONE)? {
            file.write_all(&bytes).await.map_err(full)?;
            n += bytes.len() as u64;
            if reported.elapsed() > REPORT {
                reported = Instant::now();
                let _ = out.send(Step::Moved(n)).await;
            }
        }
        file.sync_all().await.map_err(full)?;
        drop(file);
        from_elsewhere(&part.0);
        tokio::fs::rename(&part.0, to).await.map_err(full)
    }
    pub async fn edit(self, message: i64, text: String) -> Answer<()> {
        ask::<Value>(self.request(Method::PATCH, &format!("messages/{message}")).json(&json!({ "content": text }))).await.map(drop)
    }
    pub async fn delete(self, message: i64) -> Answer<()> {
        ask::<Value>(self.request(Method::DELETE, &format!("messages/{message}"))).await.map(drop)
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
        // Our session is only for our server
        let r = if at_giphy(&path) { HTTP.get(&path) } else { self.request(Method::GET, &path) };
        let mut answer = r.send().await.ok()?.error_for_status().ok()?;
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

/// A file that is not complete yet. It is removed if it never gets its real name.
struct Part(PathBuf);

impl Part {
    async fn beside(to: &Path) -> std::io::Result<(Self, tokio::fs::File)> {
        let mut n = 0;
        loop {
            let mut name = to.file_name().unwrap_or_default().to_owned();
            name.push(format!(".{n}.part"));
            let path = to.with_file_name(name);
            // Never writes over a file that was already there
            match tokio::fs::File::create_new(&path).await {
                Ok(file) => return Ok((Self(path), file)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && n < 100 => n += 1,
                Err(e) => return Err(e),
            }
        }
    }
}

impl Drop for Part {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Marks a file as coming from someone else, as browsers do, so that Windows asks before running it.
fn from_elsewhere(path: &Path) {
    if cfg!(windows) {
        let mut mark = path.as_os_str().to_owned();
        mark.push(":Zone.Identifier");
        let _ = std::fs::write(mark, "[ZoneTransfer]\r\nZoneId=3\r\n");
    }
}

/// Looks at files someone wants to send. The second part is what is wrong with the ones left out.
pub async fn look(paths: Vec<PathBuf>) -> (Vec<Attached>, Option<String>) {
    let (mut good, mut bad) = (vec![], None);
    for path in paths {
        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        match tokio::fs::metadata(&path).await {
            Ok(m) if m.is_dir() => bad = Some(format!("{name} is a folder. Only files can be sent.")),
            Ok(m) if m.len() == 0 => bad = Some(format!("{name} is empty.")),
            Ok(m) => good.push(Attached { path, name, size: m.len() }),
            Err(_) => bad = Some(format!("Can't read {name}.")),
        }
    }
    (good, bad)
}

/// A name to suggest for a file from the server. It never leads to another folder.
pub fn safe_name(name: &str) -> String {
    let last = name.rsplit(['/', '\\']).next().unwrap_or_default();
    let name: String = last.chars().filter(|c| !c.is_control() && !r#"<>:"|?*"#.contains(*c)).take(120).collect();
    match name.trim_matches(['.', ' ']) {
        "" => "file".into(),
        name => name.into(),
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
    fn pictures_from_elsewhere_are_only_giphys() {
        for good in ["https://media3.giphy.com/a/200.gif", "https://i.giphy.com/x.gif"] {
            assert!(at_giphy(good), "{good}");
        }
        for bad in ["http://i.giphy.com/x", "https://giphy.com.evil.example/x", "https://evilgiphy.com/x", "https://i.giphy.com:8443/x", "https://127.0.0.1/x", "media/abc", ""] {
            assert!(!at_giphy(bad), "{bad}");
        }
        let read = |s| serde_json::from_str::<Gifs>(s).unwrap();
        let all = read(r#"{"gifs":[{"mediaId":"ab","size":1,"by":"ann","at":5,"favorite":false}],"next":5}"#);
        assert!(matches!(&all.gifs[0], Gif::Here { media_id } if media_id == "ab"));
        let all = read(r#"{"gifs":[{"id":"x","title":"cat","previewUrl":"https://i.giphy.com/s","url":"https://i.giphy.com/l"}],"next":null}"#);
        assert_eq!(all.gifs[0].preview(), "https://i.giphy.com/s");
    }

    #[test]
    fn suggested_names_stay_in_the_folder() {
        for (name, safe) in [("a b.txt", "a b.txt"), ("../../x.exe", "x.exe"), ("c:\\win\\y", "y"), ("..", "file"), ("n.txt:hidden", "n.txthidden"), ("日本.png", "日本.png")] {
            assert_eq!(safe_name(name), safe);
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
