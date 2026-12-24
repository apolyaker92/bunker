//! The real app against a real server: both run in this process, and the server listens on loopback
//! with an empty database. What the app does is driven through its interface where that matters.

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
        Self { app, jobs, news, rt: rt.clone() }
    }
    fn joins(rt: &Rc<Runtime>, server: &str, name: &str) -> Self {
        let mut p = Self::at(rt, server);
        p.click("I have an invite code");
        for m in [Message::User(name.into()), Message::Pass("correct horse".into()), Message::Invite(INVITE.into()), Message::Enter] {
            p.does(m);
        }
        p.until("the channels are there", |a| a.home.as_ref().is_some_and(|h| h.now.is_some_and(|id| h.logs[&id].fresh) && !h.users.is_empty()));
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
    /// Uses the interface as it is now.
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
    /// Replaces what is in the box.
    fn writes(&mut self, text: &str) {
        self.does(Message::Write(text_editor::Action::SelectAll));
        self.does(Message::Write(text_editor::Action::Edit(text_editor::Edit::Paste(Arc::new(text.into())))));
    }
    /// The number of the message that says this.
    fn number(&self, text: &str) -> i64 {
        let h = self.home();
        h.logs[&h.now.unwrap()].msgs.values().find(|m| m.content == text).unwrap_or_else(|| panic!("no message says {text:?}")).id
    }
    /// Lets the background work go on until something is true.
    fn until(&mut self, what: &str, f: impl Fn(&App) -> bool) {
        let end = Instant::now() + Duration::from_secs(15);
        while !f(&self.app) {
            assert!(Instant::now() < end, "never happened: {what}. Note: {:?}, sign-in: {:?}", self.app.note, self.app.gate.why);
            let next = self.rt.clone().block_on(async { tokio::time::timeout(Duration::from_millis(20), self.news.recv()).await });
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

fn texts(a: &App) -> Vec<&str> {
    let Some(h) = &a.home else { return vec![] };
    h.now.and_then(|id| h.logs.get(&id)).map_or(vec![], |l| l.msgs.values().map(|m| m.content.as_str()).collect())
}

fn server(voice: Option<bunker_server::voice::VoiceConfig>) -> (Rc<Runtime>, String) {
    let rt = Rc::new(Runtime::new().unwrap());
    let listener = rt.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).unwrap();
    let at = listener.local_addr().unwrap().to_string();
    // What people send is removed when the test's thread ends, after the runtime
    thread_local!(static SENT: std::cell::RefCell<Option<Folder>> = const { std::cell::RefCell::new(None) });
    let folder = Folder::new(&format!("server-{}", listener.local_addr().unwrap().port()));
    let files = folder.0.clone();
    SENT.set(Some(folder));
    rt.spawn(async move { bunker_server::serve_in_memory(listener, INVITE, voice, files).await.unwrap() });
    (rt, at)
}

#[test]
fn two_people_talk() {
    let (rt, at) = server(None);
    let mut ann = Person::joins(&rt, &at, "ann");
    let mut ben = Person::joins(&rt, &at, "ben");
    ann.until("Ann hears of Ben", |a| a.home.as_ref().unwrap().users.iter().any(|u| u.display_name == "ben" && u.online));
    assert!(ann.app.gate.pass.is_empty(), "the password is forgotten after signing in");

    // Typed into the box as someone would, and shown as typed
    ann.uses(|ui| {
        ui.click(iced_test::selector::id(WRITE)).unwrap();
        ui.typewrite("é");
    });
    ann.says("  日本 👩‍🚀 <b>hi</b> ");
    assert!(ann.home().drafts.is_empty());
    ann.says("   ");
    ben.until("Ben gets it", |a| texts(a) == ["日本 👩‍🚀 <b>hi</b>"]);
    ann.until("Ann sees it once", |a| texts(a).len() == 1);
    assert!(ben.sees("日本 👩‍🚀 <b>hi</b>") && ben.sees("ANN") && ben.sees("TODAY"));

    // Direct messages: started from the list of people, unread until opened
    ben.does(Message::People);
    ben.click("ann");
    ben.until("the conversation is open", |a| a.home.as_ref().is_some_and(|h| h.now.and_then(|id| h.channel(id)).is_some_and(|c| c.dm)));
    ben.says("Free later?");
    let dm = |a: &App| a.home.as_ref().unwrap().channels.iter().find(|c| c.dm).cloned();
    ann.until("Ann has one unread", |a| dm(a).is_some_and(|c| c.unread == 1));
    assert_eq!(ann.texts().len(), 1, "it is not shown in the open channel");
    ann.click("BEN");
    ann.until("Ann reads it", |a| texts(a) == ["Free later?"] && dm(a).unwrap().unread == 0);
}

#[test]
fn reactions_edits_deletions_and_polls_arrive() {
    let (rt, at) = server(None);
    let mut ann = Person::joins(&rt, &at, "ann");
    ann.says("Cabin is booked");
    ann.until("it is sent", |a| texts(a).len() == 1);
    let id = *ann.home().logs[&ann.home().now.unwrap()].msgs.keys().next().unwrap();
    let s = ann.home().s.clone();
    rt.block_on(s.clone().react(id, "👍".into(), true)).unwrap();
    fn first(a: &App) -> Option<&Msg> {
        let h = a.home.as_ref()?;
        h.logs[&h.now?].msgs.values().next()
    }
    ann.until("the reaction shows", |a| first(a).unwrap().reactions.len() == 1);
    ann.click("👍");
    ann.until("a click takes it back", |a| first(a).unwrap().reactions.is_empty());

    let http = |method: reqwest::Method, path: String, body: serde_json::Value| {
        let r = s.request(method, &path).json(&body);
        assert!(rt.block_on(async { r.send().await }).unwrap().status().is_success(), "{path}");
    };
    http(reqwest::Method::PATCH, format!("messages/{id}"), serde_json::json!({ "content": "Cabin is booked for Friday" }));
    ann.until("the edit shows", |a| first(a).unwrap().content.ends_with("Friday") && first(a).unwrap().edited_at.is_some());
    http(reqwest::Method::DELETE, format!("messages/{id}"), serde_json::json!({}));
    ann.until("it is gone", |a| first(a).is_none());
    let now = ann.home().now.unwrap();
    http(reqwest::Method::POST, format!("channels/{now}/messages"), serde_json::json!({ "content": "When?", "poll": { "options": ["Friday", "Saturday"] } }));
    ann.until("the poll shows", |a| first(a).is_some_and(|m| m.poll.is_some()));
    ann.click("Saturday");
    ann.until("the vote counts", |a| first(a).unwrap().poll.as_ref().unwrap().options[1].user_ids.len() == 1);
}

#[test]
fn older_messages_load_on_demand() {
    let (rt, at) = server(None);
    let mut ann = Person::joins(&rt, &at, "ann");
    let mut ben = Person::joins(&rt, &at, "ben");
    let mut cat = Person::joins(&rt, &at, "cat");
    // Ten messages in ten seconds is the most one person may send, so it takes a crowd to fill a page
    let mut crowd = vec![];
    for name in ["dan", "eve", "fay"] {
        crowd.push(Person::joins(&rt, &at, name));
    }
    let now = ann.home().now.unwrap();
    for p in [&ann, &ben, &cat].into_iter().chain(&crowd) {
        for n in 0..10 {
            let post = Post { text: format!("{n}"), ..Default::default() };
            let steps: Vec<_> = rt.block_on(p.home().s.clone().say(now, post).collect());
            assert!(matches!(steps[..], [Step::Sent(_)]));
        }
    }
    for p in [&mut ann, &mut ben] {
        p.until("all of them arrive live", |a| texts(a).len() == 60);
    }
    cat.does(Message::SignOut);
    assert!(cat.app.home.is_none() && cat.sees("Username"));
    cat.does(Message::Pass("correct horse".into()));
    cat.does(Message::Enter);
    cat.until("the newest page", |a| texts(a).len() == 50);
    let more = |a: &App| a.home.as_ref().is_some_and(|h| h.logs[&h.now.unwrap()].more);
    assert!(more(&cat.app));
    // The button is above what is on screen, so it is not clicked but pressed for it
    cat.does(Message::Older);
    cat.until("the rest", |a| texts(a).len() == 60);
    assert!(!more(&cat.app));
}

#[test]
fn signing_in_says_what_is_wrong() {
    let (rt, at) = server(None);
    let mut ann = Person::joins(&rt, &at, "ann");
    let mut eve = Person::at(&rt, &at);
    let mut tries = |user: &str, pass: &str, at: &str| {
        for m in [Message::Server(at.into()), Message::User(user.into()), Message::Pass(pass.into()), Message::Enter] {
            eve.does(m);
        }
        eve.until("an answer", |a| !a.gate.busy);
        assert!(eve.app.home.is_none());
        eve.app.gate.why.clone().unwrap()
    };
    assert_eq!(tries("ann", "wrong", &at), "Wrong username or password.");
    assert_eq!(tries("ann", "x", ""), "Type the server's address.");
    // Nothing listens there: a port we had a moment ago
    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().to_string();
    assert_eq!(tries("ann", "x", &free), "Can't reach the server.");

    // A session that is ended elsewhere leads back to the sign-in screen
    let s = ann.home().s.clone();
    let r = s.request(reqwest::Method::POST, "auth/logout");
    rt.block_on(async { r.send().await }).unwrap();
    ann.until("Ann is signed out", |a| a.home.is_none());
    assert!(ann.sees("You were signed out. Please sign in again."));
}

#[test]
fn a_message_that_is_refused_comes_back() {
    let (rt, at) = server(None);
    let mut ann = Person::joins(&rt, &at, "ann");
    let long = "x".repeat(4001);
    ann.says(&long);
    ann.until("the refusal", |a| a.note.is_some());
    let now = ann.home().now.unwrap();
    assert_eq!(ann.home().drafts[&now].text.text().trim_end(), long);
}

/// A folder of its own for a test, removed at the end.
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
        let mut all: Vec<_> = std::fs::read_dir(&self.0).unwrap().map(|f| f.unwrap().file_name().into_string().unwrap()).collect();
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

#[test]
fn replying_changing_deleting_and_reacting() {
    let (rt, at) = server(None);
    let mut ann = Person::joins(&rt, &at, "ann");
    let mut ben = Person::joins(&rt, &at, "ben");
    ann.says("Cabin is bokked");
    ben.until("Ben gets it", |a| texts(a).len() == 1);
    assert!(!ben.sees("Edit"), "only our own messages can be changed");

    ben.click("Reply");
    assert!(ben.sees("Replying to ann"));
    ben.says("Nice\nWho drives?");
    ann.until("the reply arrives", |a| messages(a).get(1).is_some_and(|m| m.reply_to.as_ref().is_some_and(|q| q.content == "Cabin is bokked")));
    assert_eq!(ann.texts()[1], "Nice\nWho drives?");
    assert!(ben.home().drafts.is_empty(), "the next message is not a reply again");

    // A change keeps what was being written
    ann.writes("half a thought");
    ann.click("Edit");
    assert!(ann.sees("Changing your message"));
    ann.says("Cabin is booked");
    ben.until("the change arrives", |a| texts(a)[0] == "Cabin is booked");
    ann.until("the change is over", |a| a.home.as_ref().unwrap().editing.is_none());
    let now = ann.home().now.unwrap();
    assert_eq!(ann.home().drafts[&now].text.text().trim_end(), "half a thought");

    ben.click("React");
    ben.click("🎉");
    ann.until("the reaction arrives", |a| messages(a)[0].reactions.iter().any(|r| r.emoji == "🎉"));
    assert!(ben.home().asking.is_none());

    // Deleting asks first. A reply to it that is being written stops being one.
    ben.does(Message::Reply(ann.number("Cabin is booked")));
    ann.click("Delete");
    ann.click("Keep it");
    assert_eq!(ann.texts().len(), 2);
    ann.does(Message::Delete(ann.number("Cabin is booked")));
    ben.until("it is gone", |a| texts(a) == ["Nice\nWho drives?"]);
    assert!(ben.home().drafts[&now].reply.is_none());
}

#[test]
fn the_keys_for_writing() {
    use iced::keyboard::{Key, Modifiers, key::Named};
    let (rt, at) = server(None);
    let mut ann = Person::joins(&rt, &at, "ann");
    fn press(p: &mut Person, key: Named, modifiers: Modifiers) {
        let key = Key::Named(key);
        p.uses(|ui| {
            ui.click(iced_test::selector::id(WRITE)).unwrap();
            ui.simulate([iced::Event::Keyboard(keyboard::Event::KeyPressed {
                key: key.clone(),
                modified_key: key,
                physical_key: keyboard::key::Physical::Unidentified(keyboard::key::NativeCode::Unidentified),
                location: keyboard::Location::Standard,
                modifiers,
                text: None,
                repeat: false,
            })]);
        });
    }
    let writing = |p: &Person| p.home().drafts[&p.home().now.unwrap()].text.text();
    ann.writes("one");
    press(&mut ann, Named::Enter, Modifiers::SHIFT);
    assert!(writing(&ann).contains('\n') && ann.texts().is_empty(), "shift makes a new line");
    ann.writes("two");
    press(&mut ann, Named::Enter, Modifiers::empty());
    ann.until("Enter sends", |a| texts(a) == ["two"]);
    press(&mut ann, Named::ArrowUp, Modifiers::empty());
    assert_eq!(ann.home().editing.as_ref().map(|e| e.id), Some(ann.number("two")));
    press(&mut ann, Named::Escape, Modifiers::empty());
    assert!(ann.home().editing.is_none());
    // Emptying a message asks whether to delete it
    ann.does(Message::EditLast);
    ann.says("");
    assert_eq!(ann.home().asking, Some((ann.number("two"), Asking::Delete)));
}

#[test]
fn files_arrive_whole() {
    let (rt, at) = server(None);
    let mut ann = Person::joins(&rt, &at, "ann");
    let mut ben = Person::joins(&rt, &at, "ben");
    let dir = Folder::new("files");
    // Longer than many reads, and different everywhere
    let big: Vec<u8> = (0..3_000_000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8).collect();
    let paths = vec![dir.file("trip plan – é.bin", &big), dir.file("b.txt", b"hello"), dir.file("empty.txt", b""), dir.0.clone()];
    let now = ann.home().now.unwrap();
    ann.does(Message::Attach(now, paths));
    ann.until("two of them can go", |a| a.home.as_ref().unwrap().drafts.get(&now).is_some_and(|d| d.files.len() == 2));
    assert!(ann.app.note.is_some() && ann.sees("b.txt  5 bytes"));
    ann.says("Both files");
    assert!(ann.sees("Sending 2 files  0%"));
    ben.until("both arrive", |a| messages(a).len() == 2);
    let got: Vec<_> = messages(&ben.app).iter().map(|m| (m.content.clone(), m.attachment.clone().unwrap())).collect();
    assert_eq!((got[0].0.as_str(), got[0].1.name.as_deref(), got[0].1.size), ("Both files", Some("trip plan – é.bin"), Some(3_000_000)));
    assert_eq!((got[1].0.as_str(), got[1].1.name.as_deref()), ("", Some("b.txt")));
    ann.until("nothing is on its way", |a| a.home.as_ref().unwrap().moves.is_empty());

    let to = Folder::new("saved");
    let path = to.file("copy.bin", b"replaced, as the person agreed to");
    to.file("copy.bin.0.part", b"someone else's");
    ben.does(Message::Save(got[0].1.clone(), Some(path.clone())));
    ben.until("it is saved", |a| a.note.is_some());
    assert!(std::fs::read(&path).unwrap() == big, "{:?}", ben.app.note);
    assert_eq!(to.names(), ["copy.bin", "copy.bin.0.part"]);
    assert_eq!(std::fs::read(to.0.join("copy.bin.0.part")).unwrap(), b"someone else's");
    #[cfg(windows)]
    assert!(std::fs::read_to_string(format!("{}:Zone.Identifier", path.display())).unwrap().contains("ZoneId=3"));

    // A file the server no longer has leaves nothing behind
    let gone = net::File { id: "0".repeat(32), ..got[0].1.clone() };
    ben.app.note = None;
    ben.does(Message::Save(gone, Some(to.0.join("gone.bin"))));
    ben.until("it says so", |a| a.note.as_deref() == Some("That file is no longer on the server."));
    assert_eq!(to.names().len(), 2);
}

#[test]
fn files_that_do_not_go_come_back() {
    let (rt, at) = server(None);
    let mut ann = Person::joins(&rt, &at, "ann");
    let dir = Folder::new("back");
    let now = ann.home().now.unwrap();
    let path = dir.file("a.txt", b"hello");
    let attach = |ann: &mut Person| {
        ann.does(Message::Attach(now, vec![path.clone()]));
        ann.until("it is attached", |a| a.home.as_ref().unwrap().drafts.get(&now).is_some_and(|d| d.files.len() == 1));
    };
    attach(&mut ann);
    std::fs::remove_file(&path).unwrap();
    ann.says("Look");
    ann.writes("and then");
    ann.until("the refusal", |a| a.note.as_deref() == Some("Can't read a.txt."));
    let d = &ann.home().drafts[&now];
    assert_eq!((d.text.text().trim_end(), d.files.len()), ("Look\nand then", 1));
    assert!(ann.home().moves.is_empty() && ann.texts().is_empty());

    // Stopping it, or signing out, ends the work
    // So big that it can't be over before it is stopped, and quick to make
    std::fs::File::create(&path).unwrap().set_len(2 << 30).unwrap();
    ann.does(Message::Detach(0));
    attach(&mut ann);
    ann.does(Message::Send);
    assert!(ann.sees("Stop"));
    ann.until("some of it went", |a| a.home.as_ref().unwrap().moves.values().any(|m| m.done > 0));
    let key = *ann.home().moves.keys().next().unwrap();
    ann.does(Message::Stop(key));
    assert!(ann.home().moves.is_empty());
    ann.says("after");
    ann.until("the next message goes", |a| texts(a).contains(&"after"));
    // Long enough for the rest of the file to go, if it still did
    let end = Instant::now() + Duration::from_secs(4);
    ann.until("some time", |_| Instant::now() > end);
    assert_eq!(ann.texts(), ["after"]);
}

fn moves(a: &App) -> bool {
    a.home.as_ref().unwrap().pictures.values().flatten().any(Picture::moves)
}

/// A GIF whose frames are each one color, shown for these times.
fn gif(w: u32, h: u32, times: &[u32]) -> Vec<u8> {
    use ::image::{Delay, Frame, Rgba, RgbaImage, codecs::gif::GifEncoder};
    let mut out = vec![];
    let frames = times.iter().enumerate().map(|(i, ms)| {
        let c = if i % 2 == 0 { Rgba([255, 77, 0, 255]) } else { Rgba([61, 26, 255, 255]) };
        Frame::from_parts(RgbaImage::from_pixel(w, h, c), 0, 0, Delay::from_numer_denom_ms(*ms, 1))
    });
    GifEncoder::new_with_speed(&mut out, 30).encode_frames(frames).unwrap();
    out
}

#[test]
fn gifs_move_and_stay_small_in_memory() {
    let p = decode(&gif(20, 10, &[200, 0, 300]), ROOM).unwrap();
    assert_eq!(p.frames.iter().map(|f| f.1).collect::<Vec<_>>(), [200, 300, 600], "no time means a tenth of a second");
    let at = |ms| p.frame(Duration::from_millis(ms)).0.id();
    assert!(at(0) == at(199) && at(0) != at(200) && at(600) == at(0) && at(599) == p.frames[2].0.id());
    let long = decode(&gif(420, 320, &[50; 100]), ROOM).unwrap();
    assert!(long.bytes() <= 20 << 20 && long.moves());
    assert_eq!(long.frames.last().unwrap().1, 5000, "it takes as long as before");
    let one = decode(&gif(8, 8, &[100]), ROOM).unwrap();
    assert!(!one.moves());
}

#[test]
fn emoji_are_found_in_a_text() {
    let e = |id, name: &str| Emoji { id, name: name.into(), media_id: String::new(), created_by: 1 };
    let all = [e(1, "party"), e(2, "ok_1")];
    let read = |s: &str| {
        let show = |p: &Piece| match p { Piece::Text(s) => s.to_string(), Piece::Emoji(e) => format!("<{}>", e.id), Piece::Name(_) => unreachable!() };
        let word = |w: &Vec<Piece>| w.iter().map(show).collect::<Vec<_>>().join("|");
        pieces(s, &all, &[], false).iter().map(|l| l.iter().map(word).collect::<Vec<_>>().join("_")).collect::<Vec<_>>().join("/")
    };
    for (text, want) in [
        ("hi :party: you", "hi_<1>_you"),
        (":Party::ok_1:!", "<1>|<2>|!"),
        ("at 10:30:party:", "at_10:30|<1>"),
        ("é:nope: 日本:party:\n:party", "é:nope:_日本|<1>/:party"),
        ("::party::", ":|<1>|:"),
        ("http://a:80/ ::", "http://a:80/_::"),
        ("", ""),
    ] {
        assert_eq!(read(text), want, "{text:?}");
    }
    assert_eq!(emoji_name("My Cat-2 (é).x"), "my_cat_2_x");
}

#[test]
fn making_and_using_an_emoji() {
    let (rt, at) = server(None);
    let mut ann = Person::joins(&rt, &at, "ann");
    let mut ben = Person::joins(&rt, &at, "ben");
    let dir = Folder::new("emoji");
    let big = dir.0.join("Party Cat.png");
    ::image::RgbaImage::from_pixel(600, 300, ::image::Rgba([255, 77, 0, 255])).save(&big).unwrap();
    ben.click("Emoji");
    ben.does(Message::NewEmoji(Some(big)));
    ben.until("it can be named", |a| matches!(&a.home.as_ref().unwrap().panel, Some(Panel::Naming { name, .. }) if name == "party_cat"));
    ben.does(Message::EmojiName("party".into()));
    ben.does(Message::MakeEmoji);
    let known = |a: &App| a.home.as_ref().unwrap().emojis.len();
    ben.until("Ben has it", |a| known(a) == 1 && matches!(a.home.as_ref().unwrap().panel, Some(Panel::Emoji)));
    ann.until("Ann hears of it", |a| known(a) == 1);
    let e = ann.home().emojis[0].clone();
    let picture = format!("media/{}", e.media_id);
    ann.until("Ann has its picture", |a| matches!(a.home.as_ref().unwrap().pictures.get(&picture), Some(Some(p)) if p.w == 128. && p.h == 64.));

    // The same name twice is refused and can be changed
    ben.does(Message::NewEmoji(Some(dir.file("party.gif", &gif(16, 16, &[100, 100])))));
    ben.until("it can be named", |a| matches!(a.home.as_ref().unwrap().panel, Some(Panel::Naming { .. })));
    ben.does(Message::MakeEmoji);
    ben.until("the refusal", |a| a.note.as_deref() == Some("There already is an emoji with that name."));
    assert!(matches!(ben.home().panel, Some(Panel::Naming { busy: false, .. })));

    ann.writes("look");
    ann.does(Message::Insert(" :party: ".into()));
    ann.does(Message::Send);
    ben.until("it arrives", |a| texts(a) == ["look :party:"]);
    assert!(ben.sees("look") && !ben.sees("look :party:"), "the name is a picture");
    ben.does(Message::React(ben.number("look :party:"), format!("emo:{}", e.media_id), true));
    ann.until("the reaction arrives", |a| messages(a).first().is_some_and(|m| m.reactions.len() == 1));

    // Only its maker and admins can remove it. Then its name is only a word again.
    ann.does(Message::RemoveEmoji(e.id));
    ben.until("it is gone", |a| known(a) == 0);
    assert!(ben.sees("look :party:"));
    ben.does(Message::RemoveEmoji(e.id));
    ben.until("no such emoji", |a| a.note.as_deref() == Some("No such emoji."));
}

#[test]
fn sending_a_gif_again() {
    let (rt, at) = server(None);
    let mut ann = Person::joins(&rt, &at, "ann");
    let mut ben = Person::joins(&rt, &at, "ben");
    let dir = Folder::new("gif");
    let now = ann.home().now.unwrap();
    ann.does(Message::Attach(now, vec![dir.file("dance.gif", &gif(60, 40, &[100, 100]))]));
    ann.until("it is attached", |a| a.home.as_ref().unwrap().drafts.get(&now).is_some_and(|d| d.files.len() == 1));
    ann.does(Message::Send);
    ben.until("Ben sees it move", moves);

    ben.writes("half a thought");
    ben.does(Message::Reply(messages(&ben.app)[0].id));
    ben.click("GIF");
    ben.until("the GIFs of this place are there", |a| a.home.as_ref().unwrap().search.found.len() == 1);
    ben.until("search is off here", |a| a.home.as_ref().unwrap().search.can == Some(false));
    assert!(ben.sees("GIFs sent here before"));
    let g = ben.home().search.found[0].clone();
    ben.does(Message::SendGif(g));
    ann.until("it arrives", |a| messages(a).len() == 2);
    let sent = messages(&ann.app)[1];
    assert!(sent.reply_to.is_some() && sent.attachment.as_ref().unwrap().mime.as_deref() == Some("image/gif"));
    assert_eq!(ben.home().drafts[&now].text.text().trim_end(), "half a thought");
    assert!(ben.home().panel.is_none());
}

/// Uses the internet: a GIF from Giphy is copied to the server.
#[test]
#[ignore = "asks Giphy for a GIF"]
fn a_gif_from_giphy() {
    let (rt, at) = server(None);
    let mut ann = Person::joins(&rt, &at, "ann");
    let url = "https://i.giphy.com/3o7abKhOpu0NwenH3O.gif".to_owned();
    ann.does(Message::SendGif(Gif::Giphy { title: "A test".into(), preview_url: url.clone(), url }));
    ann.until("it is sent", |a| messages(a).len() == 1);
    assert_eq!(messages(&ann.app)[0].attachment.as_ref().unwrap().name.as_deref(), Some("A test.gif"));
    ann.until("it moves", moves);
}

/// Draws the interface to files, without a window: `CHAT_LOOK=<folder> ICED_TEST_BACKEND=tiny-skia`.
#[test]
#[ignore = "makes pictures to look at"]
fn pictures_of_writing() {
    let to = PathBuf::from(std::env::var("CHAT_LOOK").expect("CHAT_LOOK is a folder"));
    let (rt, at) = server(None);
    let mut ann = Person::joins(&rt, &at, "ann");
    let mut ben = Person::joins(&rt, &at, "ben");
    ann.until("Ann hears of Ben", |a| a.home.as_ref().unwrap().users.len() == 2);
    let dir = Folder::new("look");
    let now = ann.home().now.unwrap();
    ann.says("Cabin is booked for Friday");
    ann.until("it is sent", |a| texts(a).len() == 1);
    ann.does(Message::Reply(ann.number("Cabin is booked for Friday")));
    ann.does(Message::Attach(now, vec![dir.file("packing-list.txt", &[b'x'; 6200])]));
    ann.until("it is attached", |a| a.home.as_ref().unwrap().drafts[&now].files.len() == 1);
    ann.says("Here is what to bring");
    ben.until("both arrive", |a| texts(a).len() == 2);
    let first = ben.number("Cabin is booked for Friday");
    let look = |p: &Person, name: &str, over: Option<&str>| {
        let settings = iced::Settings {
            fonts: vec![include_bytes!("../fonts/wide.ttf").into(), include_bytes!("../fonts/text.ttf").into(), include_bytes!("../fonts/text-bold.ttf").into(), include_bytes!("../fonts/mono.ttf").into()],
            default_font: TEXT,
            ..Default::default()
        };
        let mut ui = iced_test::Simulator::with_size(settings, (1280., 800.), p.app.view());
        if let Some(what) = over {
            let at = ui.find(what).unwrap().bounds().center();
            ui.point_at(at);
            ui.simulate([iced::Event::Mouse(iced::mouse::Event::CursorMoved { position: at })]);
        }
        assert!(ui.snapshot(&Theme::Light).unwrap().matches_image(to.join(name)).unwrap(), "remove the old pictures first");
    };
    look(&ann, "actions", Some("Cabin is booked for Friday"));
    if let Ok(pictures) = std::env::var("CHAT_LOOK_EMOJI") {
        for (i, f) in std::fs::read_dir(pictures).unwrap().enumerate() {
            ann.does(Message::NewEmoji(Some(f.unwrap().path())));
            ann.until("it can be named", |a| matches!(a.home.as_ref().unwrap().panel, Some(Panel::Naming { .. })));
            look(&ann, &format!("naming{i}"), None);
            ann.does(Message::MakeEmoji);
            ann.until("it is made", |a| a.home.as_ref().unwrap().emojis.len() == i + 1);
        }
        let name = |i: usize| ann.home().emojis[i].name.clone();
        let (a, b) = (name(0), name(1));
        ann.says(&format!("We made it :{a}: see you at the :{b}: later"));
        ann.says(&format!(":{a}: :{b}:"));
        ann.does(Message::Attach(now, vec![dir.file("dance.gif", &gif(300, 200, &[100, 100]))]));
        ann.until("it is attached", |a| a.home.as_ref().unwrap().drafts.get(&now).is_some_and(|d| d.files.len() == 1));
        ann.does(Message::Send);
        ben.until("all arrive", |a| messages(a).len() == 5);
        ben.does(Message::ShowEmoji);
        let end = Instant::now() + Duration::from_secs(2);
        ben.until("the pictures are there", |_| Instant::now() > end);
        look(&ben, "emoji", None);
        ben.does(Message::ShowGifs);
        ben.until("GIFs", |a| !a.home.as_ref().unwrap().search.found.is_empty());
        ben.app.home.as_mut().unwrap().search.can = Some(true);
        look(&ben, "gifs", None);
        ben.does(Message::ClosePanel);
    }
    ben.does(Message::Ask(Some((first, Asking::React))));
    look(&ben, "react", None);
    ben.does(Message::Reply(first));
    ben.does(Message::Attach(now, vec![dir.file("map.pdf", &[1; 90_000]), dir.file("snow-report.txt", &[1; 900])]));
    ben.until("they are attached", |a| a.home.as_ref().unwrap().drafts[&now].files.len() == 2);
    ben.writes("I can drive.\nWho else is coming with me?");
    look(&ben, "reply", None);
    ann.does(Message::Ask(Some((first, Asking::Delete))));
    ann.app.dark = true;
    let (_, handle) = Task::<Message>::none().abortable();
    ann.app.home.as_mut().unwrap().moves.insert(9, Move { label: "Sending video.mp4".into(), done: 45, size: 100, _stop: handle });
    look(&ann, "delete", None);
}

#[test]
fn joining_a_call_without_a_call_server_says_so() {
    let (rt, at) = server(None);
    let mut ann = Person::joins(&rt, &at, "ann");
    let room = ann.home().channels.iter().find(|c| c.kind == "voice").unwrap().id;
    ann.does(Message::Join(room));
    ann.until("the answer", |a| a.call.is_none());
    assert_eq!(ann.app.note.as_deref(), Some("Calls are not set up on this server."));
    assert!(ann.app.view == View::Chat);
}

#[test]
fn a_second_window_does_not_take_someone_out_of_their_call() {
    let (rt, at) = server(None);
    let ann = Person::joins(&rt, &at, "ann");
    let mut ben = Person::joins(&rt, &at, "ben");
    let room = ann.home().channels.iter().find(|c| c.kind == "voice").unwrap().id;
    let id = ann.home().s.me;
    ann.home().line.voice(Some(room), false, false);
    ben.until("Ann is in a call", |a| a.home.as_ref().unwrap().voice.get(&id) == Some(&room));
    let mut second = Person::at(&rt, &at);
    for m in [Message::User("ann".into()), Message::Pass("correct horse".into()), Message::Enter] {
        second.does(m);
    }
    second.until("the second window is ready", |a| a.home.as_ref().is_some_and(|h| h.now.is_some()));
    assert_eq!(second.home().voice.get(&id), Some(&room));
    second.says("hi");
    ben.until("her message", |a| texts(a) == ["hi"]);
    assert_eq!(ben.home().voice.get(&id), Some(&room));
}

/// An app in a call that goes nowhere, with news as the call server would send it.
fn in_call(rt: &Rc<Runtime>, at: &str) -> Person {
    let mut p = Person::joins(rt, at, "ann");
    let room = p.home().channels.iter().find(|c| c.kind == "voice").unwrap().id;
    p.does(Message::Join(room));
    let who = |name: &str, me| voice::Person { id: name.into(), name: name.into(), me, talking: !me, muted: false };
    for e in [Event::Joined, Event::People(vec![who("Ben", false), who("Ann", true)])] {
        p.does(Message::Voice(p.app.calls, e));
    }
    p
}

#[test]
fn call_controls_work_by_clicking() {
    let (rt, at) = server(None);
    let mut a = in_call(&rt, &at);
    assert!(a.sees("BEN, TALKING"));
    a.click("Mute");
    assert!(a.app.muted);
    a.click("Noise filter on");
    assert!(!a.app.prefs.noise_filter && a.sees("Noise filter off"));
    a.does(Message::Sources(vec![("Whole screen".into(), Pick::Test)]));
    a.click("Whole screen");
    assert!(a.app.call.as_ref().unwrap().picking.is_none());
    a.does(Message::Voice(a.app.calls, Event::Sharing(true)));
    assert!(a.sees("Stop sharing"));
    let old = a.app.calls;
    // Someone else comes, loses the connection for a moment with us, and goes
    let who = |name: &str| voice::Person { id: name.into(), name: name.into(), me: name == "Ann", talking: false, muted: false };
    for e in [
        Event::People(vec![who("Ann"), who("Ben"), who("Cleo")]),
        Event::Reconnecting,
        Event::People(vec![who("Ann")]),
        Event::People(vec![who("Ann"), who("Ben"), who("Cleo")]),
        Event::Joined,
        Event::People(vec![who("Ben"), who("Ann")]),
    ] {
        a.does(Message::Voice(old, e));
    }
    a.click("Leave");
    assert_eq!(a.app.cues, [Cue::Join, Cue::Mute, Cue::SomeoneJoins, Cue::SomeoneLeaves, Cue::Leave]);
    // Giving up before it connected is silent
    let room = a.home().channels.iter().find(|c| c.kind == "voice").unwrap().id;
    let _ = a.app.update(Message::Join(room));
    let _ = a.app.update(Message::Leave);
    assert_eq!(a.app.cues.len(), 5);
    assert!(a.app.call.is_none() && !a.app.muted && a.app.view == View::Chat);
    // Late news from it changes nothing
    a.does(Message::Voice(old, Event::Ended(Some("old".into()))));
    assert!(a.app.note.is_none());
}

#[test]
fn with_several_voice_channels_each_is_a_line_to_click() {
    let (rt, at) = server(None);
    let mut ann = Person::joins(&rt, &at, "ann");
    let s = ann.home().s.clone();
    let new = s.request(reqwest::Method::POST, "channels").json(&serde_json::json!({ "name": "workshop", "kind": "voice" }));
    assert!(rt.block_on(async { new.send().await }).unwrap().status().is_success());
    let rooms = |a: &App| a.home.as_ref().unwrap().channels.iter().filter(|c| c.kind == "voice").map(|c| c.id).collect::<Vec<_>>();
    ann.until("the new channel shows", |a| rooms(a).len() == 2);
    for (i, name) in ["WORKSHOP", "LOUNGE"].into_iter().enumerate() {
        // The second click moves from one call to the other
        ann.does(Message::BackToChat);
        ann.click(name);
        assert_eq!(ann.app.call.as_ref().unwrap().channel, rooms(&ann.app)[1 - i]);
    }
}

#[test]
fn pictures_are_unpacked_and_shrunk() {
    let mut file = std::io::Cursor::new(vec![]);
    ::image::RgbImage::new(2000, 500).write_to(&mut file, ::image::ImageFormat::Png).unwrap();
    let p = decode(file.get_ref(), ROOM).unwrap();
    assert_eq!((p.w, p.h), (840., 210.));
    assert!(decode(b"not a picture", ROOM).is_none());
}

#[test]
fn days_are_named() {
    let day = |d| NaiveDate::from_ymd_opt(2026, 3, d).unwrap();
    let names = [20, 19, 16, 12].map(|d| day_name(day(d), day(20)));
    assert_eq!(names, ["Today", "Yesterday", "Monday", "March 12, 2026"]);
}

/// The whole way: accounts, passes from the server, and sound and a screen between two apps.
/// Needs the call server: `livekit-server --config deploy/livekit.dev.yaml`
#[test]
#[ignore]
fn a_real_call_through_the_server() {
    let voice = bunker_server::voice::VoiceConfig { api_key: "dev".into(), api_secret: "only-for-trying-things-out-on-one-computer".into(), public_url: None, livekit_port: 7880 };
    let (rt, at) = server(Some(voice));
    let mut ann = Person::joins(&rt, &at, "ann");
    let mut ben = Person::joins(&rt, &at, "ben");
    let room = ann.home().channels.iter().find(|c| c.kind == "voice").unwrap().id;
    ann.does(Message::Join(room));
    ann.until("Ann is in", |a| a.call.as_ref().is_some_and(|c| c.status.is_empty()));
    let id = ann.home().s.me;
    ben.until("Ben sees her in the list before joining", |a| a.home.as_ref().unwrap().voice.get(&id) == Some(&room));
    ben.does(Message::Join(room));
    ben.until("Ben hears Ann", |a| a.call.as_ref().is_some_and(|c| c.people.iter().any(|p| p.name == "ann" && p.talking)));
    ann.does(Message::Pick(Some(Pick::Test)));
    ben.app.feed.watch(true);
    ben.until("Ben sees her screen", |a| a.feed.latest().is_some_and(|p| (p.w, p.h) == (1920, 1080)));
    ann.until("Ann knows she is sharing", |a| a.call.as_ref().is_some_and(|c| c.sharing));

    // Ann was here first, so she is the admin
    let s = ann.home().s.clone();
    let kick = s.request(reqwest::Method::POST, "voice/admin").json(&serde_json::json!({ "action": "kick", "userId": ben.home().s.me }));
    assert!(rt.block_on(async { kick.send().await }).unwrap().status().is_success());
    ben.until("Ben is taken out", |a| a.call.is_none());
    ann.until("Ann is alone", |a| a.call.as_ref().is_some_and(|c| c.people.len() == 1));
    ann.does(Message::SignOut);
    ben.until("Ann's place is empty", |a| a.home.as_ref().unwrap().voice.is_empty());
}

/// Someone whose app ignores being sent away. Needs the call server too.
#[test]
#[ignore]
fn nobody_stays_in_a_call_they_may_not_be_in() {
    use livekit::{Room, RoomEvent, RoomOptions};
    let voice = bunker_server::voice::VoiceConfig { api_key: "dev".into(), api_secret: "only-for-trying-things-out-on-one-computer".into(), public_url: None, livekit_port: 7880 };
    let (rt, at) = server(Some(voice));
    let ann = Person::joins(&rt, &at, "ann");
    let ben = Person::joins(&rt, &at, "ben");
    let room = ann.home().channels.iter().find(|c| c.kind == "voice").unwrap().id;
    let (admin, s) = (ann.home().s.clone(), ben.home().s.clone());
    rt.block_on(async {
        let pass = s.clone().pass(room).await.unwrap();
        let join = || async { Room::connect(&pass.url, &pass.token, RoomOptions::default()).await.unwrap() };
        let is_out = |mut events: UnboundedReceiver<RoomEvent>| async move {
            let started = Instant::now();
            let out = async { while !matches!(events.recv().await, None | Some(RoomEvent::Disconnected { .. })) {} };
            tokio::time::timeout(Duration::from_secs(25), out).await.expect("still in the call");
            started.elapsed()
        };
        let (_first, events) = join().await;
        let away = admin.request(reqwest::Method::PUT, &format!("users/{}/timeout", s.me)).json(&serde_json::json!({ "minutes": 5 }));
        assert!(away.send().await.unwrap().status().is_success());
        let took = is_out(events).await;
        assert!(took < Duration::from_secs(5), "{took:?}");
        // The pass still works, but not for long
        let (_second, events) = join().await;
        println!("out after {took:?}, and after {:?} when back with the old pass", is_out(events).await);
    });
}

#[test]
fn a_small_file_cannot_take_all_memory() {
    // 16,000 x 16,000 with one tiny frame, in 35 bytes
    let mut gif = b"GIF89a".to_vec();
    gif.extend([0x80, 0x3e, 0x80, 0x3e, 0x80, 0, 0, 0, 0, 0, 255, 255, 255, 0x2c, 0, 0, 0, 0, 1, 0, 1, 0, 0, 2, 2, 0x44, 1, 0, 0x3b]);
    assert!(decode(&gif, ROOM).is_none());
    let png = |side: u32| {
        let mut file = std::io::Cursor::new(vec![]);
        ::image::GrayImage::new(side, side).write_to(&mut file, ::image::ImageFormat::Png).unwrap();
        file.into_inner()
    };
    assert!(decode(&png(2100), FACE_ROOM).is_none() && decode(&png(2100), ROOM).is_some());
    assert!(decode(&png(2000), FACE_ROOM).is_some());
}

#[test]
fn an_admin_looks_after_the_server_from_the_app() {
    use desk::{Act, Tab};
    let (rt, at) = server(None);
    let mut ann = Person::joins(&rt, &at, "ann");
    let mut ben = Person::joins(&rt, &at, "ben");
    assert!(!ben.sees("Dashboard"), "only admins have it");
    ben.does(Message::Desk(Act::Go(Tab::Overview)));
    assert!(ben.app.view == View::Chat);
    // The tab's content is there once this shows
    fn open(p: &mut Person, tab: Tab, shows: &str) {
        p.does(Message::Desk(Act::Go(tab)));
        let end = Instant::now() + Duration::from_secs(15);
        while !p.sees(shows) {
            assert!(Instant::now() < end, "{tab:?} never shows {shows:?}. Note: {:?}", p.app.note);
            let step = Instant::now() + Duration::from_millis(30);
            p.until("a moment", |_| Instant::now() > step);
        }
    }
    let noted = |p: &mut Person, what: &'static str| {
        p.until(what, |a| a.note.as_deref() == Some(what));
        p.click("Close");
    };
    ann.click("Dashboard");
    open(&mut ann, Tab::Overview, "Who can connect");

    // Something that hurts asks first
    open(&mut ann, Tab::Channels, "lounge");
    ann.does(Message::Desk(Act::Type("newName", "trips".into())));
    ann.does(Message::Desk(Act::Type("newTopic", "Where to?".into())));
    let make = |p: &mut Person| p.uses(|ui| {
        let at = ui.find("NEW CHANNEL").unwrap().bounds();
        // The buttons are drawn, so they are found by where they are
        ui.point_at(iced::Point::new(at.x + 50., at.y + 165.));
        ui.simulate(iced_test::simulator::click());
    });
    make(&mut ann);
    noted(&mut ann, "The channel is there");
    ben.until("Ben has the channel", |a| a.home.as_ref().unwrap().channels.iter().any(|c| c.name == "trips"));

    // Settings: a wrong one is refused and what was typed stays; a right one counts at once
    open(&mut ann, Tab::Settings, "WHO CAN CONNECT");
    let save = |p: &mut Person, key: &'static str, value: &str| {
        p.does(Message::Desk(Act::Type(key, value.into())));
        p.does(Message::Desk(Act::Do(desk::set(serde_json::json!({ key: value })))));
    };
    save(&mut ann, "maxUploadMb", "lots");
    noted(&mut ann, "The biggest file is a whole number of MB. 0 means no limit.");
    save(&mut ann, "name", "Night shift");
    noted(&mut ann, "Saved");
    assert_eq!(ann.app.title(), "Night shift");
    assert_eq!(ann.home().desk.typed["maxUploadMb"], "lots");

    // A code for one person works once
    open(&mut ann, Tab::Invites, "FOR ONE PERSON");
    assert!(ann.sees(INVITE));
    ann.does(Message::Desk(Act::Do(desk::act(reqwest::Method::POST, "admin/invites", serde_json::Value::Null, ""))));
    ann.until("a code", |a| !a.home.as_ref().unwrap().desk.codes.is_empty());
    let code = ann.home().desk.codes[0].clone();
    for (name, works) in [("cat", true), ("dan", false)] {
        let mut p = Person::at(&rt, &at);
        p.does(Message::NewHere);
        for m in [Message::User(name.into()), Message::Pass("correct horse".into()), Message::Invite(code.clone()), Message::Enter] {
            p.does(m);
        }
        p.until("an answer", |a| !a.gate.busy);
        assert_eq!(p.app.home.is_some(), works, "{name}");
    }

    // Turning an account off signs its person out, after a second question
    open(&mut ann, Tab::People, "ben");
    let id = ben.home().s.me;
    ann.does(Message::Desk(Act::Open(id)));
    ann.click("Turn account off");
    assert!(ann.sees("ben will be signed out and can't come back until you turn it on."));
    assert!(ben.app.home.is_some());
    ann.click("Cancel");
    assert!(!ann.sees("ben will be signed out and can't come back until you turn it on."));
    ann.click("Turn account off");
    let sure = ann.home().desk.sure.clone().unwrap();
    ann.does(Message::Desk(Act::Do(sure)));
    noted(&mut ann, "Saved");
    ben.until("Ben is out", |a| a.home.is_none());
    open(&mut ann, Tab::Activity, "ann turned off the account of ben");
    ann.does(Message::People);
    assert!(ann.app.view == View::Chat && ann.app.people, "the list of people is next to the chat");
}

