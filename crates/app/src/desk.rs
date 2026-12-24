//! The dashboard, where admins look after the server. The server's own web page has the same: `web/admin.js`.

use super::*;
use iced::widget::{checkbox, column};
use reqwest::Method;
use serde_json::{Value, json};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Tab {
    Overview,
    People,
    Invites,
    Channels,
    Settings,
    Activity,
}

const TABS: [(Tab, &str); 6] = [
    (Tab::Overview, "Overview"),
    (Tab::People, "People"),
    (Tab::Invites, "Invites"),
    (Tab::Channels, "Channels"),
    (Tab::Settings, "Settings"),
    (Tab::Activity, "Activity"),
];

/// Something to ask of the server, and what to say when it is done.
#[derive(Clone, PartialEq, Debug)]
pub struct Do {
    method: Method,
    path: String,
    body: Value,
    said: &'static str,
}

pub fn act(method: Method, path: impl Into<String>, body: Value, said: &'static str) -> Do {
    Do { method, path: path.into(), body, said }
}
pub fn set(body: Value) -> Do {
    act(Method::PATCH, "admin/settings", body, "Saved")
}

#[derive(Clone, Debug)]
pub enum Act {
    Go(Tab),
    /// What the server has for a tab: its answers in the order of `Tab::wants`.
    Got(u32, Answer<Vec<Value>>),
    Type(&'static str, String),
    Others(bool),
    /// Opens or closes what can be changed about one person or channel.
    Open(i64),
    /// Asks once more before something that hurts.
    Sure(Option<Do>),
    Do(Do),
    Done(Do, Answer<Value>),
    Copy(String),
    Browse(&'static str),
}

pub struct Desk {
    pub tab: Tab,
    /// Counts what we ask for, so that late answers are ignored.
    pub turn: u32,
    pub got: Vec<Value>,
    pub typed: HashMap<&'static str, String>,
    pub others: Option<bool>,
    pub open: Option<i64>,
    pub sure: Option<Do>,
    pub busy: bool,
    /// One-person codes made just now. The server can't show them again.
    pub codes: Vec<String>,
}

impl Default for Desk {
    fn default() -> Self {
        Desk { tab: Tab::Overview, turn: 0, got: vec![], typed: HashMap::new(), others: None, open: None, sure: None, busy: false, codes: vec![] }
    }
}

impl Tab {
    fn wants(self) -> &'static [&'static str] {
        match self {
            Tab::Overview => &["admin/overview", "uploads/state"],
            Tab::People => &["users"],
            Tab::Invites | Tab::Settings => &["admin/overview", "admin/settings"],
            Tab::Channels => &["channels"],
            Tab::Activity => &["admin/audit?limit=200"],
        }
    }
}

const NUMBERS: [(&str, &str, &str); 5] = [
    ("maxUploadMb", "Biggest file, in MB", "0 means no limit."),
    ("approvalGb", "Files bigger than this many GB need an admin", "0 means they never do."),
    ("burstGb", "Pause uploads after this many GB", "Stops someone from filling the server's disk. 0 means never."),
    ("burstMinutes", "within this many minutes", ""),
    ("retentionDays", "Delete messages and files after this many days", "0 keeps everything. Pinned messages stay. What is deleted can't be brought back."),
];

fn string(v: &Value) -> String {
    v.as_str().map_or_else(|| v.to_string(), str::to_owned)
}
fn port(s: &Value) -> &str {
    s["addr"].as_str().and_then(|a| a.rsplit_once(':')).map_or("", |a| a.1)
}
fn open_to_others(o: &Value) -> bool {
    o["otherComputers"] == true
}
/// A setting that comes from the server's environment can't be changed here.
fn fixed(s: &Value, key: &str) -> bool {
    s["fixed"].as_array().is_some_and(|all| all.iter().any(|k| k == key))
}
fn plural(n: i64, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

impl App {
    pub fn desk(&mut self, m: Act) -> Task<Message> {
        let Some(h) = self.home.as_mut().filter(|h| h.admin()) else { return Task::none() };
        let d = &mut h.desk;
        match m {
            Act::Go(tab) => {
                let codes = std::mem::take(&mut d.codes);
                *d = Desk { tab, turn: d.turn, codes: if tab == Tab::Invites { codes } else { vec![] }, ..Default::default() };
                self.view = View::Desk;
                return self.fetch_desk(0);
            }
            Act::Got(turn, _) if turn != d.turn => {}
            Act::Got(_, Ok(got)) => {
                d.got = got;
                if d.tab == Tab::Settings {
                    let s = &d.got[1];
                    for key in NUMBERS.iter().map(|n| n.0).chain(["name", "livekitUrl"]) {
                        d.typed.entry(key).or_insert_with(|| string(&s[key]));
                    }
                    d.typed.entry("port").or_insert_with(|| port(s).to_owned());
                    d.others.get_or_insert(open_to_others(&d.got[0]));
                }
            }
            Act::Got(_, Err(f)) => self.fail(f),
            Act::Type(key, s) => {
                d.typed.insert(key, s);
                // The question was about what was typed before
                d.sure = None;
            }
            Act::Others(on) => (d.others, d.sure) = (Some(on), None),
            Act::Open(id) => {
                d.sure = None;
                d.open = Some(id).filter(|_| d.open != Some(id));
                let found = d.got.first().and_then(|g| g["users"].as_array().or(g["channels"].as_array())?.iter().find(|x| x["id"] == id));
                if let Some(x) = found {
                    let known = |key: &str| x[key].as_str().unwrap_or_default().to_owned();
                    d.typed.extend([("person", known("displayName")), ("password", String::new()), ("channel", known("name")), ("topic", known("topic"))]);
                }
            }
            Act::Sure(what) => d.sure = what,
            Act::Do(_) if d.busy => {}
            Act::Do(what) => {
                (d.busy, d.sure) = (true, None);
                let (s, w) = (h.s.clone(), what.clone());
                return self.ask(async move { s.act(w.method, &w.path, w.body).await }, move |a| Message::Desk(Act::Done(what.clone(), a)));
            }
            Act::Done(_, Err(f)) => {
                d.busy = false;
                self.fail(f);
            }
            Act::Done(what, Ok(answer)) => {
                d.busy = false;
                d.open = None;
                self.note = (!what.said.is_empty()).then(|| what.said.into());
                match what.path.as_str() {
                    "admin/invites" => d.codes = answer["code"].as_str().map(|c| [std::mem::take(&mut d.codes), vec![c.to_owned()]].concat()).unwrap_or_default(),
                    "admin/settings" => {
                        let (was, is) = (d.got.get(1).map(|s| port(s).to_owned()).unwrap_or_default(), port(&answer).to_owned());
                        let changed: Vec<&str> = what.body.as_object().into_iter().flatten().map(|(k, _)| k.as_str()).collect();
                        // What was typed in the other parts is not saved yet, so it stays
                        d.typed.retain(|k, _| !changed.contains(k) && (*k != "port" || !changed.contains(&"addr")));
                        if changed.contains(&"addr") {
                            d.others = None;
                        }
                        h.s.title = answer["name"].as_str().unwrap_or(&h.s.title).to_owned();
                        h.search.can = None;
                        if was != is && let Some(new) = h.s.at_port(&was, &is) {
                            self.gate.server = new;
                            self.sign_out(Some("The server answers on another port now. Sign in again.".into()));
                            return Task::none();
                        }
                    }
                    "channels" => d.typed.clear(),
                    _ => {}
                }
                // The call server needs a moment to start, and the chat server to move
                return self.fetch_desk(if what.path.starts_with("admin/settings") || what.path == "admin/calls" { 1500 } else { 0 });
            }
            Act::Copy(s) => {
                self.note = Some("Copied".into());
                return iced::clipboard::write(s);
            }
            Act::Browse(url) => {
                if net::browse(url).is_err() {
                    self.note = Some(format!("Could not open a browser. The address is {url}"));
                }
            }
        }
        Task::none()
    }

    fn fetch_desk(&mut self, wait: u64) -> Task<Message> {
        let Some(h) = &mut self.home else { return Task::none() };
        h.desk.turn += 1;
        let (s, turn, wants) = (h.s.clone(), h.desk.turn, h.desk.tab.wants());
        let all = async move {
            tokio::time::sleep(Duration::from_millis(wait)).await;
            iced::futures::future::try_join_all(wants.iter().map(|path| s.act(Method::GET, path, Value::Null))).await
        };
        self.ask(all, move |a| Message::Desk(Act::Got(turn, a)))
    }

    // What it looks like

    pub fn desk_view<'a>(&'a self, h: &'a Home) -> Element<'a, Message> {
        let d = &h.desk;
        let rule = || container(space()).width(Fill).height(2).style(move |_| container::background(self.ink()));
        let tabs = TABS.iter().map(|(tab, name)| {
            let here = *tab == d.tab;
            let b = plain(container(mono(*name, 14., if here { BLACK } else { self.ink() })).center_y(Fill)).height(Fill).padding([0, 14]).on_press(Message::Desk(Act::Go(*tab)));
            if here { container(b).style(|_| container::background(ORANGE)).into() } else { b.into() }
        });
        let head = row![container(wide("DASHBOARD", 20., self.ink())).center_y(Fill).padding([0, 14]), Row::with_children(tabs)].height(50).padding([0, 14]);
        let inside = if d.got.len() < d.tab.wants().len() {
            column![mono("Loading", 14., self.faint())]
        } else {
            match d.tab {
                Tab::Overview => self.overview(h, &d.got[0], &d.got[1]),
                Tab::People => self.everyone(h, &d.got[0]),
                Tab::Invites => self.invites(h, &d.got[0], &d.got[1]),
                Tab::Channels => self.rooms(d, &d.got[0]),
                Tab::Settings => self.settings(h, &d.got[0], &d.got[1]),
                Tab::Activity => self.activity(&d.got[0]),
            }
        };
        let page = scrollable(container(inside.width(Fill).spacing(14).max_width(760)).padding([24, 28])).width(Fill).height(Fill);
        fill(self.paper(), column![head, rule(), page]).into()
    }

    fn overview<'a>(&'a self, h: &'a Home, o: &'a Value, u: &'a Value) -> Column<'a, Message> {
        let calls = match (&o["calls"], &o["callsAnswer"]) {
            (Value::Bool(true), Value::Bool(true)) => "On",
            (Value::Bool(true), _) => "The call server does not answer. See Settings.",
            _ => "Off",
        };
        let up = o["upSeconds"].as_i64().unwrap_or(0);
        let up = match up {
            0..3600 => plural(up / 60, "minute", "minutes"),
            3600..86400 => plural(up / 3600, "hour", "hours"),
            _ => plural(up / 86400, "day", "days"),
        };
        let reach = match (h.s.public(), open_to_others(o)) {
            (Some(_), _) => "Anyone with the address",
            (None, true) => "Computers on your network",
            (None, false) => "Only the server's own computer. Change it in Settings.",
        };
        let facts = [
            ("Address for the app", self.address(h, o)),
            ("Who can connect", reach.into()),
            ("Online now", format!("{} of {}", o["online"], plural(o["people"].as_i64().unwrap_or(0), "person", "people"))),
            ("Messages", o["messages"].to_string()),
            ("Files", format!("{} ({})", o["files"], size(o["fileBytes"].as_u64().unwrap_or(0)))),
            ("Calls", calls.into()),
            ("Running for", up),
            ("Version", string(&o["version"])),
        ];
        let facts = facts.into_iter().map(|(name, what)| row![container(self.quiet(name)).width(190), self.line(what)].into());
        let paused = u["paused"] == true;
        column![
            paused.then(|| column![
                self.strong("Uploads are paused."),
                self.line(u["reason"].as_str().unwrap_or_default().to_owned()),
                cut_button("Turn uploads on", 190., ORANGE, Message::Desk(Act::Do(act(Method::POST, "uploads/resume", Value::Null, "Uploads are on again")))),
            ].spacing(10)),
            Column::with_children(facts).spacing(10),
            (!paused).then(|| self.careful(&h.desk, "Pause uploads", "Nobody can send files until you turn this on again.", act(Method::POST, "uploads/pause", Value::Null, "Uploads are paused"), None)),
        ]
    }

    fn everyone<'a>(&'a self, h: &'a Home, got: &'a Value) -> Column<'a, Message> {
        let d = &h.desk;
        let mut list = column![].spacing(14);
        for u in got["users"].as_array().into_iter().flatten() {
            let id = u["id"].as_i64().unwrap_or(0);
            let (name, admin, off) = (string(&u["displayName"]), u["role"] == "admin", u["disabled"] == true);
            let timed = u["timeoutUntil"].as_i64();
            let about = [
                if u["owner"] == true { Some("owner".into()) } else { admin.then(|| "admin".into()) },
                off.then(|| "account off".into()),
                timed.map(|t| format!("timed out until {}", when(t).format("%B %-d, %H:%M"))),
                (u["online"] == true).then(|| "online".into()),
            ];
            let about: Vec<String> = about.into_iter().flatten().collect();
            let mut line = row![self.strong(name.clone()), self.quiet(string(&u["username"])), container(self.quiet(about.join(", "))).width(Fill)].spacing(12).align_y(Center);
            let other = id != h.s.me && u["owner"] != true;
            if other {
                line = line.push(self.link(if d.open == Some(id) { "Close" } else { "Change" }, Act::Open(id)));
            }
            list = list.push(line);
            if other && d.open == Some(id) {
                let put = |what: &str, body, said| act(Method::PUT, format!("users/{id}/{what}"), body, said);
                let manage = |what: &str, body, said| act(Method::PUT, format!("admin/users/{id}/{what}"), body, said);
                let role = if admin {
                    self.careful(d, "Remove admin", format!("Take admin rights from {name}?"), put("role", json!({ "role": "member" }), "Saved"), None)
                } else {
                    self.careful(d, "Make admin", format!("{name} could then do everything you can here."), put("role", json!({ "role": "admin" }), "Saved"), None)
                };
                let time = if timed.is_some() {
                    self.link("End time-out", Act::Do(put("timeout", json!({ "minutes": 0 }), "Saved")))
                } else {
                    self.link("Time out for an hour", Act::Do(put("timeout", json!({ "minutes": 60 }), "They can read, but not post, for an hour")))
                };
                let account = if off {
                    self.link("Turn account on", Act::Do(put("disabled", json!({ "disabled": false }), "Saved")))
                } else {
                    let ask = format!("{name} will be signed out and can't come back until you turn it on.");
                    self.careful(d, "Turn account off", ask, put("disabled", json!({ "disabled": true }), "Saved"), None)
                };
                let typed = |key| d.typed.get(key).cloned().unwrap_or_default();
                let password = manage("password", json!({ "newPassword": typed("password") }), "Saved. They are signed out everywhere and sign in with the new password.");
                let rename = manage("display-name", json!({ "displayName": typed("person") }), "Saved");
                let form = column![
                    role,
                    time,
                    account,
                    row![self.input(d, "password", "New password", "", false), cut_button("Set password", 150., ORANGE, Message::Desk(Act::Do(password)))].spacing(12).align_y(iced::Bottom),
                    row![self.input(d, "person", "Name people see", "", false), cut_button("Rename", 150., ORANGE, Message::Desk(Act::Do(rename)))].spacing(12).align_y(iced::Bottom),
                ];
                list = list.push(form.spacing(12).padding(iced::Padding { left: 20., bottom: 14., ..iced::Padding::ZERO }));
            }
        }
        list
    }

