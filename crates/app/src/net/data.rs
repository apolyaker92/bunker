//! What the server says. Anything it adds later is ignored.

use super::*;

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
    #[serde(default)]
    pub readonly: bool,
    #[serde(default)]
    pub pins: bool,
    #[serde(default)]
    pub peer_id: Option<i64>,
    #[serde(default)]
    pub unread: u32,
}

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

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Emoji {
    pub id: i64,
    pub name: String,
    pub media_id: String,
    pub created_by: i64,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(untagged, rename_all_fields = "camelCase")]
pub enum Gif {
    Here {
        media_id: String,
    },
    Giphy {
        title: String,
        preview_url: String,
        url: String,
    },
}

impl Gif {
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
    pub next: Option<i64>,
}

/// Only Giphy's own addresses are ever asked for a picture that is not on the server.
pub fn at_giphy(url: &str) -> bool {
    Url::parse(url).is_ok_and(|u| {
        u.scheme() == "https" && u.port().is_none() && u.host_str().is_some_and(|h| h.ends_with(".giphy.com"))
    })
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Voice {
    pub user_id: i64,
    pub channel_id: Option<i64>,
}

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

#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", rename_all_fields = "camelCase")]
pub enum Live {
    /// Connected, at first or again. Things may have been missed in between.
    Ready {
        online: Vec<i64>,
        voice: Vec<Voice>,
    },
    Message {
        message: Msg,
    },
    MessageEdit {
        channel_id: i64,
        id: i64,
        content: String,
        edited_at: i64,
    },
    MessageDelete {
        channel_id: i64,
        id: i64,
    },
    Reaction {
        channel_id: i64,
        message_id: i64,
        user_id: i64,
        emoji: String,
        on: bool,
    },
    /// We read this far, here or in another window.
    Read {
        channel_id: i64,
        message_id: i64,
    },
    Poll {
        channel_id: i64,
        id: i64,
        poll: Poll,
    },
    Purge {},
    Presence {
        user_id: i64,
        online: bool,
    },
    Profile {
        user_id: i64,
        avatar_at: Option<i64>,
    },
    UserUpdate {
        user_id: i64,
        username: Option<String>,
        display_name: Option<String>,
        disabled: Option<bool>,
        role: Option<String>,
    },
    Emoji {
        emoji: Emoji,
    },
    EmojiDelete {
        id: i64,
    },
    Voice(Voice),
    /// Someone is in a call and wants us there.
    VoiceRing {
        channel_id: i64,
        from_id: i64,
        from_name: String,
    },
    VoiceAdmin {
        action: String,
        user_id: i64,
    },
    Channel {},
    ChannelUpdate {},
    ChannelsChanged {},
    ChannelDelete {
        id: i64,
    },
    Error {
        message: String,
    },
    #[serde(skip)]
    Offline,
    #[serde(skip)]
    SignedOut,
    #[serde(other)]
    Other,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Attached {
    pub path: PathBuf,
    pub name: String,
    pub size: u64,
}

#[derive(Clone, Debug, Default)]
pub struct Post {
    pub text: String,
    pub reply: Option<i64>,
    pub files: Vec<Attached>,
    /// Goes instead of a file.
    pub gif: Option<Gif>,
    /// With `part`, how the server recognizes a message that it already has.
    pub nonce: String,
    /// How many messages of this post are there already.
    pub part: usize,
}

impl Post {
    /// The first of its messages is there. The server takes one file with each.
    pub fn went(&mut self) {
        if !self.files.is_empty() {
            self.files.remove(0);
        }
        (self.text, self.reply, self.gif) = (String::new(), None, None);
        self.part += 1;
    }

    pub fn over(&self) -> bool {
        self.text.is_empty() && self.reply.is_none() && self.files.is_empty()
    }
}

/// Short messages go one after the other, or they could arrive in another order.
#[derive(Default)]
pub struct Turn {
    pub before: Option<oneshot::Receiver<()>>,
    /// Dropped when this one is done, however it ended.
    pub _done: Option<oneshot::Sender<()>>,
}

#[derive(Clone, Debug)]
pub enum Step {
    Moved(u64),
    Sent(Msg),
    Returned(Post, Fail),
    Saved(Answer<PathBuf>),
}