/// Draws every part of the dashboard: `CHAT_LOOK=<folder> ICED_TEST_BACKEND=tiny-skia`.
#[test]
#[ignore = "makes pictures to look at"]
fn pictures_of_the_dashboard() {
    use desk::{Act, Tab};
    let to = PathBuf::from(std::env::var("CHAT_LOOK").expect("CHAT_LOOK is a folder"));
    let (rt, at) = server(None);
    let mut ann = Person::joins(&rt, &at, "ann");
    let ben = Person::joins(&rt, &at, "ben").home().s.me;
    let general = ann.home().now.unwrap();
    let show = |ann: &mut Person, tab: Tab, name: &str, more: Vec<Act>, height: f32| {
        ann.does(Message::Desk(Act::Go(tab)));
        ann.until("it is there", |a| a.home.as_ref().unwrap().desk.got.len() > 0);
        for m in more {
            ann.does(Message::Desk(m));
        }
        let end = Instant::now() + Duration::from_millis(500);
        ann.until("it settles", |a| Instant::now() > end && !a.home.as_ref().unwrap().desk.busy);
        ann.app.note = None;
        look(&to, name, &ann.app, height);
    };
    show(&mut ann, Tab::Overview, "d-overview", vec![], 800.);
    let off = desk::act(reqwest::Method::PUT, format!("users/{ben}/disabled"), serde_json::json!({ "disabled": true }), "Saved");
    show(&mut ann, Tab::People, "d-people", vec![Act::Open(ben), Act::Sure(Some(off))], 800.);
    show(&mut ann, Tab::Invites, "d-invites", vec![Act::Do(desk::act(reqwest::Method::POST, "admin/invites", serde_json::Value::Null, ""))], 800.);
    show(&mut ann, Tab::Channels, "d-channels", vec![Act::Open(general)], 800.);
    show(&mut ann, Tab::Settings, "d-settings", vec![Act::Open(-1)], 1700.);
    ann.app.dark = true;
    show(&mut ann, Tab::Activity, "d-activity", vec![], 800.);
}

