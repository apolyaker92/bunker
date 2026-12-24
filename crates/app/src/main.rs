//! The desktop client.
//!
//! `bunker`                             opens the window
//! `bunker --server <address> --user <name>`   fills in the sign-in screen
//! `bunker --shot <view> <png>`         saves a picture of a view (signin, register, chat, dark, desk, call, share)
//! `bunker --guest <seconds> [share]`   joins the first voice channel without a window, sending a tone;
//!                                      `share` adds moving test frames
//!
//! `--silent` sends a tone instead of the microphone and plays nothing. `--shot` and `--guest` always do that.
//! With `CHAT_PASSWORD` in the environment, the sign-in is done by itself. That is for tests.

mod art;
mod glyphs;
mod denoise;
mod desk;
mod keep;
mod mention;
mod net;
mod options;
mod moving;
mod prefs;
mod sound;
mod video;
mod voice;

use art::{Art, BLACK, BONE, CutButton, MONO, ORANGE, STONE, TEXT, VIOLET, WIDE};
use chrono::{DateTime, Local, NaiveDate};
use iced::widget::text::Shaping;
use iced::widget::{Column, Row, Shader, Stack, button, canvas, column, container, hover, image, operation, row, scrollable, space, stack, text, text_editor, text_input, tooltip};
use iced::{Center, Color, Element, Fill, Font, Subscription, Task, Theme, event, keyboard, task, window};
use moving::Moving;
use net::{Answer, Attached, Channel, Emoji, Fail, Gif, Gifs, Group, Line, Live, Msg, Page, Pass, Post, Session, Step, User};
use keep::{Keep, Key};
use options::Set;
use prefs::{Hear, Prefs};
use sound::Cue;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use video::{Feed, Screen};
use voice::{Audio, Command, Event, Person, Pick};

#[derive(Clone, Copy, PartialEq, Debug)]
enum View {
    Chat,
    Call,
    /// The dashboard, for admins.
    Desk,
    /// What is chosen for this computer.
    Options,
}

struct App {
    gate: Gate,
    home: Option<Home>,
    /// Counts sign-ins, so that late answers for someone who signed out are ignored.
    visit: u32,
    view: View,
    dark: bool,
    people: bool,
    note: Option<String>,
    call: Option<Call>,
    /// Counts calls, so that late news from a call we left is ignored.
    calls: u32,
    muted: bool,
    audio: Audio,
    prefs: Prefs,
    keep: Keep,
    /// The microphones and speakers to choose from.
    devices: [Vec<(String, String)>; 2],
    /// Someone is calling us.
    ring: Option<Ring>,
    /// Whose calls we did not want, and since when.
    not_now: HashMap<i64, Instant>,
    feed: Arc<Feed>,
    started: Instant,
    /// The window is the one in use. Pictures only move then.
    focused: bool,
    /// `--shot`: the view and the file.
    shot: Option<(String, String)>,
    /// The sounds that would have been heard.
    #[cfg(test)]
    cues: Vec<Cue>,
}

/// A call that rings here.
struct Ring {
    channel: i64,
    from: i64,
    name: String,
    until: Instant,
}
/// How long a call rings.
const RINGS: Duration = Duration::from_secs(30);
/// How long someone who heard "Not now" does not ring here.
const QUIET: Duration = Duration::from_secs(60);

/// The sign-in screen.
#[derive(Default)]
struct Gate {
    server: String,
    user: String,
    pass: String,
    invite: String,
    /// Making an account instead of using one.
    new: bool,
    busy: bool,
    why: Option<String>,
    /// From the last time. It is used while no password is typed.
    key: Option<Key>,
}

/// Everything known while signed in.
struct Home {
    s: Session,
    line: Line,
    connected: bool,
    users: Vec<User>,
    channels: Vec<Channel>,
    groups: Vec<Group>,
    /// Channels with an unread message that calls on us by name.
    called: HashSet<i64>,
    /// Which voice channel each person is in.
    voice: HashMap<i64, i64>,
    logs: HashMap<i64, Log>,
    /// The open channel.
    now: Option<i64>,
    drafts: HashMap<i64, Draft>,
    /// Shown where nothing has been written yet.
    blank: text_editor::Content,
    /// The message being changed. Drafts wait until that is over.
    editing: Option<Editing>,
    suggest: Suggest,
    /// What is open under a message.
    asking: Option<(i64, Asking)>,
    /// Files on their way, by a number that is never used twice.
    moves: BTreeMap<u32, Move>,
    moved: u32,
    /// Pictures by their address on the server. `None` while one is on its way, or could not be had.
    pictures: HashMap<String, Option<Picture>>,
    emojis: Vec<Emoji>,
    panel: Option<Panel>,
    /// The box above our own name, for changing our picture.
    own: Option<Own>,
    search: Search,
    desk: desk::Desk,
}

/// The names offered after an @.
#[derive(Default)]
struct Suggest {
    /// Which one is marked.
    at: usize,
    /// They were not wanted for this word.
    closed: bool,
}

#[derive(Default)]
struct Own {
    /// The chosen picture, as it will be sent and as it is shown.
    new: Option<(Vec<u8>, Picture)>,
    busy: bool,
}

/// What is open above the place to write.
enum Panel {
    Emoji,
    /// Choosing which emoji to take away.
    Removing,
    /// Naming a new emoji.
    Naming { picture: Vec<u8>, shown: Picture, name: String, busy: bool },
    Gifs,
}

/// Looking for a GIF.
#[derive(Default)]
struct Search {
    /// This server can search Giphy. Unknown until it is asked.
    can: Option<bool>,
    words: String,
    /// Counts changes, so that late answers are ignored.
    turn: u32,
    found: Vec<Gif>,
    next: Option<i64>,
    loading: bool,
}

/// What is being written in a channel.
#[derive(Default)]
struct Draft {
    text: text_editor::Content,
    reply: Option<i64>,
    files: Vec<Attached>,
}

struct Editing {
    channel: i64,
    id: i64,
    text: text_editor::Content,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Asking {
    /// Which emoji?
    React,
    /// Really delete it?
    Delete,
}

/// A file being sent or saved.
struct Move {
    label: String,
    done: u64,
    size: u64,
    /// Dropping it stops the work.
    _stop: task::Handle,
}

/// What we have of one channel's messages.
#[derive(Default)]
struct Log {
    msgs: BTreeMap<i64, Msg>,
    /// There are older ones on the server.
    more: bool,
    /// Nothing was missed since it was loaded.
    fresh: bool,
    loading: bool,
    /// Older ones were asked for, and are being looked at.
    back: bool,
}

/// How many messages of a channel stay when it is left. Every one costs time whenever anything changes.
const KEPT: usize = 200;

impl Log {
    /// Lets go of the oldest. They can be fetched again.
    fn trim(&mut self) {
        while self.msgs.len() > KEPT {
            self.msgs.pop_first();
            self.more = true;
        }
    }
}

#[derive(Clone, Debug)]
struct Picture {
    /// What it shows and until when, in milliseconds from its start. A still one has one frame.
    frames: Vec<(image::Handle, u32)>,
    w: f32,
    h: f32,
}

impl Picture {
    fn moves(&self) -> bool {
        self.frames.len() > 1
    }
    fn still(&self) -> image::Handle {
        self.frames[0].0.clone()
    }
    /// What it shows this long after the app started, and for how much longer.
    fn frame(&self, t: Duration) -> (image::Handle, Duration) {
        let all = self.frames.last().map_or(1, |f| f.1.max(1));
        let t = (t.as_millis() % u128::from(all)) as u32;
        let (shown, until) = self.frames.iter().find(|f| t < f.1).unwrap_or(&self.frames[0]);
        (shown.clone(), Duration::from_millis(until.saturating_sub(t).into()))
    }
    fn bytes(&self) -> usize {
        self.frames.len() * (self.w * self.h) as usize * 4
    }
}

struct Call {
    channel: i64,
    /// `None` until the server has given us a pass.
    line: Option<voice::Call>,
    status: &'static str,
    people: Vec<Person>,
    showing: Option<Person>,
    sharing: bool,
    /// Who it rings for, and until when. `None` until the server knows that we are in it.
    ringing: Option<(i64, Option<Instant>)>,
    /// It rang and nobody came.
    unanswered: bool,
    /// What could be shared, while choosing.
    picking: Option<Vec<(String, Pick)>>,
}

#[derive(Clone, Debug)]
enum Message {
    // Signing in
    Server(String),
    User(String),
    Pass(String),
    Invite(String),
    NewHere,
    Enter,
    /// The key from the last time.
    Kept(Option<Key>),
    Entered(Answer<Session>),
    SignOut,
    /// An answer or news for one sign-in.
    For(u32, Box<Message>),
    Live(Live),
    Users(Answer<Vec<User>>),
    Channels(Answer<(Vec<Channel>, Vec<Group>)>),
    History(i64, Option<i64>, Answer<Page>),
    /// How sending to a channel, or saving, is going.
    Step(i64, u32, Step),
    Done(Answer<()>),
    Picture(String, Option<Picture>),
    // Chat
    Open(i64),
    Older,
    Write(text_editor::Action),
    Send,
    Reply(i64),
    Edit(i64),
    /// Changes the last message we sent here.
    EditLast,
    Edited(i64, Answer<()>),
    /// Closes the edit, or else the reply.
    Never,
    Ask(Option<(i64, Asking)>),
    Delete(i64),
    // Files
    Browse,
    Attach(i64, Vec<PathBuf>),
    Dropped(PathBuf),
    Looked(i64, (Vec<Attached>, Option<String>)),
    Detach(usize),
    SaveAs(net::File),
    Save(net::File, Option<PathBuf>),
    Stop(u32),
    // Emoji and GIFs
    Emojis(Answer<Vec<Emoji>>),
    ShowEmoji,
    ShowGifs,
    ClosePanel,
    Insert(String),
    AddEmoji,
    NewEmoji(Option<PathBuf>),
    Named(Result<(Vec<u8>, Picture, String), String>),
    EmojiName(String),
    MakeEmoji,
    MadeEmoji(Answer<Emoji>),
    Removing,
    RemoveEmoji(i64),
    // Our own picture
    Own,
    ChooseFace,
    NewFace(Option<PathBuf>),
    ChosenFace(Result<(Vec<u8>, Picture), String>),
    /// Saves the chosen picture, or takes away the one we have.
    SetFace(bool),
    FaceSet(Answer<Option<i64>>),
    CanSearch(Answer<bool>),
    GifWords(String),
    FindGifs(u32),
    MoreGifs,
    FoundGifs(u32, bool, Answer<Gifs>),
    SendGif(Gif),
    Focused(bool),
    React(i64, String, bool),
    Vote(i64, usize, bool),
    Direct(i64),
    Directed(Answer<Channel>),
    // Calls
    Join(i64),
    /// Joins the call in a direct message and lets it ring for the other person.
    Call(i64),
    Rung(Answer<()>),
    /// It is time to ring again, or to stop.
    Ringing,
    Answer(bool),
    Passed(u32, Answer<Pass>),
    Voice(u32, Event),
    Leave,
    Mute,
    /// Turns the noise filter on or off.
    Noise,
    Share,
    Sources(Vec<(String, Pick)>),
    Pick(Option<Pick>),
    // The window
    BackToChat,
    Options,
    Set(Set),
    /// Puts a name from the suggestions into the message.
    Name(usize),
    /// Marks the next or the one before.
    NextName(bool),
    NoNames,
    Dark,
    People,
    Desk(desk::Act),
    CloseNote,
    Tab(bool),
    Frame,
    Capture,
    Captured(window::Screenshot),
}

const LOG: &str = "log";
/// The height of the two bars at the bottom, so that what is above them lines up.
const BOTTOM: f32 = 72.;
/// Where messages are written.
const WRITE: &str = "write";
/// How many files go at a time. The server takes ten messages in ten seconds.
const FILES: usize = 10;
/// Pictures together take no more memory than about this. Past it, new GIFs stand still.
const MEMORY: usize = 384 << 20;
const EMOJI: [&str; 24] = [
    "👍", "👎", "❤️", "😂", "😮", "😢", "😡", "🎉", "🔥", "👀", "🙏", "👏", "💯", "✅", "❌", "🤔", "😎", "😭", "💀", "🫡", "🤝", "🚀", "👋", "✨",
];

impl App {
    fn new() -> (Self, Task<Message>) {
        let (mut app, task) = Self::start(std::env::args().skip(1).collect(), std::env::var("CHAT_PASSWORD").ok());
        // Trying things out leaves no traces
        if app.audio == Audio::Silent {
            return (app, task);
        }
        app.cue(Cue::Startup);
        let again = app.remember(Prefs::load(Prefs::usual()), Keep::System("Bunker"));
        (app, Task::batch([task, again]))
    }

    /// Picks up where we were the last time, unless we were started for something else.
    fn remember(&mut self, prefs: Prefs, keep: Keep) -> Task<Message> {
        (self.prefs, self.keep) = (prefs, keep);
        sound::choose(self.prefs.mic.clone(), self.prefs.speakers.clone());
        let g = &mut self.gate;
        if g.busy || !g.user.is_empty() {
            return Task::none();
        }
        if g.server.is_empty() {
            g.server = self.prefs.server.clone();
        }
        if net::address(&g.server) != net::address(&self.prefs.server) {
            return Task::none();
        }
        g.user = self.prefs.user.clone();
        g.busy = true;
        Task::perform(self.keep.clone().get(), Message::Kept)
    }

    fn start(mut args: Vec<String>, pass: Option<String>) -> (Self, Task<Message>) {
        // Takes `--flag value` out of the list
        let mut take = |flag: &str| {
            let i = args.iter().position(|a| a == flag).filter(|i| i + 1 < args.len())?;
            args.remove(i);
            Some(args.remove(i))
        };
        let gate = Gate { server: take("--server").unwrap_or_default(), user: take("--user").unwrap_or_default(), pass: pass.unwrap_or_default(), ..Default::default() };
        let silent = args.iter().any(|a| a == "--silent");
        let shot = match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
            ["--shot", view, path] => Some((view.to_string(), path.to_string())),
            _ => None,
        };
        let mut app = App {
            gate,
            home: None,
            visit: 0,
            view: View::Chat,
            dark: false,
            people: false,
            note: None,
            call: None,
            calls: 0,
            muted: false,
            audio: if silent || shot.is_some() { Audio::Silent } else { Audio::Devices },
            prefs: Prefs::default(),
            keep: Keep::Nowhere,
            devices: Default::default(),
            ring: None,
            not_now: HashMap::new(),
            feed: Arc::default(),
            started: Instant::now(),
            focused: true,
            shot,
            #[cfg(test)]
            cues: vec![],
        };
        let task = match app.shot.as_ref().map(|s| s.0.as_str()) {
            Some(view @ ("signin" | "register")) => {
                app.gate.new = view == "register";
                app.gate.pass.clear();
                capture(1500)
            }
            _ if !app.gate.pass.is_empty() => app.update(Message::Enter),
            _ => Task::none(),
        };
        (app, task)
    }

