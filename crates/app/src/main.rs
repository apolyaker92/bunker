//! The desktop client.
//!
//! `bunker`                             opens the window
//! `bunker --server <address> --user <name>`   fills in the sign-in screen
//! `bunker --shot <view> <png>`         saves a picture of a view (signin, register, chat, dark, desk, call, share)
//!                                      `update` gets the new version, if the server has one
//! `bunker --guest <seconds> [share]`   joins the first voice channel without a window, sending a tone;
//!                                      `share` adds moving test frames
//!
//! `--silent` sends a tone instead of the microphone and plays nothing. `--shot` and `--guest` always do that.
//! With `CHAT_PASSWORD` in the environment, the sign-in is done by itself. That is for tests.

// Otherwise Windows opens a console next to it
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod art;
mod denoise;
mod desk;
mod glyphs;
mod keep;
mod mention;
mod message;
mod moving;
mod net;
mod options;
mod picture;
mod prefs;
mod renew;
mod sound;
mod state;
#[cfg(test)]
mod tests;
mod trial;
mod update;
mod video;
mod view;
mod voice;
mod words;

use art::{Art, BLACK, BONE, CutButton, MONO, ORANGE, STONE, TEXT, VIOLET, WIDE};
use chrono::{DateTime, Local, NaiveDate};
use iced::widget::text::Shaping;
use iced::widget::{
    Column, Row, Shader, Stack, button, canvas, container, hover, image, operation, row, scrollable, space, stack,
    text, text_editor, text_input, tooltip,
};
use iced::{Center, Color, Element, Fill, Font, Subscription, Task, Theme, event, keyboard, task, window};
use keep::{Keep, Key};
use message::{Message, Part};
use moving::Moving;
use net::{
    Answer, Attached, Channel, Emoji, Fail, Gif, Gifs, Group, Line, Live, Msg, Page, Pass, Post, Session, Step, User,
};
use options::Set;
use picture::*;
use prefs::{Hear, Prefs};
use renew::{Renew, Renewal};
use sound::Cue;
use state::*;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use video::{Feed, Screen};
use view::parts::*;
use voice::{Audio, Command, Event, Person, Pick};
use words::*;

#[derive(Clone, Copy, PartialEq, Debug)]
enum View {
    Chat,
    Call,
    Desk,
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
    devices: [Vec<(String, String)>; 2],
    ring: Option<Ring>,
    /// Whose calls we did not want, and since when.
    not_now: HashMap<i64, Instant>,
    feed: Arc<Feed>,
    started: Instant,
    /// The window is the one in use. Pictures only move then.
    focused: bool,
    /// Our folder, if we were installed.
    installed: Option<PathBuf>,
    /// `--shot`: the view and the file.
    shot: Option<(String, String)>,
    #[cfg(test)]
    cues: Vec<Cue>,
}

const LOG: &str = "log";

const WRITE: &str = "write";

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
        let mut take = |flag: &str| {
            let i = args.iter().position(|a| a == flag).filter(|i| i + 1 < args.len())?;
            args.remove(i);
            Some(args.remove(i))
        };
        let gate = Gate {
            server: take("--server").unwrap_or_default(),
            user: take("--user").unwrap_or_default(),
            pass: pass.unwrap_or_default(),
            ..Default::default()
        };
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
            audio: if silent || shot.is_some() {
                Audio::Silent
            } else {
                Audio::Devices
            },
            prefs: Prefs::default(),
            keep: Keep::Nowhere,
            devices: Default::default(),
            ring: None,
            not_now: HashMap::new(),
            feed: Arc::default(),
            started: Instant::now(),
            focused: true,
            installed: renew::installed(),
            shot,
            #[cfg(test)]
            cues: vec![],
        };
        let task = match app.shot.as_ref().map(|s| s.0.as_str()) {
            Some(view @ ("signin" | "register")) => {
                app.gate.new = view == "register";
                app.gate.pass.clear();
                trial::capture(1500)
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

    fn ask<T: Send + 'static>(
        &self,
        what: impl Future<Output = T> + Send + 'static,
        answer: impl Fn(T) -> Message + Send + 'static,
    ) -> Task<Message> {
        let visit = self.visit;
        Task::perform(what, move |a| Message::For(visit, Box::new(answer(a))))
    }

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

    fn report(&self) {
        if let Some(h) = &self.home {
            let call = self.call.as_ref().filter(|c| c.status.is_empty());
            h.line
                .voice(call.map(|c| c.channel), self.muted, call.is_some_and(|c| c.sharing));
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
        if f.signed_out {
            self.sign_out(Some(f.why))
        } else {
            self.note = Some(f.why)
        }
    }

    fn subscription(&self) -> Subscription<Message> {
        let keys = keyboard::listen().filter_map(|e| match e {
            keyboard::Event::KeyPressed {
                key: keyboard::Key::Named(keyboard::key::Named::Tab),
                modifiers,
                ..
            } => Some(Message::Tab(modifiers.shift())),
            _ => None,
        });
        let dropped = event::listen_with(|e, _, _| match e {
            iced::Event::Window(window::Event::FileDropped(path)) => Some(Message::Dropped(path)),
            iced::Event::Window(window::Event::Focused) => Some(Message::Focused(true)),
            iced::Event::Window(window::Event::Unfocused) => Some(Message::Focused(false)),
            _ => None,
        });
        let video = self.view == View::Call && self.call.as_ref().is_some_and(|c| c.showing.is_some());
        let redraw = if video {
            Subscription::run_with(video::Watched(self.feed.clone()), video::Watched::news).map(|()| Message::Frame)
        } else {
            Subscription::none()
        };
        let rings = if self.rings() {
            iced::time::every(Duration::from_millis(2400)).map(|_| Message::Ringing)
        } else {
            Subscription::none()
        };
        Subscription::batch([keys, dropped, redraw, rings])
    }
}

fn icon() -> Option<window::Icon> {
    let p = ::image::load_from_memory(include_bytes!("../icon/window.png"))
        .ok()?
        .into_rgba8();
    let (w, h) = p.dimensions();
    window::icon::from_rgba(p.into_raw(), w, h).ok()
}

fn main() -> iced::Result {
    // More than one part of the app speaks TLS, and they have to agree on how
    let _ = rustls::crypto::ring::default_provider().install_default();
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(i) = args.iter().position(|a| a == "--guest") {
        trial::guest(&args, &args[i + 1..]);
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
        .window(window::Settings {
            size: (1280., 800.).into(),
            icon: icon(),
            ..Default::default()
        })
        .run();
    voice::finish();
    end
}