fn look(to: &std::path::Path, name: &str, app: &App, height: f32) {
    look_at(to, name, app, height, None);
}
/// With the mouse somewhere.
fn look_at(to: &std::path::Path, name: &str, app: &App, height: f32, mouse: Option<(f32, f32)>) {
    let settings = iced::Settings {
        fonts: vec![include_bytes!("../fonts/wide.ttf").into(), include_bytes!("../fonts/text.ttf").into(), include_bytes!("../fonts/text-bold.ttf").into(), include_bytes!("../fonts/mono.ttf").into()],
        default_font: TEXT,
        ..Default::default()
    };
    let mut ui = iced_test::Simulator::with_size(settings, (1280., height), app.view());
    if let Some(at) = mouse {
        ui.point_at(at);
        ui.simulate([iced::Event::Mouse(iced::mouse::Event::CursorMoved { position: at.into() })]);
    }
    assert!(ui.snapshot(&Theme::Light).unwrap().matches_image(to.join(name)).unwrap(), "remove the old pictures first");
}

#[test]
fn changing_our_own_picture() {
    let (rt, at) = server(None);
    let mut ann = Person::joins(&rt, &at, "ann");
    let mut ben = Person::joins(&rt, &at, "ben");
    let dir = Folder::new("face");
    let me = ben.home().s.me;
    let face = move |a: &App| {
        let h = a.home.as_ref().unwrap();
        h.user(me).and_then(face_path).and_then(|p| h.pictures.get(&p).cloned().flatten())
    };
    ann.until("Ann hears of Ben", |a| a.home.as_ref().unwrap().user(me).is_some());
    // The middle of a wide photo: orange, with grey at both sides
    let photo = dir.0.join("photo.png");
    ::image::RgbImage::from_fn(900, 300, |x, _| ::image::Rgb(if (300..600).contains(&x) { [255, 77, 0] } else { [90, 90, 90] })).save(&photo).unwrap();

    ben.click("ben");
    assert!(ben.sees("Choose picture") && !ben.sees("Remove"));
    ben.does(Message::NewFace(Some(photo.clone())));
    ben.until("he sees it first", |a| a.home.as_ref().unwrap().own.as_ref().is_some_and(|o| o.new.is_some()));
    assert!(face(&ben.app).is_none(), "nothing changes before it is saved");
    ben.click("Cancel");
    assert!(ben.home().own.is_none());
    ben.does(Message::NewFace(Some(photo)));
    ben.until("he sees it first", |a| a.home.as_ref().unwrap().own.is_some());
    // The button is drawn, so it has no text to find
    ben.does(Message::SetFace(true));
    ben.until("it is saved", |a| a.home.as_ref().unwrap().own.is_none());
    ann.until("Ann sees it", |a| face(a).is_some());
    for a in [&ann.app, &ben.app] {
        let all = drawn(&face(a).unwrap()).unwrap().into_rgba8();
        assert_eq!(all.width(), all.height());
        assert!(all.pixels().all(|p| p.0[0] > 200), "only the middle");
    }

    ben.click("ben");
    ben.does(Message::NewFace(Some(dir.file("notes.png", b"not a picture"))));
    ben.until("the refusal", |a| a.note.as_deref().is_some_and(|n| n.starts_with("That is not a picture")));
    ben.click("Remove");
    ben.until("it is gone", |a| face(a).is_none() && a.home.as_ref().unwrap().own.is_none());
    ann.until("for Ann too", |a| face(a).is_none());
}

