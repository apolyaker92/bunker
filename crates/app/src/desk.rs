//! The dashboard, where admins look after the server. The server's own web page has the same: `web/admin.js`.

mod pages;

use super::*;
use iced::widget::checkbox;
use pages::*;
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

#[derive(Clone, PartialEq, Debug)]
pub struct Do {
    method: Method,
    path: String,
    body: Value,
    said: &'static str,
}

pub fn act(method: Method, path: impl Into<String>, body: Value, said: &'static str) -> Do {
    Do {
        method,
        path: path.into(),
        body,
        said,
    }
}

pub fn set(body: Value) -> Do {
    act(Method::PATCH, "admin/settings", body, "Saved")
}

#[derive(Clone, Debug)]
pub enum Act {
    Go(Tab),
    Got(u32, Answer<Vec<Value>>),
    Type(&'static str, String),
    Others(bool),
    Open(i64),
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
        Desk {
            tab: Tab::Overview,
            turn: 0,
            got: vec![],
            typed: HashMap::new(),
            others: None,
            open: None,
            sure: None,
            busy: false,
            codes: vec![],
        }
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

impl App {
    pub fn desk(&mut self, m: Act) -> Task<Message> {
        let Some(h) = self.home.as_mut().filter(|h| h.admin()) else {
            return Task::none();
        };
        let d = &mut h.desk;
        match m {
            Act::Go(tab) => {
                let codes = std::mem::take(&mut d.codes);
                *d = Desk {
                    tab,
                    turn: d.turn,
                    codes: if tab == Tab::Invites { codes } else { vec![] },
                    ..Default::default()
                };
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
                d.open = (d.open != Some(id)).then_some(id);
                let found = d.got.first().and_then(|g| {
                    g["users"]
                        .as_array()
                        .or(g["channels"].as_array())?
                        .iter()
                        .find(|x| x["id"] == id)
                });
                if let Some(x) = found {
                    let known = |key: &str| x[key].as_str().unwrap_or_default().to_owned();
                    d.typed.extend([
                        ("person", known("displayName")),
                        ("password", String::new()),
                        ("channel", known("name")),
                        ("topic", known("topic")),
                    ]);
                }
            }
            Act::Sure(what) => d.sure = what,
            Act::Do(_) if d.busy => {}
            Act::Do(what) => {
                (d.busy, d.sure) = (true, None);
                let (s, w) = (h.s.clone(), what.clone());
                return self.ask(async move { s.act(w.method, &w.path, w.body).await }, move |a| {
                    Message::Desk(Act::Done(what.clone(), a))
                });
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
                    "admin/invites" => {
                        d.codes = answer["code"]
                            .as_str()
                            .map(|c| [std::mem::take(&mut d.codes), vec![c.to_owned()]].concat())
                            .unwrap_or_default()
                    }
                    "admin/settings" => {
                        let (was, is) = (
                            d.got.get(1).map(|s| port(s).to_owned()).unwrap_or_default(),
                            port(&answer).to_owned(),
                        );
                        let changed: Vec<&str> = what
                            .body
                            .as_object()
                            .into_iter()
                            .flatten()
                            .map(|(k, _)| k.as_str())
                            .collect();
                        // What was typed in the other parts is not saved yet, so it stays
                        d.typed
                            .retain(|k, _| !changed.contains(k) && (*k != "port" || !changed.contains(&"addr")));
                        if changed.contains(&"addr") {
                            d.others = None;
                        }
                        h.s.title = answer["name"].as_str().unwrap_or(&h.s.title).to_owned();
                        h.search.can = None;
                        if was != is
                            && let Some(new) = h.s.at_port(&was, &is)
                        {
                            self.gate.server = new;
                            self.sign_out(Some("The server answers on another port now. Sign in again.".into()));
                            return Task::none();
                        }
                    }
                    "channels" => d.typed.clear(),
                    _ => {}
                }
                // The call server needs a moment to start, and the chat server to move
                return self.fetch_desk(
                    if what.path.starts_with("admin/settings") || what.path == "admin/calls" {
                        1500
                    } else {
                        0
                    },
                );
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
}