    fn cue(&mut self, c: Cue) {
        #[cfg(test)]
        self.cues.push(c);
        if self.audio == Audio::Devices {
            c.play(self.prefs.sounds);
        }
    }

    fn title(&self) -> String {
        self.home.as_ref().map_or("Sign in".into(), |h| h.s.title.clone())
    }

    /// Asks the server for something and hands the answer to `update`, unless we have signed out by then.
    fn ask<T: Send + 'static>(&self, what: impl Future<Output = T> + Send + 'static, answer: impl Fn(T) -> Message + Send + 'static) -> Task<Message> {
        let visit = self.visit;
        Task::perform(what, move |a| Message::For(visit, Box::new(answer(a))))
    }

    /// Lets files or a message go their way. With a label, it is shown and can be stopped.
    fn follow(&mut self, channel: i64, label: Option<String>, size: u64, steps: impl iced::futures::Stream<Item = Step> + Send + 'static) -> Task<Message> {
        let visit = self.visit;
        let Some(h) = &mut self.home else { return Task::none() };
        h.moved += 1;
        let key = h.moved;
        let work = Task::run(steps, move |s| Message::For(visit, Box::new(Message::Step(channel, key, s))));
        let Some(label) = label else { return work };
        let (work, stop) = work.abortable();
        h.moves.insert(key, Move { label, done: 0, size, _stop: stop.abort_on_drop() });
        work.chain(Task::done(Message::For(visit, Box::new(Message::Stop(key)))))
    }

    /// Hangs up and tells everyone.
    fn leave(&mut self) {
        // Dropping the call hangs up
        if self.call.take().is_some() {
            self.calls += 1;
            self.muted = false;
            self.report();
            // Not only once the server says so: calling again must wait until it knows of the new call
            if let Some(h) = &mut self.home {
                h.voice.remove(&h.s.me);
            }
            self.hush();
        }
        if self.view == View::Call {
            self.view = View::Chat;
        }
    }

    /// Tells the server which call we are in and how.
    fn report(&self) {
        if let Some(h) = &self.home {
            let call = self.call.as_ref().filter(|c| c.status.is_empty());
            h.line.voice(call.map(|c| c.channel), self.muted, call.is_some_and(|c| c.sharing));
        }
    }

    fn sign_out(&mut self, why: Option<String>) {
        self.leave();
        if let Some(h) = &self.home {
            self.keep.forget(h.s.key());
        }
        self.ring = None;
        self.hush();
        self.visit += 1;
        self.home = None;
        self.note = None;
        self.gate.why = why;
    }

    fn fail(&mut self, f: Fail) {
        if f.signed_out { self.sign_out(Some(f.why)) } else { self.note = Some(f.why) }
    }

    fn update(&mut self, m: Message) -> Task<Message> {
        match m {
            Message::Server(s) => (self.gate.server, self.gate.key) = (s, None),
            Message::User(s) => (self.gate.user, self.gate.key) = (s, None),
            Message::Pass(s) => self.gate.pass = s,
            Message::Invite(s) => self.gate.invite = s,
            Message::NewHere => (self.gate.new, self.gate.why) = (!self.gate.new, None),
            Message::Kept(key) => {
                let g = &mut self.gate;
                g.busy = false;
                g.key = key.filter(|k| net::address(&g.server).is_ok_and(|s| *s == *k.server));
                if g.key.is_some() {
                    return self.update(Message::Enter);
                }
            }
            Message::Enter if self.gate.busy || self.home.is_some() => {}
            Message::Enter => {
                let g = &mut self.gate;
                (g.busy, g.why) = (true, None);
                if let Some(key) = g.old_key() {
                    return Task::perform(net::resume(key.clone()), Message::Entered);
                }
                let entering = net::enter(g.server.clone(), g.user.clone(), g.pass.clone(), g.new.then(|| g.invite.clone()));
                return Task::perform(entering, Message::Entered);
            }
            Message::Entered(Err(f)) => {
                // Without a connection the key is still good. When the server refuses it, it is not.
                if f.signed_out && self.gate.old_key().is_some() && let Some(key) = self.gate.key.take() {
                    self.keep.forget(key);
                }
                (self.gate.busy, self.gate.why) = (false, Some(f.why));
            }
            Message::Entered(Ok(s)) => {
                self.gate = Gate { server: std::mem::take(&mut self.gate.server), user: std::mem::take(&mut self.gate.user), ..Default::default() };
                (self.prefs.server, self.prefs.user) = (self.gate.server.trim().into(), self.gate.user.trim().into());
                self.prefs.save();
                self.keep.put(s.key());
                self.visit += 1;
                let visit = self.visit;
                let (line, news) = s.live();
                self.home = Some(Home {
                    s,
                    line,
                    connected: false,
                    users: vec![],
                    channels: vec![],
                    groups: vec![],
                    called: HashSet::new(),
                    suggest: Suggest::default(),
                    voice: HashMap::new(),
                    logs: HashMap::new(),
                    now: None,
                    drafts: HashMap::new(),
                    blank: Default::default(),
                    editing: None,
                    asking: None,
                    moves: BTreeMap::new(),
                    moved: 0,
                    pictures: HashMap::new(),
                    emojis: vec![],
                    panel: None,
                    own: None,
                    search: Search::default(),
                    desk: Default::default(),
                });
                // The rest is asked for once the live connection is up, so nothing falls in between
                return Task::run(news, move |n| Message::For(visit, Box::new(Message::Live(n))));
            }
            Message::SignOut => {
                let old = self.home.as_ref().map(|h| h.s.clone());
                self.sign_out(None);
                if let Some(s) = old {
                    return Task::future(s.sign_out()).discard();
                }
            }
            Message::For(visit, m) => {
                if visit == self.visit {
                    return self.update(*m);
                }
            }
            Message::Dark => self.dark = !self.dark,
            Message::People => {
                // The list is next to the chat
                self.people = !self.people || self.view == View::Desk;
                if self.view == View::Desk {
                    return self.update(Message::BackToChat);
                }
            }
            Message::Desk(m) => return self.desk(m),
            Message::CloseNote => self.note = None,
            Message::Tab(back) => return if back { operation::focus_previous() } else { operation::focus_next() },
            Message::Frame => {}
            Message::Focused(on) => {
                self.focused = on;
                return self.seen();
            }
            Message::Capture => return window::latest().and_then(window::screenshot).map(Message::Captured),
            Message::Captured(shot) => {
                if let Some((_, path)) = &self.shot {
                    save(path, &shot).expect("save the picture");
                }
                return iced::exit();
            }
            Message::Options => {
                self.view = if self.view == View::Options { View::Chat } else { View::Options };
                return if self.view == View::Options { self.find_devices() } else { self.seen() };
            }
            Message::Set(s) => self.set(s),
            m @ (Message::Call(_) | Message::Rung(_) | Message::Ringing | Message::Answer(_)) => return self.ring(m),
            m @ (Message::Join(_) | Message::Passed(..) | Message::Voice(..) | Message::Leave | Message::Mute | Message::Noise | Message::Share | Message::Sources(_) | Message::Pick(_)) => return self.in_call(m),
            m => return self.at_home(m),
        }
        Task::none()
    }

    /// Messages, channels and people.
    fn at_home(&mut self, m: Message) -> Task<Message> {
        let Some(h) = &mut self.home else { return Task::none() };
        match m {
            Message::Live(n) => return self.news(n),
            Message::Users(Ok(all)) => {
                h.users = all;
                return self.pictures();
            }
            Message::Channels(Ok((channels, groups))) => {
                (h.channels, h.groups) = (channels, groups);
                let gone = h.now.is_none_or(|id| h.channel(id).is_none());
                if gone {
                    h.now = h.channels.iter().find(|c| c.kind == "text").map(|c| c.id);
                }
                let lost = self.call.as_ref().is_some_and(|c| h.channel(c.channel).is_none());
                if lost {
                    self.leave();
                }
                return self.load();
            }
            Message::History(id, before, Ok(page)) => {
                let log = h.logs.entry(id).or_default();
                log.loading = false;
                // Some may have been let go of meanwhile, and then this page no longer fits
                if before.is_some_and(|before| log.msgs.keys().next().is_none_or(|first| *first > before)) {
                    return Task::none();
                }
                log.more = page.has_more;
                if before.is_none() {
                    // Keep only what arrived while the page was on its way
                    let newest = page.messages.last().map_or(0, |m| m.id);
                    log.msgs.retain(|&id, _| id > newest);
                    log.fresh = true;
                }
                log.msgs.extend(page.messages.into_iter().map(|m| (m.id, m)));
                return Task::batch([self.seen(), self.pictures(), self.pose()]);
            }
            Message::History(id, _, Err(f)) => {
                h.logs.entry(id).or_default().loading = false;
                self.fail(f);
            }
            Message::Step(id, key, step) => match step {
                Step::Moved(n) => {
                    if let Some(m) = h.moves.get_mut(&key) {
                        m.done = n;
                    }
                }
                Step::Sent(m) => {
                    h.put(m);
                    return self.pictures();
                }
                Step::Returned(post, f) => {
                    h.moves.remove(&key);
                    h.give_back(id, post);
                    self.fail(f);
                }
                Step::Saved(answer) => {
                    h.moves.remove(&key);
                    match answer {
                        Ok(path) => self.note = Some(format!("Saved as {}", path.display())),
                        Err(f) => self.fail(f),
                    }
                }
            },
            Message::Stop(key) => drop(h.moves.remove(&key)),
            Message::Picture(path, mut p) => {
                if let Some(p) = p.as_mut().filter(|p| p.moves()) {
                    let taken: usize = h.pictures.values().flatten().map(Picture::bytes).sum();
                    if taken + p.bytes() > MEMORY {
                        p.frames.truncate(1);
                    }
                }
                h.pictures.insert(path, p);
            }
            Message::Emojis(Ok(all)) => {
                h.emojis = all;
                return self.pictures();
            }
            Message::ShowEmoji => h.panel = if matches!(h.panel, Some(Panel::Emoji)) { None } else { Some(Panel::Emoji) },
            Message::Removing => h.panel = Some(if matches!(h.panel, Some(Panel::Removing)) { Panel::Emoji } else { Panel::Removing }),
            Message::ClosePanel => {
                h.panel = None;
                return Task::batch([self.pictures(), operation::focus(WRITE)]);
            }
            Message::Insert(what) => {
                let paste = text_editor::Action::Edit(text_editor::Edit::Paste(Arc::new(what)));
                return Task::batch([self.update(Message::Write(paste)), operation::focus(WRITE)]);
            }
            Message::AddEmoji => {
                let pick = rfd::AsyncFileDialog::new().add_filter("Pictures", &["png", "jpg", "jpeg", "gif", "webp"]).pick_file();
                return self.ask(pick, |f| Message::NewEmoji(f.map(|f| f.path().to_owned())));
            }
            Message::NewEmoji(Some(path)) => {
                let work = tokio::task::spawn_blocking(move || new_emoji(&path));
                return self.ask(work, |a| Message::Named(a.unwrap_or_else(|_| Err("Can't read that picture.".into()))));
            }
            Message::Named(Ok((picture, shown, name))) => {
                h.panel = Some(Panel::Naming { picture, shown, name, busy: false });
                return operation::focus("emoji-name");
            }
            Message::Named(Err(why)) => self.note = Some(why),
            Message::EmojiName(new) => {
                if let Some(Panel::Naming { name, .. }) = &mut h.panel {
                    *name = emoji_name(&new);
                }
            }
            Message::MakeEmoji => {
                let Some(Panel::Naming { picture, name, busy, .. }) = &mut h.panel else { return Task::none() };
                if name.len() < 2 {
                    self.note = Some("An emoji's name has at least 2 letters.".into());
                } else if !std::mem::replace(busy, true) {
                    let work = h.s.clone().make_emoji(name.clone(), picture.clone());
                    return self.ask(work, Message::MadeEmoji);
                }
            }
            Message::MadeEmoji(Ok(e)) => {
                if let Some(Panel::Naming { .. }) = h.panel {
                    h.panel = Some(Panel::Emoji);
                }
                h.know(e);
                return self.pictures();
            }
            Message::MadeEmoji(Err(f)) => {
                if let Some(Panel::Naming { busy, .. }) = &mut h.panel {
                    *busy = false;
                }
                self.fail(f);
            }
            Message::RemoveEmoji(id) => {
                let s = h.s.clone();
                return self.ask(s.remove_emoji(id), Message::Done);
            }
            Message::Own => h.own = if h.own.is_some() { None } else { Some(Own::default()) },
            Message::ChooseFace => {
                let pick = rfd::AsyncFileDialog::new().add_filter("Pictures", &["png", "jpg", "jpeg", "gif", "webp"]).pick_file();
                return self.ask(pick, |f| Message::NewFace(f.map(|f| f.path().to_owned())));
            }
            Message::NewFace(Some(path)) => {
                let work = tokio::task::spawn_blocking(move || new_face(&path));
                return self.ask(work, |a| Message::ChosenFace(a.unwrap_or_else(|_| Err("Can't read that picture.".into()))));
            }
            Message::ChosenFace(Ok(new)) => h.own = Some(Own { new: Some(new), busy: false }),
            Message::ChosenFace(Err(why)) => self.note = Some(why),
            Message::SetFace(new) => {
                let Some(own) = h.own.as_mut().filter(|o| !o.busy) else { return Task::none() };
                let picture = own.new.as_ref().filter(|_| new).map(|n| n.0.clone());
                if picture.is_some() == new {
                    own.busy = true;
                    let work = h.s.clone().set_face(picture);
                    return self.ask(work, Message::FaceSet);
                }
            }
            Message::FaceSet(Ok(at)) => {
                let shown = h.own.take().and_then(|o| o.new).map(|n| n.1);
                let me = h.s.me;
                if let Some(u) = h.users.iter_mut().find(|u| u.id == me) {
                    u.avatar_at = at;
                    // We have it already, so there is nothing to wait for
                    if let (Some(path), Some(p)) = (face_path(u), shown) {
                        h.pictures.insert(path, Some(p));
                    }
                }
            }
            Message::FaceSet(Err(f)) => {
                if let Some(own) = &mut h.own {
                    own.busy = false;
                }
                self.fail(f);
            }
            Message::ShowGifs => {
                if matches!(h.panel, Some(Panel::Gifs)) {
                    return self.update(Message::ClosePanel);
                }
                h.panel = Some(Panel::Gifs);
                h.search = Search { can: h.search.can, turn: h.search.turn + 1, ..Default::default() };
                let (turn, s) = (h.search.turn, h.s.clone());
                // Asked every time, so that a key added to the server is noticed
                return Task::batch([self.update(Message::FindGifs(turn)), self.ask(s.can_search(), Message::CanSearch), operation::focus("gif-words")]);
            }
            Message::CanSearch(Ok(can)) => h.search.can = Some(can),
            Message::GifWords(words) => {
                h.search.words = words;
                h.search.turn += 1;
                let turn = h.search.turn;
                // Waits for a pause in the typing
                return self.ask(tokio::time::sleep(Duration::from_millis(400)), move |()| Message::FindGifs(turn));
            }
            Message::FindGifs(turn) if turn == h.search.turn => {
                h.search.loading = true;
                let (s, words) = (h.s.clone(), h.search.words.trim().to_owned());
                return self.ask(s.gifs(words, None), move |a| Message::FoundGifs(turn, false, a));
            }
            Message::MoreGifs => {
                let (turn, s, words) = (h.search.turn, h.s.clone(), h.search.words.trim().to_owned());
                if let Some(next) = h.search.next.take() {
                    h.search.loading = true;
                    return self.ask(s.gifs(words, Some(next)), move |a| Message::FoundGifs(turn, true, a));
                }
            }
            Message::FoundGifs(turn, more, answer) if turn == h.search.turn => {
                h.search.loading = false;
                match answer {
                    Ok(page) => {
                        if !more {
                            h.search.found.clear();
                        }
                        h.search.found.extend(page.gifs);
                        h.search.next = page.next;
                        return self.pictures();
                    }
                    Err(f) => self.fail(f),
                }
            }
            Message::SendGif(gif) => {
                let Some(id) = h.now else { return Task::none() };
                h.panel = None;
                // Text that was being written stays there
                let reply = h.drafts.get_mut(&id).and_then(|d| d.reply.take());
                let steps = h.s.clone().say(id, Post { reply, gif: Some(gif), ..Default::default() });
                let snap = operation::snap_to(LOG, scrollable::RelativeOffset::START);
                return Task::batch([snap, self.follow(id, Some("Sending a GIF".into()), 0, steps), operation::focus(WRITE)]);
            }
            Message::Open(id) => {
                if let Some(left) = h.now.replace(id).filter(|left| *left != id).and_then(|left| h.logs.get_mut(&left)) {
                    left.back = false;
                    left.trim();
                }
                self.view = View::Chat;
                return Task::batch([self.load(), self.seen(), self.pictures(), operation::snap_to(LOG, scrollable::RelativeOffset::START)]);
            }
            Message::BackToChat => {
                self.view = View::Chat;
                return self.seen();
            }
            Message::Older => {
                let Some(id) = h.now else { return Task::none() };
                let Some(log) = h.logs.get_mut(&id).filter(|l| !l.loading) else { return Task::none() };
                (log.loading, log.back) = (true, true);
                let first = log.msgs.keys().next().copied();
                let s = h.s.clone();
                return self.ask(s.history(id, first), move |a| Message::History(id, first, a));
            }
            Message::Write(action) => {
                let Some(id) = h.now else { return Task::none() };
                let text = match &mut h.editing {
                    Some(e) if e.channel == id => &mut e.text,
                    _ => &mut h.drafts.entry(id).or_default().text,
                };
                if action.is_edit() {
                    h.suggest = Suggest::default();
                }
                text.perform(action);
            }
            Message::NoNames => h.suggest.closed = true,
            Message::NextName(down) => {
                let n = h.suggested().map_or(0, |s| s.1.len()).max(1);
                h.suggest.at = (h.suggest.at.min(n - 1) + if down { 1 } else { n - 1 }) % n;
            }
            Message::Name(i) => {
                let Some((typed, all)) = h.suggested() else { return Task::none() };
                let Some((name, _)) = all.get(i) else { return Task::none() };
                let (typed, name) = (typed.chars().count(), format!("{name} "));
                for _ in 0..typed {
                    let _ = self.update(Message::Write(text_editor::Action::Select(text_editor::Motion::Left)));
                }
                return self.update(Message::Insert(name));
            }
            Message::Send => {
                let Some(id) = h.now else { return Task::none() };
                if let Some(e) = h.editing.as_ref().filter(|e| e.channel == id) {
                    let (id, text) = (e.id, written(&e.text));
                    let old = h.logs.get(&e.channel).and_then(|l| l.msgs.get(&id));
                    if old.is_some_and(|m| m.content == text) {
                        h.editing = None;
                    } else if text.is_empty() && old.is_some_and(|m| m.attachment.is_none()) {
                        h.editing = None;
                        h.asking = Some((id, Asking::Delete));
                    } else {
                        let s = h.s.clone();
                        return self.ask(s.edit(id, text), move |a| Message::Edited(id, a));
                    }
                    return Task::none();
                }
                let Some(d) = h.drafts.get(&id) else { return Task::none() };
                let text = written(&d.text);
                if text.is_empty() && d.files.is_empty() {
                    return Task::none();
                }
                let d = h.drafts.remove(&id).unwrap_or_default();
                h.panel = None;
                let label = match d.files.as_slice() {
                    [] => None,
                    [f] => Some(format!("Sending {}", f.name)),
                    many => Some(format!("Sending {} files", many.len())),
                };
                let size = d.files.iter().map(|f| f.size).sum();
                let steps = h.s.clone().say(id, Post { text, reply: d.reply, files: d.files, gif: None });
                let snap = operation::snap_to(LOG, scrollable::RelativeOffset::START);
                return Task::batch([snap, self.follow(id, label, size, steps)]);
            }
            Message::Reply(id) => {
                let Some(now) = h.now else { return Task::none() };
                (h.editing, h.asking) = (None, None);
                h.drafts.entry(now).or_default().reply = Some(id);
                return operation::focus(WRITE);
            }
            Message::EditLast => {
                let me = h.s.me;
                let last = h.now.and_then(|id| h.logs.get(&id)).and_then(|l| l.msgs.values().rev().find(|m| m.author.id == me && editable(m)));
                if let Some(id) = last.map(|m| m.id) {
                    return self.update(Message::Edit(id));
                }
            }
            Message::Edit(id) => {
                let Some(now) = h.now else { return Task::none() };
                let Some(m) = h.msg(now, id) else { return Task::none() };
                let mut text = text_editor::Content::with_text(&m.content);
                text.perform(text_editor::Action::Move(text_editor::Motion::DocumentEnd));
                (h.editing, h.asking) = (Some(Editing { channel: now, id, text }), None);
                return operation::focus(WRITE);
            }
            Message::Edited(id, Ok(())) => {
                h.editing.take_if(|e| e.id == id);
            }
            Message::Never if h.panel.is_some() => return self.update(Message::ClosePanel),
            Message::Never => {
                if let Some(now) = h.now
                    && h.editing.take_if(|e| e.channel == now).is_none()
                    && let Some(d) = h.drafts.get_mut(&now)
                {
                    d.reply = None;
                }
            }
            Message::Ask(what) => h.asking = what,
            Message::Delete(id) => {
                h.asking = None;
                let s = h.s.clone();
                return self.ask(s.delete(id), Message::Done);
            }
            Message::Browse => {
                let Some(id) = h.now else { return Task::none() };
                return self.ask(rfd::AsyncFileDialog::new().pick_files(), move |all| {
                    Message::Attach(id, all.unwrap_or_default().iter().map(|f| f.path().to_owned()).collect())
                });
            }
            Message::Dropped(path) => {
                if let Some(id) = h.now.filter(|id| self.view == View::Chat && h.channel(*id).is_some_and(|c| h.may_write(c))) {
                    return self.update(Message::Attach(id, vec![path]));
                }
            }
            Message::Attach(id, paths) => return self.ask(net::look(paths), move |found| Message::Looked(id, found)),
            Message::Looked(id, (files, mut wrong)) => {
                let all = &mut h.drafts.entry(id).or_default().files;
                all.extend(files);
                if all.len() > FILES {
                    all.truncate(FILES);
                    wrong = Some(format!("You can send up to {FILES} files at a time."));
                }
                if wrong.is_some() {
                    self.note = wrong;
                }
                return operation::focus(WRITE);
            }
            Message::Detach(i) => {
                if let Some(d) = h.now.and_then(|id| h.drafts.get_mut(&id)).filter(|d| i < d.files.len()) {
                    d.files.remove(i);
                }
            }
            Message::SaveAs(file) => {
                let name = net::safe_name(file.name.as_deref().unwrap_or_default());
                return self.ask(rfd::AsyncFileDialog::new().set_file_name(name).save_file(), move |to| Message::Save(file.clone(), to.map(|f| f.path().to_owned())));
            }
            Message::Save(file, Some(to)) => {
                let label = format!("Saving {}", file.name.as_deref().unwrap_or("file"));
                let steps = h.s.clone().save(file.id, to);
                return self.follow(0, Some(label), file.size.unwrap_or(0), steps);
            }
            Message::React(id, emoji, on) => {
                h.asking = None;
                let s = h.s.clone();
                return self.ask(s.react(id, emoji, on), Message::Done);
            }
            Message::Vote(id, option, on) => {
                let s = h.s.clone();
                return self.ask(s.vote(id, option, on), Message::Done);
            }
            Message::Direct(user) => {
                let s = h.s.clone();
                return self.ask(s.direct(user), Message::Directed);
            }
            Message::Directed(Ok(c)) => {
                let id = c.id;
                if h.channel(id).is_none() {
                    h.channels.push(c);
                }
                return self.update(Message::Open(id));
            }
            Message::Users(Err(f)) | Message::Channels(Err(f)) | Message::Directed(Err(f)) | Message::Done(Err(f)) | Message::Edited(_, Err(f)) => self.fail(f),
            _ => {}
        }
        Task::none()
    }

    /// Something happened on the server.
    fn news(&mut self, n: Live) -> Task<Message> {
        let Some(h) = &mut self.home else { return Task::none() };
        match n {
            Live::Ready { online, voice } => {
                h.connected = true;
                h.voice = voice.into_iter().filter_map(|v| Some((v.user_id, v.channel_id?))).collect();
                for u in &mut h.users {
                    u.online = online.contains(&u.id);
                }
                for log in h.logs.values_mut() {
                    (log.fresh, log.loading) = (false, false);
                }
                let s = h.s.clone();
                let ring = self.ring_on();
                let all = Task::batch([ring, self.ask(s.clone().users(), Message::Users), self.ask(s.clone().emojis(), Message::Emojis), self.ask(s.channels(), Message::Channels)]);
                // Not in a call says nothing: another window of ours may be in one
                if self.call.is_some() {
                    self.report();
                }
                return all;
            }
            Live::Offline => h.connected = false,
            Live::SignedOut => self.sign_out(Some("You were signed out. Please sign in again.".into())),
            Live::Message { message } => {
                let (id, mine) = (message.channel_id, message.author.id == h.s.me);
                let alone = h.channel(id).is_some_and(|c| c.dm);
                let called = !mine && h.calls_me(&message);
                h.put(message);
                if !mine && let Some(c) = h.channels.iter_mut().find(|c| c.id == id) {
                    c.unread += 1;
                }
                // Not for what is being read right now
                let reading = self.focused && self.view == View::Chat && h.now == Some(id);
                if called {
                    h.called.insert(id);
                }
                let mut blink = Task::none();
                if !mine && !reading {
                    let personal = alone || called;
                    match self.prefs.hear {
                        Hear::Nothing => {}
                        _ if personal => self.cue(Cue::Mention),
                        Hear::All => self.cue(Cue::Message),
                        Hear::Personal => {}
                    }
                    if personal {
                        blink = self.blink();
                    }
                }
                return Task::batch([self.seen(), self.pictures(), blink]);
            }
            Live::MessageEdit { channel_id, id, content, edited_at } => {
                if let Some(m) = h.msg(channel_id, id) {
                    (m.content, m.edited_at) = (content, Some(edited_at));
                }
            }
            Live::MessageDelete { channel_id, id } => {
                if let Some(log) = h.logs.get_mut(&channel_id) {
                    log.msgs.remove(&id);
                }
                h.editing.take_if(|e| e.id == id);
                h.asking.take_if(|a| a.0 == id);
                if let Some(d) = h.drafts.get_mut(&channel_id) {
                    d.reply.take_if(|r| *r == id);
                }
            }
            Live::Reaction { channel_id, message_id, user_id, emoji, on } => {
                if let Some(m) = h.msg(channel_id, message_id) {
                    let i = m.reactions.iter().position(|r| r.emoji == emoji).unwrap_or_else(|| {
                        m.reactions.push(net::Reaction { emoji, user_ids: vec![] });
                        m.reactions.len() - 1
                    });
                    m.reactions[i].user_ids.retain(|u| *u != user_id);
                    if on {
                        m.reactions[i].user_ids.push(user_id);
                    }
                    m.reactions.retain(|r| !r.user_ids.is_empty());
                }
                return self.pictures();
            }
            Live::Poll { channel_id, id, poll } => {
                if let Some(m) = h.msg(channel_id, id) {
                    m.poll = Some(poll);
                }
            }
            Live::Purge {} => {
                h.logs.clear();
                return self.load();
            }
            Live::Presence { user_id, online } => match h.users.iter_mut().find(|u| u.id == user_id) {
                Some(u) => u.online = online,
                // Someone new
                None => {
                    let s = h.s.clone();
                    return self.ask(s.users(), Message::Users);
                }
            },
            Live::Profile { user_id, avatar_at } => {
                if let Some(u) = h.users.iter_mut().find(|u| u.id == user_id) {
                    u.avatar_at = avatar_at;
                }
                return self.pictures();
            }
            Live::UserUpdate { user_id, username, display_name, disabled, role } => {
                if let Some(u) = h.users.iter_mut().find(|u| u.id == user_id) {
                    u.username = username.unwrap_or(std::mem::take(&mut u.username));
                    u.display_name = display_name.unwrap_or(std::mem::take(&mut u.display_name));
                    u.disabled = disabled.unwrap_or(u.disabled);
                    u.role = role.unwrap_or(std::mem::take(&mut u.role));
                }
            }
            Live::Emoji { emoji } => {
                h.know(emoji);
                return self.pictures();
            }
            Live::EmojiDelete { id } => h.emojis.retain(|e| e.id != id),
            Live::Voice(v) => {
                match v.channel_id {
                    Some(c) => drop(h.voice.insert(v.user_id, c)),
                    None => drop(h.voice.remove(&v.user_id)),
                }
                return self.ring_on();
            }
            Live::VoiceRing { channel_id, from_id, from_name } => return self.rung(channel_id, from_id, from_name),
            Live::VoiceAdmin { action, user_id } if user_id == h.s.me && self.call.is_some() => {
                if action == "kick" {
                    self.hang_up();
                    self.note = Some("An admin took you out of the call.".into());
                } else if !self.muted {
                    self.note = Some("An admin muted you.".into());
                    return self.update(Message::Mute);
                }
            }
            Live::ChannelDelete { id } => {
                h.logs.remove(&id);
                let s = h.s.clone();
                return self.ask(s.channels(), Message::Channels);
            }
            Live::Channel {} | Live::ChannelUpdate {} | Live::ChannelsChanged {} => {
                let s = h.s.clone();
                return self.ask(s.channels(), Message::Channels);
            }
            Live::VoiceAdmin { .. } | Live::Error { .. } | Live::Other => {}
        }
        Task::none()
    }

    /// Fetches the open channel's newest messages if we don't have them.
    fn load(&mut self) -> Task<Message> {
        let Some(h) = &mut self.home else { return Task::none() };
        let Some(id) = h.now else { return Task::none() };
        let log = h.logs.entry(id).or_default();
        if log.fresh || std::mem::replace(&mut log.loading, true) {
            return Task::none();
        }
        let s = h.s.clone();
        self.ask(s.history(id, None), move |a| Message::History(id, None, a))
    }

    /// Marks the open channel as read, if someone is looking at it.
    fn seen(&mut self) -> Task<Message> {
        let looking = self.focused && self.view == View::Chat;
        let Some(h) = self.home.as_mut().filter(|_| looking) else { return Task::none() };
        let Some(id) = h.now else { return Task::none() };
        let Some(last) = h.logs.get(&id).filter(|l| l.fresh).and_then(|l| l.msgs.keys().next_back().copied()) else { return Task::none() };
        match h.channels.iter_mut().find(|c| c.id == id) {
            Some(c) if c.unread > 0 => c.unread = 0,
            _ => return Task::none(),
        }
        h.called.remove(&id);
        let s = h.s.clone();
        self.ask(s.read(id, last), Message::Done)
    }

    /// Fetches the pictures that what is on screen needs, a few at a time.
    fn pictures(&mut self) -> Task<Message> {
        let Some(h) = &mut self.home else { return Task::none() };
        let mut need = h.needed();
        // Pictures take a lot of memory, so the ones from other channels go at some point
        if h.pictures.len() > 300 || h.pictures.values().flatten().map(Picture::bytes).sum::<usize>() > MEMORY / 2 {
            let need: HashSet<_> = need.iter().collect();
            h.pictures.retain(|path, _| need.contains(path));
        }
        need.retain(|path| !h.pictures.contains_key(path));
        if need.is_empty() {
            return Task::none();
        }
        h.pictures.extend(need.iter().map(|path| (path.clone(), None)));
        let (s, visit) = (h.s.clone(), self.visit);
        use iced::futures::StreamExt;
        let all = iced::futures::stream::iter(need).map(move |path| {
            let s = s.clone();
            // Everyone gets everyone's, so nobody may make them big
            let room = if path.starts_with("users/") { FACE_ROOM } else { ROOM };
            async move {
                let bytes = s.picture(path.clone()).await;
                let p = tokio::task::spawn_blocking(move || bytes.and_then(|b| decode(&b, room))).await;
                (path, p.ok().flatten())
            }
        });
        Task::run(all.buffer_unordered(6), move |(path, p)| Message::For(visit, Box::new(Message::Picture(path, p))))
    }

    /// `--shot`: gets the wanted view ready once there is something to see.
    fn pose(&mut self) -> Task<Message> {
        let Some((view, _)) = self.shot.clone() else { return Task::none() };
        let room = self.home.as_ref().and_then(|h| h.channels.iter().find(|c| c.kind == "voice")).map(|c| c.id);
        let task = match (view.as_str(), room) {
            ("dark", _) => {
                (self.dark, self.people) = (true, true);
                Task::none()
            }
            ("desk", _) if self.view != View::Desk => self.update(Message::Desk(desk::Act::Go(desk::Tab::Overview))),
            ("call" | "share", Some(id)) if self.call.is_none() => self.update(Message::Join(id)),
            _ => Task::none(),
        };
        Task::batch([task, capture(if self.call.is_some() { 5000 } else { 1500 })])
    }

    fn in_call(&mut self, m: Message) -> Task<Message> {
        match m {
            Message::Join(id) => {
                let Some(h) = &self.home else { return Task::none() };
                let s = h.s.clone();
                if self.call.as_ref().is_some_and(|c| c.channel != id) {
                    self.leave();
                }
                self.view = View::Call;
                if self.call.is_none() {
                    self.calls += 1;
                    self.note = None;
                    let n = self.calls;
                    self.call = Some(Call { channel: id, line: None, status: "Connecting", people: vec![], showing: None, sharing: false, ringing: None, unanswered: false, picking: None });
                    return self.ask(s.pass(id), move |a| Message::Passed(n, a));
                }
            }
            Message::Passed(n, a) if n == self.calls => match (a, &mut self.call) {
                (Ok(pass), Some(call)) => {
                    let (line, events) = voice::join(pass.url, pass.token, self.audio, self.feed.clone());
                    line.send(Command::Filter(self.prefs.noise_filter));
                    if let Some(h) = &self.home {
                        let ours = h.loud_key("");
                        for (id, loud) in self.prefs.people.iter().filter_map(|(k, v)| Some((k.strip_prefix(&ours)?, v))) {
                            line.send(Command::Loud(id.into(), *loud));
                        }
                    }
                    if self.muted {
                        line.send(Command::Mute(true));
                    }
                    call.line = Some(line);
                    return Task::run(events, move |e| Message::Voice(n, e));
                }
                (Err(f), _) => {
                    self.leave();
                    self.fail(f);
                }
                _ => {}
            },
            Message::Voice(n, e) => {
                let Some(call) = self.call.as_mut().filter(|_| n == self.calls) else { return Task::none() };
                match e {
                    Event::Joined => {
                        // Also comes when a lost connection is back
                        if std::mem::take(&mut call.status) == "Connecting" {
                            self.cue(Cue::Join);
                        }
                        self.report();
                        if self.shot.as_ref().is_some_and(|s| s.0 == "share") {
                            self.tell(Command::Share(Some(Pick::Test)));
                        }
                    }
                    Event::Reconnecting => call.status = "Reconnecting",
                    Event::People(p) => {
                        let new = |a: &[voice::Person], b: &[voice::Person]| a.iter().any(|x| !x.me && !b.iter().any(|y| y.id == x.id));
                        // The first list is of those who were here before us
                        let known = !call.people.is_empty() && call.status.is_empty();
                        let (came, went) = (known && new(&p, &call.people), known && new(&call.people, &p));
                        call.people = p;
                        if call.people.iter().any(|p| !p.me) {
                            (call.ringing, call.unanswered) = (None, false);
                            self.hush();
                        }
                        if came {
                            self.cue(Cue::SomeoneJoins);
                        } else if went {
                            self.cue(Cue::SomeoneLeaves);
                        }
                    }
                    Event::Showing(p) => call.showing = p,
                    Event::Sharing(on) => {
                        call.sharing = on;
                        self.report();
                    }
                    Event::Problem(why) => self.note = Some(why),
                    Event::Ended(why) => {
                        self.hang_up();
                        self.note = why;
                    }
                }
            }
            Message::Leave => self.hang_up(),
            Message::Mute => {
                self.muted = !self.muted;
                self.tell(Command::Mute(self.muted));
                if self.call.is_some() {
                    self.cue(if self.muted { Cue::Mute } else { Cue::Unmute });
                }
                self.report();
            }
            Message::Noise => {
                self.prefs.noise_filter = !self.prefs.noise_filter;
                self.prefs.save();
                self.tell(Command::Filter(self.prefs.noise_filter));
            }
            Message::Share => {
                let Some(call) = &mut self.call else { return Task::none() };
                if call.sharing {
                    self.tell(Command::Share(None));
                } else if call.picking.take().is_none() {
                    // Listing windows can take a moment, so it happens on another thread
                    return Task::perform(tokio::task::spawn_blocking(voice::sources), |s| Message::Sources(s.unwrap_or_default()));
                }
            }
            Message::Sources(s) => {
                if let Some(call) = &mut self.call {
                    call.picking = Some(s);
                }
            }
            Message::Pick(p) => {
                if let Some(call) = &mut self.call {
                    call.picking = None;
                }
                if p.is_some() {
                    self.tell(Command::Share(p));
                }
            }
            _ => {}
        }
        Task::none()
    }

    /// Leaves the call, and lets us hear it if we got as far as being in it.
    fn hang_up(&mut self) {
        let was_in = self.call.as_ref().is_some_and(|c| c.status != "Connecting");
        self.leave();
        if was_in {
            self.cue(Cue::Leave);
        }
    }

    /// Lets the taskbar show that someone wants us, unless the window is the one in use.
    fn blink(&self) -> Task<Message> {
        if self.focused {
            return Task::none();
        }
        window::latest().and_then(|id| window::request_user_attention(id, Some(window::UserAttention::Informational)))
    }

    /// Whether something rings here: a call for us, or ours for someone else.
    fn rings(&self) -> bool {
        self.ring.is_some() || self.call.as_ref().is_some_and(|c| matches!(c.ringing, Some((_, Some(_)))))
    }
    /// Stops the sound of it once nothing rings.
    fn hush(&self) {
        if !self.rings() && self.audio == Audio::Devices {
            sound::hush();
        }
    }

    /// Someone wants us in a call.
    fn rung(&mut self, channel: i64, from: i64, name: String) -> Task<Message> {
        let Some(h) = &self.home else { return Task::none() };
        // We may be in it already, here or in another window
        if self.ring.is_some() || h.voice.get(&h.s.me) == Some(&channel) {
            return Task::none();
        }
        self.not_now.retain(|_, at| at.elapsed() < QUIET);
        if self.not_now.contains_key(&from) {
            return Task::none();
        }
        let s = h.s.clone();
        let known = h.channel(channel).is_some();
        self.ring = Some(Ring { channel, from, name, until: Instant::now() + RINGS });
        self.cue(Cue::Ring);
        let find = if known { Task::none() } else { self.ask(s.channels(), Message::Channels) };
        Task::batch([find, self.blink()])
    }

    /// Rings when the server knows that we are in the call, and stops when there is nobody to answer or to be answered.
    fn ring_on(&mut self) -> Task<Message> {
        let Some(h) = &self.home else { return Task::none() };
        let gone = self.ring.as_ref().is_some_and(|r| h.voice.get(&r.from) != Some(&r.channel) || h.voice.get(&h.s.me) == Some(&r.channel));
        let mut task = Task::none();
        let me = h.voice.get(&h.s.me).copied();
        if let Some(call) = self.call.as_mut().filter(|c| me == Some(c.channel))
            && let Some((who, until @ None)) = &mut call.ringing
        {
            *until = Some(Instant::now() + RINGS);
            let (s, channel, who) = (h.s.clone(), call.channel, *who);
            self.cue(Cue::Ring);
            task = self.ask(s.ring(channel, who), Message::Rung);
        }
        if gone {
            self.ring = None;
            self.hush();
        }
        task
    }

    fn ring(&mut self, m: Message) -> Task<Message> {
        match m {
            Message::Call(channel) => {
                let Some(h) = &self.home else { return Task::none() };
                let who = h.channel(channel).and_then(|c| c.peer_id);
                let there = who.is_some_and(|who| h.voice.get(&who) == Some(&channel));
                let join = self.update(Message::Join(channel));
                if let (Some(call), Some(who), false) = (&mut self.call, who, there) {
                    (call.ringing, call.unanswered) = (Some((who, None)), false);
                }
                return Task::batch([join, self.ring_on()]);
            }
            Message::Rung(Err(f)) => {
                if let Some(call) = &mut self.call {
                    call.ringing = None;
                }
                self.hush();
                self.fail(f);
            }
            Message::Ringing => {
                let now = Instant::now();
                self.ring.take_if(|r| r.until <= now);
                if let Some(call) = &mut self.call
                    && call.ringing.take_if(|r| r.1.is_some_and(|until| until <= now)).is_some()
                {
                    call.unanswered = true;
                }
                if self.rings() { self.cue(Cue::Ring) } else { self.hush() }
            }
            Message::Answer(yes) => {
                let ring = self.ring.take();
                self.hush();
                if let Some(r) = ring {
                    if yes {
                        return self.update(Message::Join(r.channel));
                    }
                    self.not_now.insert(r.from, Instant::now());
                }
            }
            _ => {}
        }
        Task::none()
    }

    fn tell(&self, c: Command) {
        if let Some(line) = self.call.as_ref().and_then(|c| c.line.as_ref()) {
            line.send(c);
        }
    }

    fn subscription(&self) -> Subscription<Message> {
        let keys = keyboard::listen().filter_map(|e| match e {
            keyboard::Event::KeyPressed { key: keyboard::Key::Named(keyboard::key::Named::Tab), modifiers, .. } => Some(Message::Tab(modifiers.shift())),
            _ => None,
        });
        let dropped = event::listen_with(|e, _, _| match e {
            iced::Event::Window(window::Event::FileDropped(path)) => Some(Message::Dropped(path)),
            iced::Event::Window(window::Event::Focused) => Some(Message::Focused(true)),
            iced::Event::Window(window::Event::Unfocused) => Some(Message::Focused(false)),
            _ => None,
        });
        let video = self.view == View::Call && self.call.as_ref().is_some_and(|c| c.showing.is_some());
        let redraw = if video { Subscription::run_with(video::Watched(self.feed.clone()), video::Watched::news).map(|()| Message::Frame) } else { Subscription::none() };
        // A little longer than the sound of it
        let rings = if self.rings() { iced::time::every(Duration::from_millis(2400)).map(|_| Message::Ringing) } else { Subscription::none() };
        Subscription::batch([keys, dropped, redraw, rings])
    }

    // What it looks like

    fn paper(&self) -> Color {
        if self.dark { Color::from_rgb8(0x0d, 0x0c, 0x0b) } else { BONE }
    }
    fn ink(&self) -> Color {
        if self.dark { BONE } else { BLACK }
    }
    fn faint(&self) -> Color {
        if self.dark { STONE } else { Color::from_rgb8(0x55, 0x53, 0x4c) }
    }

    fn view(&self) -> Element<'_, Message> {
        let Some(h) = &self.home else { return self.sign_in() };
        let title = plain(container(text(&h.s.title).font(MONO).size(14).color(ORANGE).shaping(Shaping::Advanced)).center_y(Fill)).height(Fill).padding([0, 20]);
        let top = row![
            title.on_press(Message::BackToChat),
            space::horizontal(),
            h.admin().then(|| bar("Dashboard", if self.view == View::Desk { ORANGE } else { BONE }, if self.view == View::Desk { Message::BackToChat } else { Message::Desk(desk::Act::Go(desk::Tab::Overview)) })),
            bar("People", if self.people { ORANGE } else { BONE }, Message::People),
            bar("Settings", if self.view == View::Options { ORANGE } else { BONE }, Message::Options),
            bar(if self.dark { "Light" } else { "Dark" }, BONE, Message::Dark),
            bar("Sign out", BONE, Message::SignOut),
        ]
        .height(48);
        let main = match &self.call {
            Some(c) if self.view == View::Call => self.call(h, c),
            _ if self.view == View::Desk && h.admin() => self.desk_view(h),
            _ if self.view == View::Options => self.options(),
            _ => self.chat(h),
        };
        let mut page = column![top];
        if !h.connected {
            let line = if h.users.is_empty() { "Connecting" } else { "No connection to the server. Trying again." };
            page = page.push(fill(STONE, text(line).font(bold()).color(BLACK)).padding([10, 20]).height(iced::Shrink));
        }
        if let Some(r) = &self.ring {
            let name = container(wide(format!("{} IS CALLING", r.name.to_uppercase()), 20., Color::WHITE).wrapping(text::Wrapping::None)).width(Fill).clip(true);
            let line = row![name, cut_button("Answer", 120., ORANGE, Message::Answer(true)), cut_button("Not now", 120., BONE, Message::Answer(false))];
            page = page.push(fill(VIOLET, line.spacing(10).align_y(Center).padding([12, 20])).height(iced::Shrink));
        }
        if let Some(n) = &self.note {
            let line = row![text(n).font(bold()).color(BLACK), space::horizontal(), plain(mono("Close", 14., BLACK)).on_press(Message::CloseNote)];
            page = page.push(fill(ORANGE, line.align_y(Center).padding([10, 20])).height(iced::Shrink));
        }
        fill(BLACK, page.push(row![self.side(h), main])).into()
    }

    fn side<'a>(&'a self, h: &'a Home) -> Element<'a, Message> {
        let line = |c: &'a Channel| {
            let here = Some(c.id) == h.now && self.view == View::Chat;
            let color = if here { BLACK } else if c.unread > 0 { BONE } else { STONE };
            let name = wide(h.name(c).to_uppercase(), 19., color).wrapping(text::Wrapping::None);
            let mut line = row![container(name).width(Fill).clip(true)].spacing(8).align_y(Center);
            if c.unread > 0 {
                line = line.push(under(Art::Unread, container(mono(if h.called.contains(&c.id) { format!("@{}", c.unread) } else { c.unread.to_string() }, 14., BLACK)).padding([3, 9])));
            }
            let b = plain(line).width(Fill).padding(if here { [15, 20] } else { [10, 20] }).on_press(Message::Open(c.id));
            if here { under(Art::Tab, b) } else { b.into() }
        };
        let head = |s: &'a str| container(text(s).font(MONO).size(14).color(STONE).shaping(Shaping::Advanced)).padding(iced::Padding { top: 22., right: 20., bottom: 8., left: 20. });
        let mut list: Vec<Element<'a, Message>> = vec![];
        let mut add = |title, pick: &dyn Fn(&Channel) -> bool| {
            let mut found = h.channels.iter().filter(|c| c.kind == "text" && pick(c)).map(line).peekable();
            if found.peek().is_some() {
                list.push(head(title).into());
                list.extend(found);
            }
        };
        add("Channels", &|c| c.server_id.is_none() && !c.dm);
        for g in &h.groups {
            add(&g.name, &|c| c.server_id == Some(g.id));
        }
        add("Direct messages", &|c| c.dm);

        // A call in a direct message is shown here while we are in it
        let rooms: Vec<_> = h.channels.iter().filter(|c| c.kind == "voice" || (c.dm && self.call.as_ref().is_some_and(|call| call.channel == c.id))).collect();
        let there = |c: &Channel| h.users.iter().filter(|u| h.voice.get(&u.id) == Some(&c.id)).collect::<Vec<_>>();
        let ours = |c: &Channel| self.call.as_ref().is_some_and(|call| call.channel == c.id);
        let rooms: Option<Element<'a, Message>> = match rooms.as_slice() {
            [] => None,
            [c] => {
                let mut room = column![wide(h.name(c).to_uppercase(), 23., Color::WHITE).wrapping(text::Wrapping::None)].spacing(12);
                let there = there(c);
                if !there.is_empty() {
                    room = room.push(Row::with_children(there.into_iter().take(5).map(|u| h.face(u, 34.))).spacing(6));
                }
                room = room.push(cut_button(if ours(c) { "Return to call" } else { "Join call" }, 180., BONE, Message::Join(c.id)));
                Some(under(Art::Crosses(3, 0), container(room).width(Fill).padding([16, 20])))
            }
            // One line each: the name, who is there, and a click to join
            many => {
                let lines = many.iter().map(|c| {
                    let (there, ours) = (there(c), ours(c));
                    let name = container(wide(h.name(c).to_uppercase(), 17., Color::WHITE).wrapping(text::Wrapping::None)).width(Fill).clip(true);
                    let more = (there.len() > 3).then(|| mono(format!("+{}", there.len() - 3), 14., Color::WHITE));
                    let faces = Row::with_children(there.iter().take(3).map(|u| h.face(u, 24.))).push(more).spacing(4).align_y(Center);
                    let b = plain(row![name, faces].spacing(8).align_y(Center).height(24)).width(Fill).padding([10, 20]).on_press(Message::Join(c.id));
                    if ours { under(Art::Label { light: false }, b) } else { b.into() }
                });
                let head = container(mono("Voice", 14., Color::WHITE)).padding(iced::Padding { top: 14., right: 20., bottom: 6., left: 20. });
                Some(scrollable(column![head].extend(lines).padding(iced::Padding { bottom: 8., ..iced::Padding::ZERO })).into())
            }
        };
        let me = h.user(h.s.me);
        let mut own = row![].spacing(12).align_y(Center).padding([12, 20]).height(BOTTOM);
        if let Some(u) = me {
            let name = container(text(&u.display_name).font(bold()).color(BONE).shaping(Shaping::Advanced).wrapping(text::Wrapping::None)).width(Fill).clip(true);
            own = own.push(h.face(u, 34.)).push(name);
        }
        column![
            scrollable(Column::with_children(list).width(Fill)).height(Fill),
            rooms.map(|r| fill(VIOLET, r).height(iced::Shrink).max_height(300)),
            me.zip(h.own.as_ref()).map(|(u, o)| self.own(h, u, o)),
            plain(own).padding(0).width(Fill).on_press(Message::Own),
        ]
        .width(272)
        .into()
    }

    /// Changing our own picture.
    fn own<'a>(&'a self, h: &'a Home, u: &'a User, o: &'a Own) -> Element<'a, Message> {
        let link = |s: &'static str, m| plain(mono(s, 14., BONE)).padding([5, 0]).on_press(m);
        let (face, choices) = match &o.new {
            _ if o.busy => (None, column![mono("Saving", 14., STONE)]),
            Some(_) => (None, column![cut_button("Save", 110., ORANGE, Message::SetFace(true)), link("Choose another", Message::ChooseFace), link("Cancel", Message::Own)]),
            None => {
                let remove = u.avatar_at.map(|_| link("Remove", Message::SetFace(false)));
                (Some(h.face(u, 96.)), column![link("Choose picture", Message::ChooseFace), remove, link("Close", Message::Own)])
            }
        };
        let face = face.or_else(|| o.new.as_ref().map(|n| image(n.1.still()).width(96).height(96).into())).unwrap_or_else(|| h.face(u, 96.));
        let all = column![mono("Your picture", 14., STONE), row![face, choices.spacing(2)].spacing(14).align_y(Center)].spacing(10);
        container(all).width(Fill).padding(iced::Padding { top: 16., right: 12., bottom: 6., left: 20. }).into()
    }

    fn chat<'a>(&'a self, h: &'a Home) -> Element<'a, Message> {
        let Some(c) = h.now.and_then(|id| h.channel(id)) else { return fill(self.paper(), space()).into() };
        let rule = |w, h| container(space()).width(w).height(h).style(move |_| container::background(self.ink()));
        let mut list = column![].spacing(20).width(Fill).padding(iced::Padding { top: 24., right: 28., bottom: 22., left: 28. });
        static EMPTY: Log = Log { msgs: BTreeMap::new(), more: false, fresh: false, loading: false, back: false };
        let log = h.logs.get(&c.id).unwrap_or(&EMPTY);
        if log.more {
            list = list.push(plain(mono(if log.loading { "Loading" } else { "Show earlier messages" }, 14., self.faint())).padding(0).on_press(Message::Older));
        } else if log.fresh && log.msgs.is_empty() {
            list = list.push(text("Nothing here yet. Say something.").size(17).color(self.faint()));
        } else if !log.fresh && log.msgs.is_empty() {
            list = list.push(mono("Loading", 14., self.faint()));
        }
        let today = Local::now().date_naive();
        let mut day = None;
        for m in log.msgs.values() {
            let at = when(m.created_at);
            if day.replace(at.date_naive()) != Some(at.date_naive()) {
                let name = wide(day_name(at.date_naive(), today).to_uppercase(), 20., self.ink());
                list = list.push(column![name, rule(Fill, iced::Length::Fixed(2.))].spacing(8));
            }
            list = list.push(self.message(h, c, m, at));
        }
        // Measured from the bottom: new messages show at once, and older ones on top don't move the rest
        let log = scrollable(list).anchor_bottom().id(LOG).width(Fill).height(Fill);
        let mut middle = row![log].height(Fill);
        if self.people {
            let group = |title: &'static str, online| {
                let who = h.users.iter().filter(move |u| u.online == online && !u.disabled);
                let who = who.map(|u| {
                    let line = row![h.face(u, 34.), text(&u.display_name).font(bold()).color(if online { self.ink() } else { self.faint() }).shaping(Shaping::Advanced)];
                    let b = plain(line.spacing(12).align_y(Center)).padding(0);
                    if u.id == h.s.me { b.into() } else { b.on_press(Message::Direct(u.id)).into() }
                });
                let mut who = who.peekable();
                let title = who.peek().is_some().then(|| wide(title, 18., self.ink()));
                column![title].extend(who).spacing(12)
            };
            let both = column![group("ONLINE", true), group("OFFLINE", false)].spacing(24).padding(20).width(Fill);
            middle = middle.push(rule(iced::Length::Fixed(2.), Fill)).push(scrollable(both).width(230).height(Fill));
        }
        let name = h.name(c);
        let write = self.write(h, c);
        let topic = container(text(&c.topic).size(15).color(self.faint()).shaping(Shaping::Advanced).wrapping(text::Wrapping::None)).width(Fill).clip(true);
        let call = c.dm.then(|| {
            let ours = self.call.as_ref().is_some_and(|call| call.channel == c.id);
            let there = h.voice.values().any(|v| *v == c.id);
            let (label, m) = if ours { ("Return to call", Message::Join(c.id)) } else if there { ("Join call", Message::Join(c.id)) } else { ("Call", Message::Call(c.id)) };
            plain(mono(label, 14., self.ink())).padding([8, 0]).on_press(m)
        });
        let head = row![wide(name.to_uppercase(), 20., self.ink()).wrapping(text::Wrapping::None), topic, call].spacing(16).align_y(Center).height(50).padding([0, 28]);
        column![fill(self.paper(), column![head, rule(Fill, iced::Length::Fixed(2.)), middle]), write].into()
    }

    /// Where messages are written, and what is about to go or on its way.
    fn write<'a>(&'a self, h: &'a Home, c: &'a Channel) -> Element<'a, Message> {
        let strip = |what: Element<'a, Message>, button: &'static str, press| {
            let line = row![container(what).width(Fill).clip(true), plain(mono(button, 14., BONE)).padding([4, 0]).on_press(press)];
            Element::from(container(line.spacing(16).align_y(Center)).padding([5, 28]))
        };
        let words = |s: String| Element::from(text(s).size(15).color(STONE).shaping(Shaping::Advanced).wrapping(text::Wrapping::None));
        let mut all = column![h.panel.as_ref().map(|p| self.panel(h, p))];
        let names = h.suggested();
        if let Some((_, names)) = &names {
            let marked = h.suggest.at.min(names.len() - 1);
            let lines = names.iter().enumerate().map(|(i, (name, who))| {
                let shown = who.map_or("Everyone here", |u| &u.display_name);
                let line = row![
                    who.map(|u| h.face(u, 26.)),
                    text(shown.to_owned()).font(bold()).size(16).color(BONE).shaping(Shaping::Advanced),
                    mono(format!("@{name}"), 14., if i == marked { BONE } else { STONE }),
                ];
                let b = plain(line.spacing(12).align_y(Center).height(26)).width(Fill).padding([5, 28]).on_press(Message::Name(i));
                container(b).style(move |_| container::background(if i == marked { VIOLET } else { Color::TRANSPARENT })).into()
            });
            all = all.push(container(Column::with_children(lines)).padding([8, 0]));
        }
        // Someone who typed the whole name wants to send
        let choosing = names.as_ref().map(|(typed, all)| {
            let i = h.suggest.at.min(all.len() - 1);
            (i, all[i].0.eq_ignore_ascii_case(typed))
        });
        for (key, m) in &h.moves {
            let part = if m.size > 0 { (m.done as f32 / m.size as f32).min(1.) } else { 0. };
            all = all.push(strip(words(if m.size > 0 { format!("{}  {:.0}%", m.label, part * 100.) } else { m.label.clone() }), "Stop", Message::Stop(*key)));
            let share = (part * 1000.) as u16;
            let line = |c: Color, k: u16| (k > 0).then(|| container(space()).width(iced::Length::FillPortion(k)).height(2).style(move |_| container::background(c)));
            all = all.push(row![line(ORANGE, share), line(Color::from_rgb8(0x33, 0x32, 0x2e), 1000 - share)].padding([0, 28]));
        }
        if !h.may_write(c) {
            let line = container(text("Only admins write here.").size(17).color(STONE)).height(BOTTOM).align_y(Center).padding([0, 28]);
            return all.push(line).into();
        }
        let editing = h.editing.as_ref().filter(|e| e.channel == c.id);
        let draft = h.drafts.get(&c.id);
        if editing.is_some() {
            all = all.push(strip(words("Changing your message".into()), "Cancel", Message::Never));
        } else if let Some(id) = draft.and_then(|d| d.reply) {
            let to = h.logs.get(&c.id).and_then(|l| l.msgs.get(&id));
            let name = to.map_or("a message", |m| &h.user(m.author.id).unwrap_or(&m.author).display_name);
            all = all.push(strip(words(format!("Replying to {name}")), "Cancel", Message::Never));
        }
        for (i, f) in draft.iter().flat_map(|d| &d.files).enumerate() {
            all = all.push(strip(words(format!("{}  {}", f.name, size(f.size))), "Remove", Message::Detach(i)));
        }
        let content = editing.map(|e| &e.text).or(draft.map(|d| &d.text)).unwrap_or(&h.blank);
        let (empty, busy) = (content.is_empty(), h.panel.is_some() || editing.is_some() || draft.is_some_and(|d| d.reply.is_some()));
        let input = text_editor(content)
            .placeholder(format!("Write to {}", h.name(c)))
            .on_action(Message::Write)
            .key_binding(move |k| {
                use keyboard::{Key, key::Named};
                use text_editor::{Binding, Status};
                if !matches!(k.status, Status::Focused { .. }) {
                    return None;
                }
                if let Some((i, whole)) = choosing {
                    let m = match k.key.as_ref() {
                        Key::Named(Named::Enter) if !k.modifiers.shift() && !whole => Some(Message::Name(i)),
                        Key::Named(Named::Tab) if !k.modifiers.shift() => Some(Message::Name(i)),
                        Key::Named(Named::ArrowUp) => Some(Message::NextName(false)),
                        Key::Named(Named::ArrowDown) => Some(Message::NextName(true)),
                        Key::Named(Named::Escape) => Some(Message::NoNames),
                        _ => None,
                    };
                    if let Some(m) = m {
                        return Some(Binding::Custom(m));
                    }
                }
                match k.key.as_ref() {
                    Key::Named(Named::Enter) if !k.modifiers.shift() => Some(Binding::Custom(Message::Send)),
                    Key::Named(Named::Escape) if busy => Some(Binding::Custom(Message::Never)),
                    Key::Named(Named::ArrowUp) if empty && !busy => Some(Binding::Custom(Message::EditLast)),
                    _ => Binding::from_key_press(k),
                }
            })
            .id(WRITE)
            .size(18)
            .padding([10, 0])
            .max_height(220)
            .style(|_, _| text_editor::Style { background: Color::TRANSPARENT.into(), border: Default::default(), placeholder: STONE, value: BONE, selection: VIOLET });
        let send = cut_button(if editing.is_some() { "Save" } else { "Send" }, 90., ORANGE, Message::Send);
        let attach = editing.is_none().then(|| plain(mono("Attach", 14., BONE)).padding([12, 0]).on_press(Message::Browse));
        let emoji = plain(mono("Emoji", 14., BONE)).padding([12, 0]).on_press(Message::ShowEmoji);
        let gif = editing.is_none().then(|| plain(mono("GIF", 14., BONE)).padding([12, 0]).on_press(Message::ShowGifs));
        let line = row![input, emoji, gif, attach, send].spacing(20).align_y(Center).padding(iced::Padding { top: 14., right: 14., bottom: 14., left: 28. });
        all.push(line).into()
    }

    /// Emoji and GIFs to choose from.
    fn panel<'a>(&'a self, h: &'a Home, p: &'a Panel) -> Element<'a, Message> {
        let link = |s: &'static str, m| Element::from(plain(mono(s, 14., BONE)).padding([6, 0]).on_press(m));
        let say = |s: &'a str| text(s).size(15).color(STONE);
        let field = |hint: &str, value: &str, id: &'static str, typed: fn(String) -> Message| text_input(hint, value).on_input(typed).id(id).size(17).padding([6, 0]).style(field);
        let (head, body): (Element<'a, Message>, Element<'a, Message>) = match p {
            Panel::Emoji => {
                let made = h.emojis.iter().map(|e| {
                    let name = format!(":{}:", e.name);
                    let b = plain(self.emoji(h, e, 32.)).padding(6).on_press(Message::Insert(format!("{name} ")));
                    hint(b, name)
                });
                let usual = EMOJI.iter().map(|e| plain(text(*e).size(26).shaping(Shaping::Advanced)).padding([5, 6]).on_press(Message::Insert(e.to_string())).into());
                let removable = h.emojis.iter().any(|e| h.may_remove(e));
                let head = row![say("Emoji").width(Fill), link("Add your own", Message::AddEmoji), removable.then(|| link("Remove", Message::Removing)), link("Close", Message::ClosePanel)];
                (head.spacing(20).align_y(Center).into(), Row::with_children(made.chain(usual)).wrap().into())
            }
            Panel::Removing => {
                let all = h.emojis.iter().filter(|e| h.may_remove(e)).map(|e| {
                    let line = row![self.emoji(h, e, 28.), mono(&e.name, 14., BONE)].spacing(8).align_y(Center);
                    plain(line).padding([6, 10]).on_press(Message::RemoveEmoji(e.id)).into()
                });
                let head = row![say("Click an emoji to remove it for everyone").width(Fill), link("Done", Message::Removing)];
                (head.spacing(20).align_y(Center).into(), Row::with_children(all).wrap().into())
            }
            Panel::Naming { shown, name, busy, .. } => {
                let k = 48. / shown.w.max(shown.h);
                let line = row![
                    self.moving(shown, k),
                    field("its_name", name, "emoji-name", Message::EmojiName).on_submit(Message::MakeEmoji).width(260),
                    cut_button(if *busy { "Adding" } else { "Add it" }, 110., ORANGE, Message::MakeEmoji),
                ];
                let head = row![say("Name your emoji. Everyone here can use it.").width(Fill), link("Cancel", Message::ShowEmoji)];
                (head.spacing(20).align_y(Center).into(), line.spacing(20).align_y(Center).into())
            }
            Panel::Gifs => {
                let g = &h.search;
                let what: Element<'a, Message> = match g.can {
                    Some(true) => field("Search GIFs", &g.words, "gif-words", Message::GifWords).width(Fill).into(),
                    Some(false) if h.admin() => say("GIFs sent here before. To search for more, add a free Giphy key in the dashboard, under Settings.").width(Fill).into(),
                    _ => say("GIFs sent here before").width(Fill).into(),
                };
                let head = row![what, (g.can == Some(true)).then(|| mono("Powered by GIPHY", 14., STONE)), link("Close", Message::ClosePanel)];
                let all = g.found.iter().map(|gif| {
                    let look: Element<'a, Message> = match h.pictures.get(&gif.preview()) {
                        Some(Some(p)) => self.moving(p, 90. / p.h),
                        _ => container(space()).width(120).height(90).style(|_| container::background(Color::from_rgb8(0x22, 0x21, 0x1e))).into(),
                    };
                    plain(look).padding(3).on_press(Message::SendGif(gif.clone())).into()
                });
                let more: Option<Element<'a, Message>> = match (g.loading, g.next) {
                    (true, _) => Some(mono("Loading", 14., STONE).into()),
                    (_, Some(_)) => Some(link("Show more", Message::MoreGifs)),
                    _ if g.found.is_empty() => Some(say(if g.words.trim().is_empty() { "No GIFs yet. Send one with Attach." } else { "Nothing found." }).into()),
                    _ => None,
                };
                (head.spacing(20).align_y(Center).into(), column![Row::with_children(all).wrap(), more].spacing(8).into())
            }
        };
        let body = scrollable(container(body).width(Fill).padding(iced::Padding { right: 14., ..iced::Padding::ZERO }));
        container(column![head, body].spacing(8)).max_height(300).padding(iced::Padding { top: 12., right: 28., bottom: 8., left: 28. }).into()
    }

    fn moving<'a>(&self, picture: &'a Picture, k: f32) -> Element<'a, Message> {
        Moving { picture, size: iced::Size::new(picture.w * k, picture.h * k), since: self.started, on: self.focused }.into()
    }

    /// An emoji someone made, or its name until the picture is here.
    fn emoji<'a>(&'a self, h: &'a Home, e: &'a Emoji, size: f32) -> Element<'a, Message> {
        match h.pictures.get(&format!("media/{}", e.media_id)) {
            Some(Some(p)) => {
                let k = size / p.w.max(p.h);
                container(self.moving(p, k)).center(size).into()
            }
            _ => container(mono(&e.name, 10., STONE)).center(size).clip(true).into(),
        }
    }

    /// What someone wrote, with the emoji people made as pictures, and people's names marked.
    fn words<'a>(&'a self, h: &'a Home, all: &'a str, from_admin: bool) -> Element<'a, Message> {
        let lines = pieces(all, &h.emojis, &h.users, from_admin);
        let found = lines.iter().flatten().flatten().filter(|p| !matches!(p, Piece::Text(_))).count();
        let write = |s: &'a str| text(s).size(17).color(self.ink()).shaping(Shaping::Advanced);
        if found == 0 {
            return write(all).into();
        }
        // Emoji on their own are bigger
        let alone = found <= 12 && lines.iter().flatten().flatten().all(|p| matches!(p, Piece::Emoji(_)));
        let size = if alone { 48. } else { 24. };
        let show = |p: &Piece<'a>| match *p {
            Piece::Text(s) => write(s).into(),
            Piece::Emoji(e) => hint(self.emoji(h, e, size), format!(":{}:", e.name)),
            Piece::Name(u) => {
                let (name, bg, fg) = match u {
                    Some(u) if u.id != h.s.me => (&*u.display_name, VIOLET, Color::WHITE),
                    Some(u) => (&*u.display_name, ORANGE, BLACK),
                    None => (mention::EVERYONE, ORANGE, BLACK),
                };
                let name = text(format!("@{name}")).size(17).font(bold()).color(fg).shaping(Shaping::Advanced);
                container(name).padding([0, 5]).style(move |_| container::background(bg)).into()
            }
        };
        let lines = lines.iter().map(|words| {
            let words = words.iter().map(|word| match word.as_slice() {
                [one] => show(one),
                many => Row::with_children(many.iter().map(show)).align_y(Center).into(),
            });
            // As wide as a space
            Row::with_children(words).spacing(4.5).align_y(Center).wrap().into()
        });
        Column::with_children(lines).into()
    }

    /// What can be done with a message, shown when the mouse is over it.
    fn actions<'a>(&'a self, h: &'a Home, c: &'a Channel, m: &'a Msg) -> Element<'a, Message> {
        let mine = m.author.id == h.s.me;
        let touch = !c.pins || h.admin();
        let all = [
            ("React", touch.then_some(Message::Ask(Some((m.id, Asking::React))))),
            ("Reply", h.may_write(c).then_some(Message::Reply(m.id))),
            ("Edit", (mine && touch && editable(m)).then_some(Message::Edit(m.id))),
            ("Save", m.attachment.clone().map(Message::SaveAs)),
            ("Delete", ((mine && touch) || h.admin()).then_some(Message::Ask(Some((m.id, Asking::Delete))))),
        ];
        let all = all.into_iter().filter_map(|(s, m)| Some(plain(mono(s, 14., BONE)).padding([6, 10]).on_press(m?).into()));
        container(container(Row::with_children(all)).style(|_| container::background(BLACK).border(iced::border::width(1).color(STONE)))).align_right(Fill).into()
    }

    fn message<'a>(&'a self, h: &'a Home, c: &'a Channel, m: &'a Msg, at: DateTime<Local>) -> Element<'a, Message> {
        // The list of people has the newest name and picture
        let who = h.user(m.author.id).unwrap_or(&m.author);
        let time = format!("{}{}", at.format("%-I:%M %p"), if m.edited_at.is_some() { ", edited" } else { "" });
        let mut body = column![row![wide(who.display_name.to_uppercase(), 16., self.ink()), mono(time, 14., self.faint())].spacing(12).align_y(Center)].spacing(6);
        if let Some(q) = &m.reply_to {
            let mark = container(space()).width(4).height(24).style(|_| container::background(VIOLET));
            let quote = match (&q.author, q.content.as_str()) {
                _ if q.deleted => "A deleted message".into(),
                (Some(a), "") => format!("{a}: a file"),
                (Some(a), text) => format!("{a}: {}", text.replace('\n', " ")),
                (None, text) => text.to_owned(),
            };
            body = body.push(row![mark, text(quote).color(self.faint()).shaping(Shaping::Advanced)].spacing(10).align_y(Center));
        }
        if !m.content.is_empty() {
            let words = self.words(h, &m.content, h.from_admin(m));
            let for_us = m.author.id != h.s.me && h.calls_me(m);
            body = body.push(if for_us {
                let bar = container(space()).width(4).height(Fill).style(|_| container::background(ORANGE));
                row![bar, container(words).padding([2, 0])].spacing(10).height(iced::Shrink).into()
            } else {
                words
            });
        }
        if let Some(path) = shown_picture(m) {
            let most = if m.sticker.is_some() { (160., 160.) } else { (420., 320.) };
            body = body.push(match h.pictures.get(&path) {
                Some(Some(p)) => {
                    let k = (most.0 / p.w).min(most.1 / p.h).min(1.);
                    self.moving(p, k)
                }
                _ => mono("Picture", 14., self.faint()).into(),
            });
        } else if let Some(f) = &m.attachment {
            let name = f.name.as_deref().unwrap_or("File");
            let line = row![text(format!("{name}  {}", size(f.size.unwrap_or(0)))).font(bold()).color(self.ink()).shaping(Shaping::Advanced), mono("Save", 14., self.faint())];
            body = body.push(plain(line.spacing(14).align_y(Center)).padding(0).on_press(Message::SaveAs(f.clone())));
        }
        let mine = |users: &[i64]| users.contains(&h.s.me);
        let chip = |label: Element<'a, Message>, users: &[i64], m| {
            let on = mine(users);
            let c = if on { Color::WHITE } else { self.ink() };
            let line = row![label, mono(users.len().to_string(), 14., c)].spacing(10).align_y(Center);
            under(Art::Chip { on, dark: self.dark }, plain(line).padding([4, 12]).on_press(m))
        };
        let word = |s: &'a str, users: &[i64]| text(s).size(15).color(if mine(users) { Color::WHITE } else { self.ink() }).shaping(Shaping::Advanced).into();
        if let Some(p) = &m.poll {
            let choices = p.options.iter().enumerate().map(|(i, c)| chip(word(&c.text, &c.user_ids), &c.user_ids, Message::Vote(m.id, i, !mine(&c.user_ids))));
            body = body.push(Column::with_children(choices).spacing(6));
        }
        if !m.reactions.is_empty() {
            let all = m.reactions.iter().map(|r| {
                let label = match reaction_picture(&r.emoji).map(|path| h.pictures.get(&path)) {
                    Some(Some(Some(p))) => self.moving(p, 24. / p.h),
                    Some(_) => word("Picture", &r.user_ids),
                    None => word(&r.emoji, &r.user_ids),
                };
                chip(label, &r.user_ids, Message::React(m.id, r.emoji.clone(), !mine(&r.user_ids)))
            });
            body = body.push(Row::with_children(all).spacing(6).wrap());
        }
        match h.asking.filter(|a| a.0 == m.id) {
            Some((_, Asking::React)) => {
                let all = EMOJI.iter().map(|e| plain(text(*e).size(20).shaping(Shaping::Advanced)).padding([4, 6]).on_press(Message::React(m.id, e.to_string(), true)).into());
                let close = plain(mono("Close", 14., self.faint())).padding([8, 6]).on_press(Message::Ask(None));
                let made = h.emojis.iter().map(|e| {
                    let b = plain(self.emoji(h, e, 24.)).padding([4, 6]).on_press(Message::React(m.id, format!("emo:{}", e.media_id), true));
                    hint(b, format!(":{}:", e.name))
                });
                body = body.push(Row::with_children(made.chain(all)).push(close).wrap());
            }
            Some((_, Asking::Delete)) => {
                let line = row![
                    text("Delete this message for everyone?").font(bold()).color(self.ink()),
                    cut_button("Delete it", 120., ORANGE, Message::Delete(m.id)),
                    plain(mono("Keep it", 14., self.ink())).padding([12, 0]).on_press(Message::Ask(None)),
                ];
                body = body.push(line.spacing(16).align_y(Center));
            }
            None => {}
        }
        hover(row![h.face(who, 44.), body.max_width(760)].spacing(16).width(Fill), self.actions(h, c, m))
    }

    fn call<'a>(&'a self, h: &'a Home, call: &'a Call) -> Element<'a, Message> {
        let tile = |p: &Person| -> Element<'a, Message> {
            let name = if p.me { "YOU".into() } else { p.name.to_uppercase() };
            let label = if p.talking { format!("{name}, TALKING") } else if p.muted { format!("{name}, MUTED") } else { name };
            let tile = labelled(canvas(Art::Tile { name: p.name.clone(), talking: p.talking }).width(Fill).height(Fill).into(), label, p.talking);
            if p.me {
                return tile;
            }
            // One person can be here from more than one computer
            let id = p.id.split('-').next().unwrap_or_default().to_owned();
            let loud = self.prefs.people.get(&h.loud_key(&id)).copied().unwrap_or(1.);
            let slide = options::loudness(loud, 2., BONE, move |v| Message::Set(Set::Person(id.clone(), v)), Message::Set(Set::Done { try_it: false }));
            let line = row![mono("Volume", 14., BONE), slide, mono(options::percent(loud), 14., BONE).width(44)].spacing(12).align_y(Center);
            hover(tile, container(container(line).padding([8, 14]).style(|_| container::background(BLACK))).width(Fill))
        };
        let grid = |across: usize| {
            Column::with_children(call.people.chunks(across.max(1)).map(|r| Row::with_children(r.iter().map(tile)).spacing(12).into())).spacing(12)
        };
        let stage: Element<'_, Message> = if let Some(list) = &call.picking {
            pick(list)
        } else if let Some(who) = &call.showing {
            let label = if who.me { "YOUR SCREEN".into() } else { format!("{}, SHARING", who.name.to_uppercase()) };
            // Covered by the picture as soon as the first one arrives
            let waiting = fill(BLACK, container(mono("Waiting for the picture", 14., STONE)).center(Fill));
            let screen = labelled(stack![waiting, Shader::new(Screen(self.feed.clone())).width(Fill).height(Fill)].into(), label, false);
            row![container(screen).width(iced::FillPortion(3)), grid(if call.people.len() > 5 { 2 } else { 1 }).width(iced::FillPortion(1))].spacing(12).into()
        } else {
            grid((call.people.len() as f32).sqrt().ceil() as usize).height(Fill).into()
        };
        let count = match (call.status, call.people.len()) {
            ("", 0 | 1) if call.ringing.is_some() => "Ringing".into(),
            ("", 0 | 1) if call.unanswered => "No answer".into(),
            ("", 0 | 1) => "Only you are here".into(),
            ("", n) => format!("{n} people in the call"),
            (s, _) => s.to_owned(),
        };
        let name = h.channel(call.channel).map_or("", |c| h.name(c)).to_uppercase();
        let head = row![container(wide(name, 20., Color::WHITE).wrapping(text::Wrapping::None)).width(Fill).clip(true), mono(count, 14., Color::WHITE)].spacing(20).align_y(Center).height(50);
        let ctl = |s, on: bool, m| {
            let (bg, fg) = if on { (BONE, BLACK) } else { (BLACK, BONE) };
            solid(s, bg, fg, m)
        };
        let alone = call.status.is_empty() && call.people.len() < 2 && call.ringing.is_none() && h.channel(call.channel).is_some_and(|c| c.dm);
        let controls = row![
            alone.then(|| ctl("Ring again", false, Message::Call(call.channel))),
            ctl("Mute", self.muted, Message::Mute),
            ctl(if self.prefs.noise_filter { "Noise filter on" } else { "Noise filter off" }, self.prefs.noise_filter, Message::Noise),
            ctl(if call.sharing { "Stop sharing" } else { "Share screen" }, call.sharing || call.picking.is_some(), Message::Share),
            ctl("Back to chat", false, Message::BackToChat),
            solid("Leave", ORANGE, BLACK, Message::Leave),
        ]
        .spacing(1)
        .height(BOTTOM);
        let body = column![head, stage].padding(iced::Padding { top: 0., right: 28., bottom: 20., left: 28. });
        column![fill(VIOLET, stack![canvas(Art::Crosses(0, 2)).width(Fill).height(Fill), body]), controls].into()
    }

    fn sign_in(&self) -> Element<'_, Message> {
        let g = &self.gate;
        let line = |label: &'static str, hint: &'static str, value: &str, m: fn(String) -> Message| {
            let input = text_input(hint, value).on_input(m).on_submit(Message::Enter).secure(label == "Password").id(label).size(18).padding([8, 0]).style(field);
            let rule = container(space()).width(Fill).height(2).style(|_| container::background(BONE));
            column![text(label).font(bold()).color(BONE), input, rule]
        };
        let mut who = row![line("Server", "chat.example.com", &g.server, Message::Server), line("Username", "", &g.user, Message::User), line("Password", "", &g.pass, Message::Pass)];
        if g.new {
            who = who.push(line("Invite code", "", &g.invite, Message::Invite));
        }
        let button = if g.busy { "One moment" } else if g.old_key().is_some() { "Try again" } else if g.new { "Create account" } else { "Sign in" };
        who = who.push(cut_button(button, 170., ORANGE, Message::Enter)).spacing(20).align_y(iced::Bottom);
        let other = if g.new { "I have an account" } else { "I have an invite code" };
        let mut foot = row![plain(mono(other, 14., STONE)).padding(0).on_press(Message::NewHere)].spacing(28).align_y(Center).height(22);
        if let Some(why) = &g.why {
            foot = foot.push(text(why).font(bold()).color(ORANGE));
        }
        fill(BLACK, column![canvas(Art::SignIn("Bunker")).width(Fill).height(Fill), column![who, foot].spacing(18).padding([24, 40])]).into()
    }
}