/// The server takes 200 KB. Noise is what gets smaller the least.
#[test]
fn any_picture_becomes_a_small_square() {
    let dir = Folder::new("squares");
    let mut n = 1u32;
    let mut noise = || {
        n = n.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (n >> 24) as u8
    };
    let (a, b, c) = (dir.0.join("a.png"), dir.0.join("b.png"), dir.0.join("c.png"));
    ::image::RgbImage::from_fn(256, 256, |_, _| ::image::Rgb([noise(), noise(), noise()])).save(&a).unwrap();
    ::image::RgbaImage::from_fn(224, 240, |_, _| ::image::Rgba([noise(), noise(), noise(), noise()])).save(&b).unwrap();
    ::image::RgbImage::from_fn(900, 3, |_, _| ::image::Rgb([9, 9, 9])).save(&c).unwrap();
    for (path, side) in [(a, 256.), (b, 224.), (c, 3.)] {
        let (bytes, shown) = new_face(&path).unwrap();
        assert!(bytes.len() <= 200 * 1024, "{} bytes", bytes.len());
        assert_eq!((shown.w, shown.h), (side, side), "{path:?}");
    }
}

#[test]
#[ignore = "makes pictures to look at"]
fn pictures_of_our_own_picture() {
    let to = PathBuf::from(std::env::var("CHAT_LOOK").expect("CHAT_LOOK is a folder"));
    let (rt, at) = server(None);
    let mut ann = Person::joins(&rt, &at, "ann");
    ann.says("Cabin is booked for Friday");
    ann.until("it is sent", |a| texts(a).len() == 1);
    ann.does(Message::Own);
    look(&to, "face-none", &ann.app, 800.);
    let photo = to.join("photo.png");
    ::image::RgbImage::from_fn(900, 600, |x, y| ::image::Rgb([(x / 4) as u8, (y / 3) as u8, 160])).save(&photo).unwrap();
    ann.does(Message::NewFace(Some(photo)));
    ann.until("it can be saved", |a| a.home.as_ref().unwrap().own.as_ref().is_some_and(|o| o.new.is_some()));
    look(&to, "face-new", &ann.app, 800.);
    ann.does(Message::SetFace(true));
    ann.until("it is saved", |a| a.home.as_ref().unwrap().own.is_none());
    ann.does(Message::Own);
    look(&to, "face-set", &ann.app, 800.);
}