    fn invites<'a>(&'a self, h: &'a Home, o: &'a Value, s: &'a Value) -> Column<'a, Message> {
        let d = &h.desk;
        let code = |code: String| {
            let boxed = container(text(code.clone()).font(MONO).size(17).color(self.ink())).padding([8, 12]).style(move |_| container::Style::default().border(iced::border::width(2).color(self.ink())));
            row![boxed, self.link("Copy", Act::Copy(code))].spacing(14).align_y(Center)
        };
        let left = o["openInvites"].as_i64().unwrap_or(0);
        let all = string(&s["inviteCode"]);
        let everyone: Element<'a, Message> = if fixed(s, "inviteCode") {
            self.quiet("It is set by an environment variable on the server.").into()
        } else {
            self.careful(d, "Change it", "The code above stops working.", act(Method::POST, "admin/invite-code", Value::Null, "There is a new code"), None)
        };
        column![
            self.line("To join, people open the app, choose \"I have an invite code\", and enter this address and a code."),
            code(self.address(h, o)),
            (h.s.public().is_none() && !open_to_others(o)).then(|| self.strong("Only the server's own computer can connect for now. Change that in Settings.")),
            self.title_of("FOR ONE PERSON"),
            self.line("A code that makes one account. It is only shown now."),
            Column::with_children(d.codes.iter().map(|c| code(c.clone()).into())).spacing(10),
            cut_button("Make a code", 160., ORANGE, Message::Desk(Act::Do(act(Method::POST, "admin/invites", Value::Null, "")))),
            (left > 0).then(|| self.quiet(format!("{} not used yet.", plural(left, "code is", "codes are")))),
            (left > 0).then(|| self.careful(d, "Cancel unused codes", "Every one-person code that nobody used stops working.", act(Method::DELETE, "admin/invites", Value::Null, "Cancelled"), None)),
            self.title_of("FOR EVERYONE"),
            self.line("Anyone with this code can make an account, any number of times. Change it if it got out. People who already joined stay."),
            code(all),
            everyone,
        ]
    }

    fn rooms<'a>(&'a self, d: &'a Desk, got: &'a Value) -> Column<'a, Message> {
        let typed = |key| d.typed.get(key).cloned().unwrap_or_default();
        let mut list = column![].spacing(14);
        for c in got["channels"].as_array().into_iter().flatten().filter(|c| c["dm"] != true && c["serverId"].is_null()) {
            let id = c["id"].as_i64().unwrap_or(0);
            let (text, readonly) = (c["kind"] == "text", c["readonly"] == true);
            let about = [Some(if text { "text" } else { "voice" }), (c["private"] == true).then_some("private"), readonly.then_some("only admins write")];
            let about: Vec<_> = about.into_iter().flatten().collect();
            let mut line = row![self.strong(string(&c["name"])), container(self.quiet(about.join(", "))).width(Fill)].spacing(12).align_y(Center);
            if c["pins"] != true {
                line = line.push(self.link(if d.open == Some(id) { "Close" } else { "Change" }, Act::Open(id)));
            }
            list = list.push(line);
            if c["pins"] != true && d.open == Some(id) {
                let save = act(Method::PATCH, format!("channels/{id}"), json!({ "name": typed("channel"), "topic": typed("topic") }), "Saved");
                let who = act(Method::PATCH, format!("channels/{id}/access"), json!({ "readonly": !readonly }), "Saved");
                let gone = act(Method::DELETE, format!("channels/{id}"), Value::Null, "Deleted");
                let form = column![
                    row![self.input(d, "channel", "Name", "", false), self.input(d, "topic", "Topic", "", false), cut_button("Save", 90., ORANGE, Message::Desk(Act::Do(save)))].spacing(12).align_y(iced::Bottom),
                    text.then(|| self.link(if readonly { "Let everyone write" } else { "Only admins write" }, Act::Do(who))),
                    self.careful(d, "Delete", "This deletes the channel and everything in it for good.", gone, None),
                ];
                list = list.push(form.spacing(12).padding(iced::Padding { left: 20., bottom: 14., ..iced::Padding::ZERO }));
            }
        }
        let make = |kind: &str| Message::Desk(Act::Do(act(Method::POST, "channels", json!({ "name": typed("newName"), "topic": typed("newTopic"), "kind": kind }), "The channel is there")));
        list.push(self.title_of("NEW CHANNEL"))
            .push(row![self.input(d, "newName", "Name", "Lowercase letters, digits and dashes.", false), self.input(d, "newTopic", "Topic", "", false)].spacing(12))
            .push(row![cut_button("Make text channel", 200., ORANGE, make("text")), cut_button("Make voice channel", 210., ORANGE, make("voice"))].spacing(12))
    }

    fn settings<'a>(&'a self, h: &'a Home, o: &'a Value, s: &'a Value) -> Column<'a, Message> {
        let d = &h.desk;
        let typed = |key| d.typed.get(key).cloned().unwrap_or_default();
        let save = |what| cut_button("Save", 90., ORANGE, Message::Desk(Act::Do(what)));
        let env = "It is set by an environment variable on the server.";
        let name = column![self.input(d, "name", "Name of your community", if fixed(s, "name") { env } else { "" }, fixed(s, "name")), (!fixed(s, "name")).then(|| save(set(json!({ "name": typed("name") }))))].spacing(12);

        let connect: Element<'a, Message> = if fixed(s, "addr") {
            self.line(format!("The server answers on {}. That is set by an environment variable on the server.", string(&s["addr"]))).into()
        } else {
            let on = d.others.unwrap_or_default();
            let ip = s["addr"].as_str().and_then(|a| a.rsplit_once(':')).map_or("0.0.0.0", |a| a.0);
            let ip = match (on, open_to_others(o)) {
                (false, _) => "127.0.0.1",
                (true, true) => ip,
                (true, false) => "0.0.0.0",
            };
            let what = set(json!({ "addr": format!("{ip}:{}", typed("port").trim()) }));
            let ink = self.ink();
            let tick = checkbox(on).label("Let other computers connect").on_toggle(|on| Message::Desk(Act::Others(on))).font(TEXT).text_size(17).size(20).style(move |_, _| checkbox::Style {
                background: if on { VIOLET.into() } else { Color::TRANSPARENT.into() },
                icon_color: Color::WHITE,
                border: iced::border::width(2).color(ink),
                text_color: Some(ink),
            });
            let button = if !on && h.s.far() {
                self.careful(d, "", "You use this from another computer. You would lose the connection, and could only undo it on the server's own computer.", what, Some("Save"))
            } else {
                save(what)
            };
            column![tick, self.input(d, "port", "Port", "People have to type the new address if you change it.", false), button].spacing(12).into()
        };

        let giphy: Element<'a, Message> = if fixed(s, "giphyKeys") {
            self.line(format!("People can search Giphy for GIFs. {env}")).into()
        } else if s["giphyKeys"].as_i64().unwrap_or(0) > 0 {
            column![self.line("People can search Giphy for GIFs."), self.careful(d, "Remove the key", "Searching GIFs stops working.", set(json!({ "giphyKeys": "" })), None)].spacing(12).into()
        } else {
            column![
                self.line("Without a key people can still send their own GIFs. To search Giphy too, make a free key there and paste it here."),
                self.link("Open Giphy's page for keys", Act::Browse("https://developers.giphy.com/dashboard/")),
                row![self.input(d, "giphyKeys", "Giphy API key", "", false), save(set(json!({ "giphyKeys": typed("giphyKeys") })))].spacing(12).align_y(iced::Bottom),
            ].spacing(12).into()
        };

        let numbers = NUMBERS.iter().map(|(key, label, help)| self.input(d, key, label, if fixed(s, key) { env } else { help }, fixed(s, key)));
        let body: serde_json::Map<_, _> = NUMBERS.iter().filter(|n| !fixed(s, n.0)).map(|n| (n.0.to_owned(), json!(typed(n.0)))).collect();
        let (old, new) = (s["retentionDays"].as_i64().unwrap_or(0), typed("retentionDays").trim().parse::<i64>().unwrap_or(0));
        let what = set(Value::Object(body));
        let limits = if !fixed(s, "retentionDays") && new > 0 && (old == 0 || new < old) {
            self.careful(d, "", format!("Messages and files older than {} are deleted for good within a few hours.", plural(new, "day", "days")), what, Some("Save"))
        } else {
            save(what)
        };

        column![
            name,
            self.title_of("WHO CAN CONNECT"),
            connect,
            self.title_of("CALLS"),
            self.call_settings(d, o, s),
            self.title_of("GIF SEARCH"),
            giphy,
            self.title_of("FILES AND MESSAGES"),
            Column::with_children(numbers).spacing(12),
            limits,
        ]
    }

    fn call_settings<'a>(&'a self, d: &'a Desk, o: &'a Value, s: &'a Value) -> Column<'a, Message> {
        let typed = |key| d.typed.get(key).cloned().unwrap_or_default();
        let answers = o["callsAnswer"] == true;
        if fixed(s, "livekitKeys") {
            return column![self.line(format!("LiveKit is set up by environment variables on the server. It {}.", if answers { "answers" } else { "does not answer" }))];
        }
        let again = || self.link("Check again", Act::Go(Tab::Settings));
        let off = || self.careful(d, "Turn calls off", "Nobody can call or join a voice channel.", set(json!({ "livekitKeys": "", "livekitOwn": "0", "livekitUrl": "" })), None);
        let mut all = column![].spacing(12);
        if s["livekitOwn"] == true {
            let there = o["callsProgram"] == true;
            all = all.push(self.line(match (answers, there) {
                (true, _) => "Calls are on. The server runs LiveKit itself.",
                (_, true) => "LiveKit is starting. If this stays, look in livekit.log in the server's data folder.",
                _ => "Almost there. Calls need one more program, LiveKit. The server starts it as soon as it is there.",
            }));
            if !there {
                all = all
                    .push(self.line("1. Download LiveKit for the server's system and unpack it."))
                    .push(self.link("Open LiveKit's downloads", Act::Browse("https://github.com/livekit/livekit/releases")))
                    .push(self.line(format!("2. Put the livekit-server program in this folder on the server's computer: {}", string(&o["callsFolder"]))));
            }
            if !answers {
                all = all.push(again());
            }
            let url = self.input(d, "livekitUrl", "Address for calls from the internet", "For example wss://calls.example.com. Leave it empty if everyone is on your own network.", fixed(s, "livekitUrl"));
            let save = cut_button("Save", 90., ORANGE, Message::Desk(Act::Do(set(json!({ "livekitUrl": typed("livekitUrl") })))));
            return all.push(url).push(save).push(off());
        }
        if s["calls"] == true {
            all = all.push(self.line(if answers { "Calls are on, with a LiveKit server you run yourself." } else { "Your LiveKit server does not answer." }));
            return all.push((!answers).then(again)).push(off());
        }
        all = all
            .push(self.line("Calls and screen sharing use a free program called LiveKit. The server can run it for you."))
            .push(cut_button("Turn calls on", 170., ORANGE, Message::Desk(Act::Do(act(Method::POST, "admin/calls", Value::Null, "")))))
            .push(self.link("I run LiveKit myself", Act::Open(-1)));
        if d.open == Some(-1) {
            let what = set(json!({ "livekitKeys": typed("livekitKeys"), "livekitUrl": typed("livekitUrl") }));
            all = all
                .push(self.input(d, "livekitKeys", "Key and secret", "They look like \"key: secret\".", false))
                .push(self.input(d, "livekitUrl", "Address", "For example wss://calls.example.com. Leave it empty if it runs on the server's computer.", false))
                .push(cut_button("Save", 90., ORANGE, Message::Desk(Act::Do(what))));
        }
        all
    }

    fn activity<'a>(&'a self, got: &'a Value) -> Column<'a, Message> {
        let all = got["entries"].as_array().map_or(&[][..], Vec::as_slice);
        if all.is_empty() {
            return column![self.line("What admins do shows up here.")];
        }
        let lines = all.iter().map(|e| {
            let part = |key: &str| e[key].as_str().filter(|s| !s.is_empty());
            let more = part("detail").map(|d| format!(" ({d})")).unwrap_or_default();
            let line = format!("{} {}{}{more}", part("actor").unwrap_or("Someone"), part("did").unwrap_or_default(), part("target").map(|t| format!(" {t}")).unwrap_or_default());
            row![container(self.line(line)).width(Fill), self.quiet(when(e["at"].as_i64().unwrap_or(0)).format("%b %-d, %H:%M").to_string())].spacing(16).into()
        });
        Column::with_children(lines)
    }

    /// What to type in the app.
    fn address(&self, h: &Home, o: &Value) -> String {
        h.s.public().or(o["address"].as_str().map(str::to_owned)).unwrap_or_else(|| "Not known".into())
    }

    // Small building blocks

    fn line<'a>(&self, s: impl text::IntoFragment<'a>) -> iced::widget::Text<'a> {
        text(s).size(17).color(self.ink()).shaping(Shaping::Advanced)
    }
    fn strong<'a>(&self, s: impl text::IntoFragment<'a>) -> iced::widget::Text<'a> {
        self.line(s).font(bold())
    }
    fn quiet<'a>(&self, s: impl text::IntoFragment<'a>) -> iced::widget::Text<'a> {
        text(s).size(15).color(self.faint()).shaping(Shaping::Advanced)
    }
    fn title_of(&self, s: &'static str) -> Element<'static, Message> {
        let ink = self.ink();
        let rule = container(space()).width(Fill).height(2).style(move |_| container::background(ink));
        container(column![wide(s, 17., ink), rule].spacing(8)).padding(iced::Padding { top: 18., ..iced::Padding::ZERO }).into()
    }
    fn link(&self, label: &'static str, m: Act) -> Element<'static, Message> {
        let ink = self.ink();
        let line = container(space()).width(Fill).height(1).style(move |_| container::background(ink));
        let label = stack![container(mono(label, 15., ink)).padding(iced::Padding { bottom: 3., ..iced::Padding::ZERO }), container(line).height(Fill).align_y(iced::Bottom)];
        plain(label).padding([6, 0]).on_press(Message::Desk(m)).into()
    }
    /// A button that asks once more, in place, before it does something that hurts.
    fn careful<'a>(&self, d: &Desk, label: &'static str, question: impl text::IntoFragment<'a>, what: Do, main: Option<&'static str>) -> Element<'a, Message> {
        if d.sure.as_ref() == Some(&what) {
            let yes = cut_button("Yes, go on", 140., ORANGE, Message::Desk(Act::Do(what)));
            return column![self.strong(question), row![yes, self.link("Cancel", Act::Sure(None))].spacing(16).align_y(Center)].spacing(10).into();
        }
        match main {
            Some(label) => cut_button(label, 90., ORANGE, Message::Desk(Act::Sure(Some(what)))),
            None => self.link(label, Act::Sure(Some(what))),
        }
    }
    fn input<'a>(&self, d: &Desk, key: &'static str, label: &'a str, help: &'a str, fixed: bool) -> Element<'a, Message> {
        let (ink, faint) = (self.ink(), self.faint());
        let mut input = text_input("", d.typed.get(key).map_or("", String::as_str)).id(key).size(17).padding([9, 12]).secure(key == "livekitKeys").style(move |_, status| text_input::Style {
            background: Color::TRANSPARENT.into(),
            border: iced::border::width(2).color(match status {
                text_input::Status::Focused { .. } => ORANGE,
                text_input::Status::Disabled => faint,
                _ => ink,
            }),
            icon: ink,
            placeholder: faint,
            value: if fixed { faint } else { ink },
            selection: STONE,
        });
        if !fixed {
            input = input.on_input(move |s| Message::Desk(Act::Type(key, s)));
        }
        column![self.strong(label), input, (!help.is_empty()).then(|| self.quiet(help))].spacing(4).into()
    }
}