impl Gate {
    /// The key, if that is how we want to get in.
    fn old_key(&self) -> Option<&Key> {
        self.key.as_ref().filter(|_| self.pass.is_empty() && !self.new)
    }
}

impl Home {
    fn channel(&self, id: i64) -> Option<&Channel> {
        self.channels.iter().find(|c| c.id == id)
    }
    fn user(&self, id: i64) -> Option<&User> {
        self.users.iter().find(|u| u.id == id)
    }
    /// A channel's name, or the other person's in direct messages.
    fn name<'a>(&'a self, c: &'a Channel) -> &'a str {
        c.peer_id.filter(|_| c.dm).and_then(|id| self.user(id)).map_or(&c.name, |u| &u.display_name)
    }
    /// Where the pictures on screen are, the most wanted first.
    fn needed(&self) -> Vec<String> {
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
    fn know(&mut self, e: Emoji) {
        self.emojis.retain(|old| old.id != e.id);
        let i = self.emojis.partition_point(|old| old.name < e.name);
        self.emojis.insert(i, e);
    }
    fn from_admin(&self, m: &Msg) -> bool {
        self.user(m.author.id).is_some_and(|u| u.role == "admin")
    }
    /// Whether a message calls on us by name.
    fn calls_me(&self, m: &Msg) -> bool {
        self.user(self.s.me).is_some_and(|me| mention::calls(&m.content, me, self.from_admin(m)))
    }
    /// What is being typed after an @, and who that could be. `None` in the list is everyone.
    fn suggested(&self) -> Option<(String, Vec<(&str, Option<&User>)>)> {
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
        let there = |u: &&User| !u.disabled && u.id != self.s.me && !u.username.is_empty() && (!c.dm || c.peer_id == Some(u.id));
        let mut all: Vec<_> = self.users.iter().filter(there).filter_map(|u| Some((mention::fits(u, &typed)?, !u.online, u))).collect();
        all.sort_by_key(|(fit, away, _)| (*fit, *away));
        let mut all: Vec<_> = all.into_iter().take(6).map(|(.., u)| (u.username.as_str(), Some(u))).collect();
        if !c.dm && self.admin() && mention::EVERYONE.starts_with(&typed.to_lowercase()) {
            all.push((mention::EVERYONE, None));
        }
        (!all.is_empty()).then_some((typed, all))
    }
    fn may_remove(&self, e: &Emoji) -> bool {
        e.created_by == self.s.me || self.admin()
    }
    fn admin(&self) -> bool {
        self.user(self.s.me).is_some_and(|u| u.role == "admin")
    }
    fn may_write(&self, c: &Channel) -> bool {
        !c.readonly || self.admin()
    }
    /// Puts back what could not be sent, before anything written since.
    fn give_back(&mut self, channel: i64, post: Post) {
        let d = self.drafts.entry(channel).or_default();
        let since = d.text.text();
        let text = if d.text.is_empty() { post.text } else { format!("{}\n{since}", post.text).trim_start().to_owned() };
        d.text = text_editor::Content::with_text(&text);
        d.text.perform(text_editor::Action::Move(text_editor::Motion::DocumentEnd));
        d.reply = d.reply.or(post.reply);
        d.files.splice(0..0, post.files);
    }
    fn msg(&mut self, channel: i64, id: i64) -> Option<&mut Msg> {
        self.logs.get_mut(&channel)?.msgs.get_mut(&id)
    }
    /// Adds a message to a channel we have messages of. The others are fetched when they are opened.
    fn put(&mut self, m: Msg) {
        if let Some(log) = self.logs.get_mut(&m.channel_id) {
            log.msgs.entry(m.id).or_insert(m);
            if !log.back && log.msgs.len() >= 2 * KEPT {
                log.trim();
            }
        }
    }
    /// Someone's own picture, or the drawn one.
    fn face(&self, u: &User, size: f32) -> Element<'static, Message> {
        match face_path(u).and_then(|path| self.pictures.get(&path)) {
            Some(Some(p)) => image(p.still()).width(size).height(size).content_fit(iced::ContentFit::Cover).into(),
            _ => canvas(Art::Face(u.display_name.clone())).width(size).height(size).into(),
        }
    }
}