#[test]
#[ignore = "makes pictures to look at"]
fn pictures_of_a_call() {
    let to = PathBuf::from(std::env::var("CHAT_LOOK").expect("CHAT_LOOK is a folder"));
    let (rt, at) = server(None);
    let mut ann = in_call(&rt, &at);
    look(&to, "call-on", &ann.app, 800.);
    look_at(&to, "call-volume", &ann.app, 800., Some((500., 300.)));
    ann.does(Message::Noise);
    look(&to, "call-off", &ann.app, 800.);
}

#[test]
fn a_new_message_is_heard_unless_it_is_being_read() {
    let (rt, at) = server(None);
    let mut ann = Person::joins(&rt, &at, "ann");
    let mut ben = Person::joins(&rt, &at, "ben");
    let says = |ben: &mut Person, ann: &mut Person, what: &str| {
        ben.says(what);
        ben.until("Ben sees his own", |a| texts(a).iter().any(|t| *t == what));
        ann.until("Ann gets it", |a| texts(a).iter().any(|t| *t == what));
    };
    says(&mut ben, &mut ann, "one");
    assert!(ann.app.cues.is_empty(), "she is reading it");
    ann.does(Message::Focused(false));
    says(&mut ben, &mut ann, "two");
    assert_eq!(ann.app.cues, [Cue::Message]);
    assert!(ben.app.cues.is_empty(), "never for our own");
}

