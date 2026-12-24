use super::*;
use iced::futures::channel::oneshot;

pub struct Ring {
    pub channel: i64,
    pub from: i64,
    pub name: String,
    pub until: Instant,
}

#[derive(Default)]
pub struct Gate {
    pub server: String,
    pub user: String,
    pub pass: String,
    pub invite: String,
    pub new: bool,
    pub busy: bool,
    pub why: Option<String>,
    /// The server and the name we are signing in with. What is typed meanwhile does not change that.
    pub sent: (String, String),
    /// From the last time. It is used while no password is typed.
    pub key: Option<Key>,
}

impl Gate {
    pub fn old_key(&self) -> Option<&Key> {
        self.key.as_ref().filter(|_| self.pass.is_empty() && !self.new)
    }
}

pub struct Home {
    pub s: Session,
    pub line: Line,
    pub connected: bool,
    /// A new version of this program.
    pub renewal: Option<Renewal>,
    pub users: Vec<User>,
    pub channels: Vec<Channel>,
    pub groups: Vec<Group>,
    pub called: HashSet<i64>,
    pub voice: HashMap<i64, i64>,
    pub logs: HashMap<i64, Log>,
    pub now: Option<i64>,
    pub drafts: HashMap<i64, Draft>,
    pub blank: text_editor::Content,
    /// The message being changed. Drafts wait until that is over.
    pub editing: Option<Editing>,
    pub suggest: Suggest,
    pub asking: Option<(i64, Asking)>,
    pub moves: BTreeMap<u32, Move>,
    pub moved: u32,
    /// By channel, what the next message there has to wait for.
    pub turns: HashMap<i64, oneshot::Receiver<()>>,
    /// Pictures by their address on the server. `None` while one is on its way, or could not be had.
    pub pictures: HashMap<String, Option<Picture>>,
    pub emojis: Vec<Emoji>,
    pub panel: Option<Panel>,
    pub own: Option<Own>,
    pub search: Search,
    pub desk: desk::Desk,
}

#[derive(Default)]
pub struct Suggest {
    pub at: usize,
    pub closed: bool,
}

#[derive(Default)]
pub struct Own {
    pub new: Option<(Vec<u8>, Picture)>,
    pub busy: bool,
}

pub enum Panel {
    Emoji,
    Removing,
    Naming {
        picture: Vec<u8>,
        shown: Picture,
        name: String,
        busy: bool,
    },
    Gifs,
}

#[derive(Default)]
pub struct Search {
    pub can: Option<bool>,
    pub words: String,
    /// Counts changes, so that late answers are ignored.
    pub turn: u32,
    pub found: Vec<Gif>,
    pub next: Option<i64>,
    pub loading: bool,
}

#[derive(Default)]
pub struct Draft {
    pub text: text_editor::Content,
    pub reply: Option<i64>,
    pub files: Vec<Attached>,
    /// Could not be sent, but maybe the server has it and only its answer got lost.
    pub again: Option<Post>,
}

impl Draft {
    /// What is written, to be sent. The same thing again has the same number, so that it is not there twice.
    pub fn post(self) -> Post {
        let text = written(&self.text);
        let same = |old: &Post| old.text == text && old.reply == self.reply && old.files.first() == self.files.first();
        let (nonce, part) = match self.again.filter(same) {
            Some(old) => (old.nonce, old.part),
            None => (format!("{:016x}", rand::random::<u64>()), 0),
        };
        Post {
            text,
            reply: self.reply,
            files: self.files,
            gif: None,
            nonce,
            part,
        }
    }
}

pub struct Editing {
    pub channel: i64,
    pub id: i64,
    pub text: text_editor::Content,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Asking {
    React,
    Delete,
}

pub struct Move {
    pub label: String,
    pub done: u64,
    pub size: u64,
    /// What is still to be sent, and to which channel.
    pub post: Option<(i64, Post)>,
    pub _stop: task::Handle,
}

#[derive(Default)]
pub struct Log {
    pub msgs: BTreeMap<i64, Msg>,
    pub more: bool,
    pub fresh: bool,
    pub loading: bool,
    pub failed: bool,
    /// The newest one when the newest page was asked for. What the page leaves out up to there is gone.
    pub asked: i64,
    /// Deleted while a page was on its way that may still have them.
    pub gone: Vec<i64>,
    /// Older ones were asked for, and are being looked at.
    pub back: bool,
}

/// How many messages of a channel stay when it is left. Every one costs time whenever anything changes.
pub const KEPT: usize = 200;

impl Log {
    pub fn trim(&mut self) {
        while self.msgs.len() > KEPT {
            self.msgs.pop_first();
            self.more = true;
        }
    }
}

pub struct Call {
    pub channel: i64,
    pub line: Option<voice::Call>,
    pub status: &'static str,
    pub people: Vec<Person>,
    pub showing: Option<Person>,
    pub sharing: bool,
    /// Who it rings for, and until when. `None` until the server knows that we are in it.
    pub ringing: Option<(i64, Option<Instant>)>,
    /// It rang and nobody came.
    pub unanswered: bool,
    pub picking: Option<Vec<(String, Pick)>>,
}

impl Home {
    pub fn channel(&self, id: i64) -> Option<&Channel> {
        self.channels.iter().find(|c| c.id == id)
    }