// Pictures, by their address on the server

fn face_path(u: &User) -> Option<String> {
    // The time is only there to fetch a new picture when it changes
    u.avatar_at.map(|at| format!("users/{}/avatar?{at}", u.id))
}
fn shown_picture(m: &Msg) -> Option<String> {
    let sticker = m.sticker.as_ref().and_then(|s| s.media_id.as_ref());
    let file = m.attachment.as_ref().filter(|f| f.mime.as_deref().is_some_and(|t| t.starts_with("image/")) && f.size.is_some_and(|s| s <= net::PICTURE_BYTES));
    sticker.or(file.map(|f| &f.id)).map(|id| format!("media/{id}"))
}
fn reaction_picture(emoji: &str) -> Option<String> {
    emoji.strip_prefix("gif:").or(emoji.strip_prefix("stk:")).or(emoji.strip_prefix("emo:")).map(|id| format!("media/{id}"))
}

/// The most memory a picture may take while it is unpacked: a small file can claim to be an enormous one.
const ROOM: u64 = 256 << 20;
const FACE_ROOM: u64 = 16 << 20;

/// Unpacks a picture and shrinks it to what is ever shown.
fn decode(bytes: &[u8], room: u64) -> Option<Picture> {
    use ::image::{DynamicImage, ImageDecoder, ImageReader, Limits};
    // Big ones wait for each other
    static BIG: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let reader = || ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format().ok();
    let (w, h) = reader()?.into_dimensions().ok()?;
    let size = u64::from(w) * u64::from(h) * 4;
    if size > room {
        return None;
    }
    let _turn = (size > FACE_ROOM).then(|| BIG.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
    let mut r = reader()?;
    let mut limits = Limits::default();
    (limits.max_image_width, limits.max_image_height, limits.max_alloc) = (Some(16_000), Some(16_000), Some(room));
    r.limits(limits.clone());
    if r.format() == Some(::image::ImageFormat::Gif)
        && let Some(p) = decode_moving(bytes, limits)
    {
        return Some(p);
    }
    let mut decoder = r.into_decoder().ok()?;
    // The library itself does not hold what it gives us against the limit
    if decoder.total_bytes() > room {
        return None;
    }
    let turn = decoder.orientation().ok()?;
    let mut all = DynamicImage::from_decoder(decoder).ok()?;
    all.apply_orientation(turn);
    let most = (840, 640);
    if all.width() > most.0 || all.height() > most.1 {
        all = all.thumbnail(most.0, most.1);
    }
    let (w, h) = (all.width(), all.height());
    Some(Picture { frames: vec![(image::Handle::from_rgba(w, h, all.into_rgba8().into_raw()), 0)], w: w as f32, h: h as f32 })
}

/// Unpacks a GIF. A long one keeps fewer frames, so it takes a limited amount of memory.
fn decode_moving(bytes: &[u8], limits: ::image::Limits) -> Option<Picture> {
    use ::image::{AnimationDecoder, ImageDecoder, codecs::gif::GifDecoder, imageops::thumbnail};
    const MOST: usize = 20 << 20;
    let mut d = GifDecoder::new(std::io::Cursor::new(bytes)).ok()?;
    d.set_limits(limits).ok()?;
    let (w, h) = d.dimensions();
    let k = (420. / w as f32).min(320. / h as f32).min(1.);
    let (tw, th) = (((w as f32 * k) as u32).max(1), ((h as f32 * k) as u32).max(1));
    // A small file can also claim to have endless enormous frames
    let most = (600_000_000 / (u64::from(w) * u64::from(h)).max(1)).max(1) as usize;
    let mut kept: Vec<(Vec<u8>, u32)> = vec![];
    let mut every = 1;
    for (i, f) in d.into_frames().take(most).map_while(Result::ok).enumerate() {
        let (n, per) = f.delay().numer_denom_ms();
        // As browsers do: no time at all means a tenth of a second
        let ms = Some(n / per.max(1)).filter(|ms| *ms > 10).unwrap_or(100);
        if i % every != 0 {
            kept.last_mut()?.1 += ms;
            continue;
        }
        let f = f.into_buffer();
        kept.push((if (tw, th) == (w, h) { f } else { thumbnail(&f, tw, th) }.into_raw(), ms));
        if kept.len() * kept[0].0.len() > MOST && kept.len() > 1 {
            // Every second frame goes, and the one before it is shown for longer
            every *= 2;
            kept = kept.chunks_mut(2).map(|two| (std::mem::take(&mut two[0].0), two.iter().map(|f| f.1).sum())).collect();
        }
    }
    let mut end = 0;
    let frames: Vec<_> = kept
        .into_iter()
        .map(|(f, ms)| {
            end += ms;
            (image::Handle::from_rgba(tw, th, f), end)
        })
        .collect();
    (!frames.is_empty()).then_some(Picture { frames, w: tw as f32, h: th as f32 })
}

/// A picture from this computer: its file, and what it shows.
fn read_picture(path: &std::path::Path) -> Result<(Vec<u8>, Picture), String> {
    let wrong = |_| "Can't read that picture.".to_owned();
    if std::fs::metadata(path).map_err(wrong)?.len() > net::PICTURE_BYTES {
        return Err("That picture is too big. Use one under 16 MB.".into());
    }
    let bytes = std::fs::read(path).map_err(wrong)?;
    let shown = decode(&bytes, ROOM).ok_or("That is not a picture this app knows. Use PNG, JPEG, WebP or GIF.")?;
    Ok((bytes, shown))
}

fn drawn(p: &Picture) -> Option<::image::DynamicImage> {
    let image::Handle::Rgba { width, height, pixels, .. } = p.still() else { return None };
    ::image::RgbaImage::from_raw(width, height, pixels.to_vec()).map(Into::into)
}

/// The middle of any picture, as a small square. It is drawn anew, which also leaves out where a photo was taken.
fn new_face(path: &std::path::Path) -> Result<(Vec<u8>, Picture), String> {
    use ::image::{DynamicImage, ImageFormat};
    let wrong = || "Can't read that picture.".to_owned();
    let all = drawn(&read_picture(path)?.1).ok_or_else(wrong)?;
    let (w, h) = (all.width(), all.height());
    let side = w.min(h);
    let clear = all.as_rgba8().is_some_and(|i| i.pixels().any(|p| p.0[3] < 255));
    // The server takes 200 KB. At these sizes even the worst picture is smaller.
    let most = if clear { 224 } else { 256 };
    let mut small = all.crop_imm((w - side) / 2, (h - side) / 2, side, side);
    if side > most {
        small = small.thumbnail_exact(most, most);
    }
    let side = side.min(most);
    let shown = Picture { frames: vec![(image::Handle::from_rgba(side, side, small.to_rgba8().into_raw()), 0)], w: side as f32, h: side as f32 };
    if !clear {
        small = DynamicImage::from(small.into_rgb8());
    }
    let mut bytes = vec![];
    small.write_to(&mut std::io::Cursor::new(&mut bytes), ImageFormat::Png).map_err(|_| wrong())?;
    Ok((bytes, shown))
}

/// Makes any picture small enough for an emoji, and suggests a name.
fn new_emoji(path: &std::path::Path) -> Result<(Vec<u8>, Picture, String), String> {
    use ::image::ImageFormat;
    const MOST: usize = 256 << 10;
    let wrong = || "Can't read that picture.".to_owned();
    let (mut bytes, shown) = read_picture(path)?;
    if shown.moves() {
        if bytes.len() > MOST {
            return Err("A moving emoji can be 256 KB at most.".into());
        }
    } else {
        // Drawn anew at the size it is needed. That also leaves out where a photo was taken.
        let all = drawn(&shown).ok_or_else(wrong)?;
        let small = if all.width() > 128 || all.height() > 128 { all.thumbnail(128, 128) } else { all };
        bytes.clear();
        small.write_to(&mut std::io::Cursor::new(&mut bytes), ImageFormat::Png).map_err(|_| wrong())?;
    }
    let name = emoji_name(&path.file_stem().unwrap_or_default().to_string_lossy());
    Ok((bytes, shown, name))
}

// Words

/// What an emoji can be called.
fn emoji_name(typed: &str) -> String {
    let all = typed.trim().chars().map(|c| if matches!(c, ' ' | '-') { '_' } else { c.to_ascii_lowercase() });
    all.filter(|c| c.is_ascii_alphanumeric() || *c == '_').take(32).collect()
}

#[derive(Clone, Copy, Debug)]
enum Piece<'a> {
    Text(&'a str),
    Emoji(&'a Emoji),
    /// Someone's name after an @, or everyone.
    Name(Option<&'a User>),
}

/// Takes a text apart into lines, words, and the emoji and names in them.
fn pieces<'a>(all: &'a str, emojis: &'a [Emoji], users: &'a [User], from_admin: bool) -> Vec<Vec<Vec<Piece<'a>>>> {
    let word = |w: &'a str| {
        let (mut out, mut rest, mut from) = (vec![], w, 0);
        while let Some(i) = rest[from..].find(':').map(|i| i + from) {
            let Some(len) = rest[i + 1..].find(':') else { break };
            let name = &rest[i + 1..i + 1 + len];
            match emojis.iter().find(|e| e.name.eq_ignore_ascii_case(name)) {
                Some(e) => {
                    if i > 0 {
                        out.push(Piece::Text(&rest[..i]));
                    }
                    out.push(Piece::Emoji(e));
                    (rest, from) = (&rest[i + len + 2..], 0);
                }
                // The second colon may start a name of its own
                None => from = i + 1,
            }
        }
        if !rest.is_empty() || out.is_empty() {
            out.push(Piece::Text(rest));
        }
        out
    };
    let find = |name: &str| users.iter().find(|u| u.username.eq_ignore_ascii_case(name));
    let known = |name: &str| find(name).is_some() || (from_admin && name.eq_ignore_ascii_case(mention::EVERYONE));
    let named = |p: Piece<'a>| {
        let Piece::Text(s) = p else { return vec![p] };
        let (mut out, mut last) = (vec![], 0);
        for (at, name) in mention::names(s, known) {
            if at.start > last {
                out.push(Piece::Text(&s[last..at.start]));
            }
            out.push(Piece::Name(find(name)));
            last = at.end;
        }
        if last < s.len() || out.is_empty() {
            out.push(Piece::Text(&s[last..]));
        }
        out
    };
    let word = |w| word(w).into_iter().flat_map(named).collect();
    all.split('\n').map(|line| line.split(' ').map(word).collect()).collect()
}