/// Closes the app and opens it again, on the same computer.
fn opens_again(p: Person, kept: &Keep) -> Person {
    let mut new = Person::at(&p.rt, "");
    let task = new.app.remember(p.app.prefs, kept.clone());
    drop(task);
    // The same as the task does
    let key = p.rt.block_on(kept.clone().get());
    new.does(Message::Kept(key));
    new
}

#[test]
fn people_stay_signed_in() {
    let (rt, at) = server(None);
    let place = Arc::new(std::sync::Mutex::new(None));
    let kept = Keep::Here(place.clone());
    let key = || rt.block_on(kept.clone().get());
    let inside = |a: &App| a.home.as_ref().is_some_and(|h| h.now.is_some() && !h.users.is_empty());
    let mut ann = Person::at(&rt, &at);
    let _ = ann.app.remember(Prefs::default(), kept.clone());
    assert!(!ann.app.gate.busy && ann.app.gate.server == at, "another server than the last time");
    ann.click("I have an invite code");
    for m in [Message::User("ann".into()), Message::Pass("correct horse".into()), Message::Invite(INVITE.into()), Message::Enter] {
        ann.does(m);
    }
    ann.until("she is in", inside);
    let first = key().expect("it is kept");
    assert!(!format!("{first:?}").contains(&*first.token));

    // The next time she just is
    let mut ann = opens_again(ann, &kept);
    ann.until("she is in again", inside);
    assert_eq!((ann.home().user(ann.home().s.me).unwrap().display_name.as_str(), ann.app.gate.user.as_str()), ("ann", "ann"));

    // Without a connection the key stays, and she can try again
    let server = std::mem::replace(&mut ann.app.prefs.server, "127.0.0.1:1".into());
    let gone = Key { server: "http://127.0.0.1:1".into(), ..first.clone() };
    *place.lock().unwrap() = Some(gone.clone());
    let mut ann = opens_again(ann, &kept);
    ann.until("it is not there", |a| a.gate.why.is_some());
    assert_eq!((ann.app.gate.why.as_deref(), key()), (Some("Can't reach the server."), Some(gone)));
    assert!(ann.app.gate.old_key().is_some() && ann.app.home.is_none());

    // A key never goes to another server than its own
    ann.app.prefs.server = server;
    let mut ann = opens_again(ann, &kept);
    assert!(ann.app.gate.key.is_none() && !ann.app.gate.busy);
    *place.lock().unwrap() = Some(first.clone());
    ann.does(Message::Kept(Some(first.clone())));
    ann.until("she is in once more", inside);

    // Signing out ends it here and on the server
    ann.does(Message::SignOut);
    assert_eq!(key(), None);
    ann.until("the server knows", |_| rt.block_on(net::resume(first.clone())).is_err_and(|f| f.signed_out));
    // An old copy of the key is refused and thrown away, and the name is still there
    *place.lock().unwrap() = Some(first);
    let mut ann = opens_again(ann, &kept);
    ann.until("an answer", |a| !a.gate.busy);
    assert_eq!((ann.app.gate.why.as_deref(), ann.app.gate.user.as_str(), key()), (Some("Please sign in again."), "ann", None));
    ann.does(Message::Pass("correct horse".into()));
    ann.does(Message::Enter);
    ann.until("she is in with her password", inside);
}

