//! The real app against a real server: both run in this process, and the server listens on loopback
//! with an empty database. What the app does is driven through its interface where that matters.

mod calls;
mod chat;
mod dashboard;
mod looks;
mod pictures;
mod renewal;
mod signing_in;

use super::*;
use iced::futures::StreamExt;
use iced_test::runtime::{Action, task};
use std::rc::Rc;
use tokio::runtime::Runtime;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

const INVITE: &str = "invite-code-for-tests";

/// The app of one person. Its background work goes on by itself and leaves what it has to say in `news`.
struct Person {
    app: App,
    jobs: UnboundedSender<Action<Message>>,
    news: UnboundedReceiver<Action<Message>>,
    rt: Rc<Runtime>,
}

impl Person {
    fn at(rt: &Rc<Runtime>, server: &str) -> Self {
        let (app, _) = App::start(vec!["--silent".into(), "--server".into(), server.into()], None);
        let (jobs, news) = unbounded_channel();
        Self {
            app,
            jobs,
            news,
            rt: rt.clone(),
        }
    }
    fn joins(rt: &Rc<Runtime>, server: &str, name: &str) -> Self {
        let mut p = Self::at(rt, server);
        p.click("I have an invite code");
        for m in [
            Message::User(name.into()),
            Message::Pass("correct horse".into()),
            Message::Invite(INVITE.into()),
            Message::Enter,
        ] {
            p.does(m);
        }
        p.until("the channels are there", |a| {
            a.home
                .as_ref()
                .is_some_and(|h| h.now.is_some_and(|id| h.logs[&id].fresh) && !h.users.is_empty())
        });
        p
    }
    fn does(&mut self, m: Message) {
        let rt = self.rt.clone();
        let _inside = rt.enter();
        if let Some(mut job) = task::into_stream(self.app.update(m)) {
            let out = self.jobs.clone();
            rt.spawn(async move {
                while let Some(a) = job.next().await {
                    if out.send(a).is_err() {
                        return;
                    }
                }
            });
        }
    }
    fn uses(&mut self, f: impl FnOnce(&mut iced_test::Simulator<'_, Message>)) {
        let mut ui = iced_test::simulator(self.app.view());
        f(&mut ui);
        let sent: Vec<_> = ui.into_messages().collect();
        for m in sent {
            self.does(m);
        }
    }
    fn click(&mut self, what: &str) {
        self.uses(|ui| drop(ui.click(what).unwrap_or_else(|_| panic!("nothing says {what:?}"))));
    }
    fn sees(&mut self, what: &str) -> bool {
        iced_test::simulator(self.app.view()).find(what).is_ok()
    }
    fn says(&mut self, text: &str) {
        self.writes(text);
        self.does(Message::Send);
    }
    fn writes(&mut self, text: &str) {
        self.does(Message::Write(text_editor::Action::SelectAll));
        self.does(Message::Write(text_editor::Action::Edit(text_editor::Edit::Paste(
            Arc::new(text.into()),
        ))));
    }
    fn number(&self, text: &str) -> i64 {
        let h = self.home();
        h.logs[&h.now.unwrap()]
            .msgs
            .values()
            .find(|m| m.content == text)
            .unwrap_or_else(|| panic!("no message says {text:?}"))
            .id
    }
    /// Lets the background work go on until something is true.
    fn until(&mut self, what: &str, f: impl Fn(&App) -> bool) {
        let end = Instant::now() + Duration::from_secs(15);
        while !f(&self.app) {
            assert!(
                Instant::now() < end,
                "never happened: {what}. Note: {:?}, sign-in: {:?}",
                self.app.note,
                self.app.gate.why
            );
            let next = self
                .rt
                .clone()
                .block_on(async { tokio::time::timeout(Duration::from_millis(20), self.news.recv()).await });
            if let Ok(Some(Action::Output(m))) = next {
                self.does(m);
            }
        }
    }
    fn home(&self) -> &Home {
        self.app.home.as_ref().unwrap()
    }
    fn texts(&self) -> Vec<&str> {
        texts(&self.app)
    }
}

/// The secret key and the public one that the app trusts in tests.
pub fn update_keys() -> &'static (String, String) {
    static KEYS: std::sync::OnceLock<(String, String)> = std::sync::OnceLock::new();
    KEYS.get_or_init(|| {
        let key = bunker_update::new_key().unwrap();
        let public = bunker_update::public(&key).unwrap();
        (key, public)
    })
}

fn texts(a: &App) -> Vec<&str> {
    let Some(h) = &a.home else { return vec![] };
    h.now
        .and_then(|id| h.logs.get(&id))
        .map_or(vec![], |l| l.msgs.values().map(|m| m.content.as_str()).collect())
}

thread_local!(static FILES: std::cell::RefCell<PathBuf> = const { std::cell::RefCell::new(PathBuf::new()) });

fn server(voice: Option<bunker_server::voice::VoiceConfig>) -> (Rc<Runtime>, String) {
    let rt = Rc::new(Runtime::new().unwrap());
    let listener = rt.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).unwrap();
    let at = listener.local_addr().unwrap().to_string();
    // What people send is removed when the test's thread ends, after the runtime
    thread_local!(static SENT: std::cell::RefCell<Option<Folder>> = const { std::cell::RefCell::new(None) });
    let folder = Folder::new(&format!("server-{}", listener.local_addr().unwrap().port()));
    let files = folder.0.clone();
    FILES.set(files.clone());
    SENT.set(Some(folder));
    rt.spawn(async move {
        bunker_server::serve_in_memory(listener, INVITE, voice, files)
            .await
            .unwrap()
    });
    (rt, at)
}

struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("bunker-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
    fn file(&self, name: &str, what: &[u8]) -> PathBuf {
        let path = self.0.join(name);
        std::fs::write(&path, what).unwrap();
        path
    }
    fn names(&self) -> Vec<String> {
        let mut all: Vec<_> = std::fs::read_dir(&self.0)
            .unwrap()
            .map(|f| f.unwrap().file_name().into_string().unwrap())
            .collect();
        all.sort();
        all
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn messages(a: &App) -> Vec<&Msg> {
    let h = a.home.as_ref().unwrap();
    h.logs[&h.now.unwrap()].msgs.values().collect()
}

fn gif(w: u32, h: u32, times: &[u32]) -> Vec<u8> {
    use ::image::{Delay, Frame, Rgba, RgbaImage, codecs::gif::GifEncoder};
    let mut out = vec![];
    let frames = times.iter().enumerate().map(|(i, ms)| {
        let c = if i % 2 == 0 {
            Rgba([255, 77, 0, 255])
        } else {
            Rgba([61, 26, 255, 255])
        };
        Frame::from_parts(RgbaImage::from_pixel(w, h, c), 0, 0, Delay::from_numer_denom_ms(*ms, 1))
    });
    GifEncoder::new_with_speed(&mut out, 30).encode_frames(frames).unwrap();
    out
}

fn in_call(rt: &Rc<Runtime>, at: &str) -> Person {
    let mut p = Person::joins(rt, at, "ann");
    let room = p.home().channels.iter().find(|c| c.kind == "voice").unwrap().id;
    p.does(Message::Join(room));
    let who = |name: &str, me| voice::Person {
        id: name.into(),
        name: name.into(),
        me,
        talking: !me,
        muted: false,
    };
    for e in [Event::Joined, Event::People(vec![who("Ben", false), who("Ann", true)])] {
        p.does(Message::Voice(p.app.calls, e));
    }
    p
}