/// What was written, as the server takes it.
fn written(c: &text_editor::Content) -> String {
    let all = c.text().replace("\r\n", "\n").replace('\r', "\n");
    all.trim().chars().filter(|c| !c.is_control() || matches!(c, '\n' | '\t')).collect()
}
fn editable(m: &Msg) -> bool {
    m.poll.is_none() && m.sticker.is_none()
}
fn when(ms: i64) -> DateTime<Local> {
    DateTime::from_timestamp_millis(ms).unwrap_or_default().with_timezone(&Local)
}
fn day_name(day: NaiveDate, today: NaiveDate) -> String {
    match (today - day).num_days() {
        0 => "Today".into(),
        1 => "Yesterday".into(),
        2..7 => day.format("%A").to_string(),
        _ => day.format("%B %-d, %Y").to_string(),
    }
}
fn size(bytes: u64) -> String {
    match bytes {
        0..1024 => format!("{bytes} bytes"),
        1024..1_048_576 => format!("{} KB", bytes / 1024),
        _ => format!("{:.1} MB", bytes as f64 / 1_048_576.),
    }
}

// Small building blocks

fn bold() -> Font {
    Font { weight: iced::font::Weight::Bold, ..TEXT }
}
fn wide<'a>(s: impl text::IntoFragment<'a>, size: f32, c: Color) -> iced::widget::Text<'a> {
    text(s).font(WIDE).size(size).color(c).shaping(Shaping::Advanced)
}
fn mono<'a>(s: impl text::IntoFragment<'a>, size: f32, c: Color) -> iced::widget::Text<'a> {
    text(s).font(MONO).size(size).color(c)
}
fn fill<'a>(c: Color, e: impl Into<Element<'a, Message>>) -> container::Container<'a, Message> {
    container(e).width(Fill).height(Fill).style(move |_| container::background(c))
}
/// Puts artwork behind something, at exactly its size.
fn under<'a>(art: Art, e: impl Into<Element<'a, Message>>) -> Element<'a, Message> {
    Stack::with_children([e.into()]).push_under(canvas(art).width(Fill).height(Fill)).into()
}
fn labelled<'a>(e: Element<'a, Message>, label: String, light: bool) -> Element<'a, Message> {
    let tag = container(wide(label, 17., if light { BLACK } else { BONE })).padding(iced::Padding { top: 7., right: 22., bottom: 7., left: 14. });
    stack![e, container(under(Art::Label { light }, tag)).width(Fill).height(Fill).align_y(iced::Bottom)].into()
}
/// Shows a name while the mouse is over something.
fn hint<'a>(e: impl Into<Element<'a, Message>>, name: String) -> Element<'a, Message> {
    let name = container(mono(name, 14., BONE)).padding([4, 8]).style(|_| container::background(BLACK).border(iced::border::width(1).color(STONE)));
    tooltip(e, name, tooltip::Position::Top).into()
}
fn plain<'a>(e: impl Into<Element<'a, Message>>) -> button::Button<'a, Message> {
    button(e).style(|_, _| button::Style::default())
}
fn solid(s: &'static str, bg: Color, fg: Color, m: Message) -> Element<'static, Message> {
    button(container(mono(s, 16., fg)).center(Fill)).width(Fill).height(Fill).on_press(m).style(move |_, _| button::Style { background: Some(bg.into()), ..Default::default() }).into()
}
fn bar(s: &'static str, c: Color, m: Message) -> Element<'static, Message> {
    plain(container(mono(s, 14., c)).center_y(Fill)).height(Fill).padding([0, 20]).on_press(m).into()
}
fn cut_button(label: &'static str, width: f32, color: Color, press: Message) -> Element<'static, Message> {
    canvas(CutButton { label, color, press }).width(width).height(44).into()
}
fn field(_: &Theme, _: text_input::Status) -> text_input::Style {
    text_input::Style { background: Color::TRANSPARENT.into(), border: Default::default(), icon: BONE, placeholder: STONE, value: BONE, selection: VIOLET }
}
fn pick(list: &[(String, Pick)]) -> Element<'_, Message> {
    let rows = list.iter().map(|(name, p)| {
        let kind = if matches!(p, Pick::Window(_)) { "Window" } else { "Screen" };
        let line = row![mono(kind, 14., STONE).width(80), text(name).font(bold()).color(BONE).shaping(Shaping::Advanced).wrapping(text::Wrapping::None)].align_y(Center);
        button(line).width(Fill).padding([12, 20]).clip(true).on_press(Message::Pick(Some(p.clone()))).style(|_, s| button::Style {
            background: (s == button::Status::Hovered).then_some(VIOLET.into()),
            ..Default::default()
        }).into()
    });
    let head = row![wide("SHARE WHAT?", 23., BONE), space::horizontal(), cut_button("Cancel", 110., BONE, Message::Pick(None))].align_y(Center).padding(20);
    fill(BLACK, column![head, scrollable(Column::with_children(rows)).width(Fill).height(Fill)]).into()
}

fn capture(ms: u64) -> Task<Message> {
    Task::perform(tokio::time::sleep(Duration::from_millis(ms)), |_| Message::Capture)
}

fn save(path: &str, s: &window::Screenshot) -> Result<(), Box<dyn std::error::Error>> {
    let mut e = png::Encoder::new(std::io::BufWriter::new(std::fs::File::create(path)?), s.size.width, s.size.height);
    e.set_color(png::ColorType::Rgba);
    e.set_depth(png::BitDepth::Eight);
    e.write_header()?.write_image_data(&s.rgba)?;
    Ok(())
}

/// For the window and the taskbar. The program's file has its own, in more sizes.
fn icon() -> Option<window::Icon> {
    let p = ::image::load_from_memory(include_bytes!("../icon/window.png")).ok()?.into_rgba8();
    let (w, h) = p.dimensions();
    window::icon::from_rgba(p.into_raw(), w, h).ok()
}

fn main() -> iced::Result {
    // More than one part of the app speaks TLS, and they have to agree on how
    let _ = rustls::crypto::ring::default_provider().install_default();
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(i) = args.iter().position(|a| a == "--guest") {
        guest(&args, &args[i + 1..]);
        return Ok(());
    }
    let end = iced::application(App::new, App::update, App::view)
        .title(App::title)
        .theme(|_: &App| Theme::Light)
        .subscription(App::subscription)
        .font(include_bytes!("../fonts/wide.ttf"))
        .font(include_bytes!("../fonts/text.ttf"))
        .font(include_bytes!("../fonts/text-bold.ttf"))
        .font(include_bytes!("../fonts/mono.ttf"))
        .default_font(TEXT)
        .window(window::Settings { size: (1280., 800.).into(), icon: icon(), ..Default::default() })
        .run();
    voice::finish();
    end
}

/// Someone to have a call with, for trying things out alone.
#[tokio::main]
async fn guest(args: &[String], how: &[String]) {
    let after = |flag: &str| args.iter().position(|a| a == flag).and_then(|i| args.get(i + 1)).cloned().unwrap_or_default();
    let secs = how.first().and_then(|s| s.parse().ok()).unwrap_or(60);
    let s = net::enter(after("--server"), after("--user"), std::env::var("CHAT_PASSWORD").unwrap_or_default(), None).await.expect("sign in");
    let (line, news) = s.live();
    tokio::spawn(iced::futures::StreamExt::for_each(news, async |_| {}));
    let room = s.clone().channels().await.expect("list the channels").0.into_iter().find(|c| c.kind == "voice").expect("a voice channel").id;
    let pass = s.clone().pass(room).await.expect("get a pass");
    let feed = Arc::<Feed>::default();
    feed.watch(true);
    let (call, mut events) = voice::join(pass.url, pass.token, Audio::Silent, feed.clone());
    line.voice(Some(room), false, false);
    if how.iter().any(|a| a == "share") {
        call.send(Command::Share(Some(Pick::Test)));
    }
    let until = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < until {
        while let Ok(e) = events.try_recv() {
            println!("{e:?}");
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    println!("{} frames arrived", feed.arrived.load(std::sync::atomic::Ordering::Relaxed));
    drop(call);
    s.sign_out().await;
    voice::finish();
}

#[cfg(test)]
mod tests;