    pub fn user(&self, id: i64) -> Option<&User> {
        self.users.iter().find(|u| u.id == id)
    }

    pub fn name<'a>(&'a self, c: &'a Channel) -> &'a str {
        c.peer_id
            .filter(|_| c.dm)
            .and_then(|id| self.user(id))
            .map_or(&c.name, |u| &u.display_name)
    }

    /// Where the pictures on screen are, the most wanted first.
    pub fn needed(&self) -> Vec<String> {
        let mut need = vec![];
        if let Some(Panel::Gifs) = self.panel {
            need.extend(self.search.found.iter().map(Gif::preview));
        }
        need.extend(self.emojis.iter().map(|e| format!("media/{}", e.media_id)));
        need.extend(self.users.iter().filter_map(face_path));
        if let Some(log) = self.now.and_then(|id| self.logs.get(&id)) {
            for m in log.msgs.values().rev() {
                need.extend(face_path(&m.author));
                need.extend(shown_picture(m));
                need.extend(m.reactions.iter().filter_map(|r| reaction_picture(&r.emoji)));
            }
        }
        let mut seen = HashSet::new();
        need.retain(|path| seen.insert(path.clone()));
        need
    }

    /// Takes note of a new emoji. It can be heard of twice: as an answer and as news.
    pub fn know(&mut self, e: Emoji) {
        self.emojis.retain(|old| old.id != e.id);
        let i = self.emojis.partition_point(|old| old.name < e.name);
        self.emojis.insert(i, e);
    }

    pub fn by_admin(&self, m: &Msg) -> bool {
        self.user(m.author.id).is_some_and(|u| u.role == "admin")
    }

    pub fn calls_me(&self, m: &Msg) -> bool {
        self.user(self.s.me)
            .is_some_and(|me| mention::calls(&m.content, me, self.by_admin(m)))
    }

    /// What is being typed after an @, and who that could be. `None` in the list is everyone.
    pub fn suggested(&self) -> Option<(String, Vec<(&str, Option<&User>)>)> {
        let c = self.channel(self.now?)?;
        let text = match &self.editing {
            Some(e) if e.channel == c.id => &e.text,
            _ => &self.drafts.get(&c.id)?.text,
        };
        let cursor = text.cursor();
        if self.suggest.closed || cursor.selection.is_some() {
            return None;
        }
        let line = text.line(cursor.position.line)?;
        let typed = mention::begun(&line.text, cursor.position.column)?.to_owned();
        let there = |u: &&User| {
            !u.disabled && u.id != self.s.me && !u.username.is_empty() && (!c.dm || c.peer_id == Some(u.id))
        };
        let mut all: Vec<_> = self
            .users
            .iter()
            .filter(there)
            .filter_map(|u| Some((mention::fits(u, &typed)?, !u.online, u)))
            .collect();
        all.sort_by_key(|(fit, away, _)| (*fit, *away));
        let mut all: Vec<_> = all
            .into_iter()
            .take(6)
            .map(|(.., u)| (u.username.as_str(), Some(u)))
            .collect();
        if !c.dm && self.admin() && mention::EVERYONE.starts_with(&typed.to_lowercase()) {
            all.push((mention::EVERYONE, None));
        }
        (!all.is_empty()).then_some((typed, all))
    }

    pub fn may_remove(&self, e: &Emoji) -> bool {
        e.created_by == self.s.me || self.admin()
    }

    pub fn admin(&self) -> bool {
        self.user(self.s.me).is_some_and(|u| u.role == "admin")
    }

    pub fn may_write(&self, c: &Channel) -> bool {
        !c.readonly || self.admin()
    }

    /// Puts back what could not be sent, before anything written since.
    pub fn give_back(&mut self, channel: i64, post: Post) {
        let d = self.drafts.entry(channel).or_default();
        d.again = Some(post.clone());
        let since = d.text.text();
        let text = if d.text.is_empty() {
            post.text
        } else {
            format!("{}\n{since}", post.text).trim_start().to_owned()
        };
        d.text = text_editor::Content::with_text(&text);
        d.text
            .perform(text_editor::Action::Move(text_editor::Motion::DocumentEnd));
        d.reply = d.reply.or(post.reply);
        d.files.splice(0..0, post.files);
    }

    pub fn msg(&mut self, channel: i64, id: i64) -> Option<&mut Msg> {
        self.logs.get_mut(&channel)?.msgs.get_mut(&id)
    }

    /// Adds a message to a channel we have messages of. The others are fetched when they are opened.
    pub fn put(&mut self, m: Msg) {
        if let Some(log) = self.logs.get_mut(&m.channel_id) {
            log.msgs.entry(m.id).or_insert(m);
            if !log.back && log.msgs.len() >= 2 * KEPT {
                log.trim();
            }
        }
    }
}
