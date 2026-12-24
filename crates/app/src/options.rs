//! The settings of this app on this computer: what makes a sound, and the devices for calls.

use super::*;
use crate::prefs::Hear;
use iced::widget::{column, slider};

#[derive(Clone, Debug)]
pub enum Set {
    Hear(Hear),
    Sounds(f32),
    Done { try_it: bool },
    Mic(Option<String>),
    Speakers(Option<String>),
    Person(String, f32),
    Found([Vec<(String, String)>; 2]),
}

pub fn loudness<'a>(
    value: f32,
    most: f32,
    on: Color,
    m: impl Fn(f32) -> Message + 'a,
    done: Message,
) -> Element<'a, Message> {
    let look = move |_: &Theme, s| slider::Style {
        rail: slider::Rail {
            backgrounds: (on.into(), STONE.into()),
            width: 4.,
            border: Default::default(),
        },
        handle: slider::Handle {
            shape: slider::HandleShape::Rectangle {
                width: 12,
                border_radius: 0.into(),
            },
            background: if s == slider::Status::Active { on } else { ORANGE }.into(),
            border_width: 0.,
            border_color: Color::TRANSPARENT,
        },
    };
    slider(0. ..=most, value, m)
        .default(1_f32)
        .step(0.05_f32)
        .on_release(done)
        .height(22)
        .style(look)
        .into()
}

pub fn percent(loud: f32) -> String {
    format!("{:.0}%", loud * 100.)
}

impl App {
    pub fn find_devices(&self) -> Task<Message> {
        if self.audio == Audio::Silent {
            return Task::none();
        }
        Task::perform(tokio::task::spawn_blocking(sound::devices), |all| {
            Message::Set(Set::Found(all.unwrap_or_default()))
        })
    }

    pub fn set(&mut self, s: Set) {
        let p = &mut self.prefs;
        match s {
            Set::Hear(h) => p.hear = h,
            // Kept when the mouse lets go: this comes for every step on the way
            Set::Sounds(loud) => {
                p.sounds = loud;
                return;
            }
            Set::Person(id, loud) => {
                if let Some(key) = self.home.as_ref().map(|h| h.loud_key(&id)) {
                    if loud == 1. {
                        self.prefs.people.remove(&key)
                    } else {
                        self.prefs.people.insert(key, loud)
                    };
                    self.tell(Command::Loud(id, loud));
                }
                return;
            }
            Set::Done { try_it: true } => self.cue(Cue::Message),
            Set::Done { .. } => {}
            Set::Mic(id) => {
                p.mic = id;
                sound::choose(p.mic.clone(), p.speakers.clone());
            }
            Set::Speakers(id) => {
                p.speakers = id;
                sound::choose(p.mic.clone(), p.speakers.clone());
            }
            Set::Found(all) => {
                self.devices = all;
                return;
            }
        }
        self.prefs.save();
    }

    pub fn options(&self) -> Element<'_, Message> {
        let part = |s: &'static str| wide(s, 18., self.ink());
        let quiet = |s: &'static str| text(s).size(15).color(self.faint());
        let choice = |name: String, on: bool, m| {
            let c = if on { Color::WHITE } else { self.ink() };
            let b = plain(text(name).size(16).color(c).shaping(Shaping::Advanced))
                .width(Fill)
                .padding([8, 14])
                .on_press(Message::Set(m));
            under(Art::Chip { on, dark: self.dark }, b)
        };
        let hear = |name: &str, h| choice(name.into(), self.prefs.hear == h, Set::Hear(h));
        let list = |which: usize, now: &Option<String>, m: fn(Option<String>) -> Set| {
            let all = &self.devices[which];
            let usual = choice("The one your system uses".into(), now.is_none(), m(None));
            let gone = now.as_ref().filter(|id| !all.iter().any(|d| d.0 == **id));
            let gone = gone.map(|id| {
                choice(
                    "The one you chose, not plugged in right now".into(),
                    true,
                    m(Some(id.clone())),
                )
            });
            let all = all
                .iter()
                .map(|(id, name)| choice(name.clone(), now.as_ref() == Some(id), m(Some(id.clone()))));
            Column::with_children(std::iter::once(usual).chain(all).chain(gone)).spacing(6)
        };
        let filter = |name: &str, on: bool| {
            let m = if self.prefs.noise_filter == on {
                Message::Set(Set::Done { try_it: false })
            } else {
                Message::Noise
            };
            let b = plain(text(name.to_owned()).size(16).color(if self.prefs.noise_filter == on {
                Color::WHITE
            } else {
                self.ink()
            }))
            .width(Fill)
            .padding([8, 14])
            .on_press(m);
            under(
                Art::Chip {
                    on: self.prefs.noise_filter == on,
                    dark: self.dark,
                },
                b,
            )
        };
        let loud = row![
            loudness(
                self.prefs.sounds,
                1.5,
                VIOLET,
                |v| Message::Set(Set::Sounds(v)),
                Message::Set(Set::Done { try_it: true })
            ),
            mono(percent(self.prefs.sounds), 14., self.ink()).width(50),
        ];
        let page = column![
            part("SOUNDS"),
            quiet("New messages that make a sound"),
            column![
                hear("All of them", Hear::All),
                hear("Mentions and direct messages", Hear::Personal),
                hear("None", Hear::Nothing)
            ]
            .spacing(6),
            quiet("How loud Bunker's own sounds are, ringing too"),
            loud.spacing(16).align_y(Center),
            space().height(10),
            part("MICROPHONE"),
            list(0, &self.prefs.mic, Set::Mic),
            quiet("Take noise out of it"),
            row![filter("On", true), filter("Off", false)].spacing(6),
            space().height(10),
            part("SPEAKERS"),
            list(1, &self.prefs.speakers, Set::Speakers),
            quiet("To change how loud one person is, move the mouse over them in a call."),
        ];
        let rule = container(space())
            .width(Fill)
            .height(2)
            .style(move |_| container::background(self.ink()));
        let head = container(wide("SETTINGS", 20., self.ink()))
            .center_y(50)
            .padding([0, 28]);
        let page = scrollable(container(page.spacing(12).max_width(560)).padding([24, 28]))
            .width(Fill)
            .height(Fill);
        fill(self.paper(), column![head, rule, page]).into()
    }
}

impl Home {
    /// Where someone's loudness is remembered. The same number is someone else on another server.
    pub fn loud_key(&self, id: &str) -> String {
        format!("{}/{id}", self.s.key().server)
    }
}