#[test]
fn the_window_has_an_icon() {
    assert!(icon().is_some());
}

#[test]
fn people_call_on_each_other_by_name() {
    let (rt, at) = server(None);
    // The first one to join is an admin
    let mut ann = Person::joins(&rt, &at, "ann");
    let mut ben = Person::joins(&rt, &at, "ben");
    let mut bea = Person::joins(&rt, &at, "bea");
    ann.until("everyone is there", |a| a.home.as_ref().unwrap().users.len() == 3);
    let offered = |p: &Person| p.home().suggested().map(|s| s.1.iter().map(|n| n.0.to_owned()).collect::<Vec<_>>()).unwrap_or_default();
    ann.writes("Hi @");
    assert_eq!(offered(&ann), ["bea", "ben", "everyone"], "not herself");
    ann.writes("Hi @be");
    assert_eq!(offered(&ann), ["bea", "ben"]);
    assert!(ann.sees("@ben"));
    ann.does(Message::NextName(true));
    ann.does(Message::Name(ann.home().suggest.at));
    assert_eq!(written(&ann.home().drafts[&ann.home().now.unwrap()].text), "Hi @ben");
    assert!(offered(&ann).is_empty());
    ann.does(Message::NextName(true));
    // Ben is somewhere else, and only wants to hear of what is for him
    for p in [&mut ben, &mut bea] {
        p.app.prefs.hear = Hear::Personal;
        p.does(Message::Options);
        assert!(p.sees("Mentions and direct messages"));
    }
    ann.does(Message::Send);
    let unread = |a: &App| a.home.as_ref().unwrap().channels.iter().map(|c| c.unread).sum::<u32>();
    for p in [&mut ben, &mut bea] {
        p.until("it is there", |a| unread(a) == 1);
    }
    assert_eq!((ben.app.cues.as_slice(), bea.app.cues.as_slice()), ([Cue::Mention].as_slice(), [].as_slice()));
    assert!(ben.sees("@1") && !bea.sees("@1"));
    ben.does(Message::BackToChat);
    assert!(ben.home().called.is_empty() && unread(&ben.app) == 0);
    // Everyone, but only from an admin
    ben.writes("@every");
    assert!(offered(&ben).is_empty());
    ann.says("@everyone Dinner?");
    bea.until("it is there", |a| unread(a) == 2);
    assert_eq!(bea.app.cues, [Cue::Mention]);
    // Closed until something else is typed
    ann.writes("@b");
    ann.does(Message::NoNames);
    assert!(offered(&ann).is_empty());
    ann.writes("@be");
    assert_eq!(offered(&ann).len(), 2);
    // In a direct message there is only the other person
    let id = ann.home().users.iter().find(|u| u.username == "ben").unwrap().id;
    ann.does(Message::Direct(id));
    ann.until("it is open", |a| a.home.as_ref().is_some_and(|h| h.channel(h.now.unwrap()).unwrap().dm));
    ann.writes("@");
    assert_eq!(offered(&ann), ["ben"]);
}

/// Pretends that a call goes on, without a call server.
fn is_in_the_call(p: &mut Person) {
    // What the server says about the missing call server is not for this one
    p.app.calls += 1;
    p.does(Message::Voice(p.app.calls, Event::Joined));
}

#[test]
fn a_call_rings_for_the_other_person() {
    let (rt, at) = server(None);
    let mut ann = Person::joins(&rt, &at, "ann");
    let mut ben = Person::joins(&rt, &at, "ben");
    ann.until("Ben is there", |a| a.home.as_ref().unwrap().users.len() == 2);
    let id = ann.home().users.iter().find(|u| u.username == "ben").unwrap().id;
    ann.does(Message::Direct(id));
    ann.until("it is open", |a| a.home.as_ref().is_some_and(|h| h.channel(h.now.unwrap()).unwrap().dm));
    let dm = ann.home().now.unwrap();
    let calls = |ann: &mut Person, ben: &mut Person| {
        ann.does(Message::Call(dm));
        is_in_the_call(ann);
        ann.until("it rings", |a| a.call.as_ref().is_some_and(|c| matches!(c.ringing, Some((_, Some(_))))));
        ben.until("Ben hears it", |a| a.ring.is_some());
    };
    ann.click("Call");
    ann.does(Message::Leave);
    calls(&mut ann, &mut ben);
    assert!(ann.sees("Ringing") && ben.sees("ANN IS CALLING"));
    assert_eq!((ann.app.cues.last(), ben.app.cues.last()), (Some(&Cue::Ring), Some(&Cue::Ring)));

    // Ann gives up
    ann.does(Message::Leave);
    ben.until("it stops", |a| a.ring.is_none());
    assert!(!ann.app.rings());

    // Ben does not want to, and Ann hears nobody
    calls(&mut ann, &mut ben);
    ben.does(Message::Answer(false));
    assert!(!ben.app.rings() && ben.app.call.is_none());
    ann.app.call.as_mut().unwrap().ringing = Some((id, Some(Instant::now())));
    ann.does(Message::Ringing);
    assert!(ann.sees("No answer") && ann.sees("Ring again") && !ann.app.rings());

    // For a while he hears nothing of her
    drop(ben.app.rung(dm, ann.home().s.me, "ann".into()));
    assert!(ben.app.ring.is_none());
    ben.app.not_now.clear();

    // She tries again without leaving, and he answers
    ann.does(Message::Call(dm));
    ben.until("Ben hears it", |a| a.ring.is_some());
    ben.until("he has the channel", |a| a.home.as_ref().unwrap().channel(dm).is_some());
    ben.does(Message::Answer(true));
    assert_eq!((ben.app.call.as_ref().unwrap().channel, ben.app.view, ben.app.rings()), (dm, View::Call, false));
    is_in_the_call(&mut ben);
    let who = |name: &str, me| voice::Person { id: name.into(), name: name.into(), me, talking: false, muted: false };
    ann.does(Message::Voice(ann.app.calls, Event::People(vec![who("ben", false), who("ann", true)])));
    assert!(!ann.app.rings() && !ann.sees("Ring again"));
}

#[test]
fn what_someone_set_is_used_and_kept() {
    let (rt, at) = server(None);
    let folder = Folder::new("settings");
    let file = Some(folder.0.join("app.json"));
    let mut ann = in_call(&rt, &at);
    ann.app.prefs.file = file.clone();
    ann.does(Message::Set(Set::Person("7".into(), 0.5)));
    assert!(ann.app.prefs.people.values().eq([&0.5]));
    ann.does(Message::Options);
    for name in ["None", "Off"] {
        ann.click(name);
    }
    ann.does(Message::Set(Set::Sounds(0.25)));
    ann.does(Message::Set(Set::Done { try_it: true }));
    assert_eq!(ann.app.cues.last(), Some(&Cue::Message));
    let kept = Prefs::load(file);
    assert_eq!(kept, ann.app.prefs);
    assert_eq!((kept.hear, kept.noise_filter, kept.sounds, kept.people.len()), (Hear::Nothing, false, 0.25, 1));
    // As it was made needs no note
    ann.does(Message::Set(Set::Person("7".into(), 1.)));
    assert!(ann.app.prefs.people.is_empty());
}

#[test]
#[ignore = "makes pictures to look at"]
fn pictures_of_names_settings_and_ringing() {
    let to = PathBuf::from(std::env::var("CHAT_LOOK").expect("CHAT_LOOK is a folder"));
    let (rt, at) = server(None);
    let mut ann = Person::joins(&rt, &at, "ann");
    let mut ben = Person::joins(&rt, &at, "ben");
    let _bea = Person::joins(&rt, &at, "bea");
    ann.until("everyone is there", |a| a.home.as_ref().unwrap().users.len() == 3);
    ben.until("everyone is there", |a| a.home.as_ref().unwrap().users.len() == 3);
    ben.says("Hey @ann, are you coming on Friday?");
    ann.until("it is there", |a| texts(a).len() == 1);
    ann.says("Yes! @ben can you bring @bea too");
    ann.says("@everyone Dinner is at eight");
    ben.until("they are there", |a| texts(a).len() == 3);
    ann.until("they are there", |a| texts(a).len() == 3);
    ann.writes("Thanks @");
    look(&to, "names-ann", &ann.app, 800.);
    look(&to, "names-ben", &ben.app, 800.);
    ann.app.devices = [vec![("a".into(), "Microphone (USB Audio)".into())], vec![("b".into(), "Headphones".into()), ("c".into(), "Monitor".into())]];
    ann.app.prefs.speakers = Some("b".into());
    ann.does(Message::Options);
    look(&to, "settings", &ann.app, 1000.);
    ann.app.ring = Some(Ring { channel: 1, from: 2, name: "Ben".into(), until: Instant::now() });
    ann.does(Message::BackToChat);
    look(&to, "ring", &ann.app, 800.);
}

#[test]
fn nothing_is_read_while_nobody_looks() {
    let (rt, at) = server(None);
    let (mut ann, mut ben) = (Person::joins(&rt, &at, "ann"), Person::joins(&rt, &at, "ben"));
    ann.does(Message::Focused(false));
    ben.says("anyone there, @ann?");
    let open = |a: &App| {
        let h = a.home.as_ref().unwrap();
        (h.channel(h.now.unwrap()).unwrap().unread, h.called.contains(&h.now.unwrap()))
    };
    ann.until("it arrives", |a| texts(a).contains(&"anyone there, @ann?"));
    assert_eq!(open(&ann.app), (1, true));
    ann.does(Message::Focused(true));
    assert_eq!(open(&ann.app), (0, false));
}

#[test]
fn an_edit_is_sent_even_if_its_message_is_no_longer_loaded() {
    let (rt, at) = server(None);
    let mut ann = Person::joins(&rt, &at, "ann");
    ann.says("teh");
    ann.until("it is sent", |a| texts(a).contains(&"teh"));
    let id = ann.number("teh");
    ann.does(Message::Edit(id));
    ann.writes("the");
    let now = ann.home().now.unwrap();
    ann.app.home.as_mut().unwrap().logs.get_mut(&now).unwrap().msgs.clear();
    ann.does(Message::Send);
    ann.until("it is saved", |a| a.home.as_ref().unwrap().editing.is_none());
    let page = rt.block_on(ann.home().s.clone().history(now, None)).unwrap();
    assert!(page.messages.iter().any(|m| m.content == "the"));
}

#[test]
fn only_the_newest_messages_stay_in_memory() {
    let (rt, at) = server(None);
    let mut ann = Person::joins(&rt, &at, "ann");
    ann.says("hello");
    ann.until("it is there", |a| messages(a).len() == 1);
    let (now, m) = (ann.home().now.unwrap(), messages(&ann.app)[0].clone());
    let h = ann.app.home.as_mut().unwrap();
    let fill = |h: &mut Home, ids: std::ops::Range<i64>| ids.for_each(|id| h.put(Msg { id, ..m.clone() }));
    let count = |h: &Home| h.logs[&now].msgs.len();
    fill(h, 1000..2000);
    assert!((KEPT..2 * KEPT).contains(&count(h)) && h.logs[&now].more);
    assert_eq!(*h.logs[&now].msgs.keys().next_back().unwrap(), 1999);
    // Not while someone looks at older ones, but when they leave
    h.logs.get_mut(&now).unwrap().back = true;
    fill(h, 2000..3000);
    assert!(count(h) >= 1000);
    let first = *h.logs[&now].msgs.keys().next().unwrap();
    drop(ann.app.update(Message::Open(now + 1)));
    let h = ann.app.home.as_ref().unwrap();
    assert_eq!(count(h), KEPT);
    // An older page that was on its way would leave a gap
    let page = Page { messages: vec![Msg { id: 1, ..m.clone() }], has_more: false };
    drop(ann.app.update(Message::History(now, Some(first), Ok(page))));
    let h = ann.app.home.as_ref().unwrap();
    assert!(count(h) == KEPT && h.logs[&now].more);
}

#[test]
fn a_shared_screen_is_watched_only_while_it_is_looked_at() {
    use iced::futures::{FutureExt, StreamExt};
    use livekit::webrtc::video_frame::I420Buffer;
    let feed = Arc::<Feed>::default();
    let mut news = Box::pin(video::Watched(feed.clone()).news());
    assert!(feed.watched() && news.next().now_or_never().is_none());
    for _ in 0..3 {
        feed.put(&I420Buffer::new(4, 2));
    }
    let heard = std::iter::from_fn(|| news.next().now_or_never()).count();
    assert!((1..3).contains(&heard), "late pictures are skipped: {heard}");
    let p = feed.latest().unwrap();
    assert_eq!((p.w, p.h, p.px.len()), (4, 2, 32));
    drop(news);
    assert!(!feed.watched());
}
