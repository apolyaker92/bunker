use super::*;
use iced::widget::column;

impl App {
    pub fn write<'a>(&'a self, h: &'a Home, c: &'a Channel) -> Element<'a, Message> {
        let strip = |what: Element<'a, Message>, button: &'static str, press| {
            let line = row![
                container(what).width(Fill).clip(true),
                plain(mono(button, 14., BONE)).padding([4, 0]).on_press(press)
            ];
            Element::from(container(line.spacing(16).align_y(Center)).padding([5, 28]))
        };
        let words = |s: String| {
            Element::from(
                text(s)
                    .size(15)
                    .color(STONE)
                    .shaping(Shaping::Advanced)
                    .wrapping(text::Wrapping::None),
            )
        };
        let mut all = column![h.panel.as_ref().map(|p| self.panel(h, p))];
        let names = h.suggested();
        if let Some((_, names)) = &names {
            let marked = h.suggest.at.min(names.len() - 1);
            let lines = names.iter().enumerate().map(|(i, (name, who))| {
                let shown = who.map_or("Everyone here", |u| &u.display_name);
                let line = row![
                    who.map(|u| h.face(u, 26.)),
                    text(shown.to_owned())
                        .font(bold())
                        .size(16)
                        .color(BONE)
                        .shaping(Shaping::Advanced),
                    mono(format!("@{name}"), 14., if i == marked { BONE } else { STONE }),
                ];
                let b = plain(line.spacing(12).align_y(Center).height(26))
                    .width(Fill)
                    .padding([5, 28])
                    .on_press(Message::Name(i));
                container(b)
                    .style(move |_| container::background(if i == marked { VIOLET } else { Color::TRANSPARENT }))
                    .into()
            });
            all = all.push(container(Column::with_children(lines)).padding([8, 0]));
        }
        let choosing = names.as_ref().map(|(typed, all)| {
            let i = h.suggest.at.min(all.len() - 1);
            (i, all[i].0.eq_ignore_ascii_case(typed))
        });
        for (key, m) in &h.moves {
            let part = if m.size > 0 {
                (m.done as f32 / m.size as f32).min(1.)
            } else {
                0.
            };
            all = all.push(strip(
                words(if m.size > 0 {
                    format!("{}  {:.0}%", m.label, part * 100.)
                } else {
                    m.label.clone()
                }),
                "Stop",
                Message::Stop(*key),
            ));
            let share = (part * 1000.) as u16;
            let line = |c: Color, k: u16| {
                (k > 0).then(|| {
                    container(space())
                        .width(iced::Length::FillPortion(k))
                        .height(2)
                        .style(move |_| container::background(c))
                })
            };
            all = all.push(
                row![
                    line(ORANGE, share),
                    line(Color::from_rgb8(0x33, 0x32, 0x2e), 1000 - share)
                ]
                .padding([0, 28]),
            );
        }
        if !h.may_write(c) {
            let line = container(text("Only admins write here.").size(17).color(STONE))
                .height(BOTTOM)
                .align_y(Center)
                .padding([0, 28]);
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
            all = all.push(strip(
                words(format!("{}  {}", f.name, size(f.size))),
                "Remove",
                Message::Detach(i),
            ));
        }
        let content = editing.map(|e| &e.text).or(draft.map(|d| &d.text)).unwrap_or(&h.blank);
        let (empty, busy) = (
            content.is_empty(),
            h.panel.is_some() || editing.is_some() || draft.is_some_and(|d| d.reply.is_some()),
        );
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
            .style(|_, _| text_editor::Style {
                background: Color::TRANSPARENT.into(),
                border: Default::default(),
                placeholder: STONE,
                value: BONE,
                selection: VIOLET,
            });
        let send = cut_button(
            if editing.is_some() { "Save" } else { "Send" },
            90.,
            ORANGE,
            Message::Send,
        );
        let attach = editing.is_none().then(|| {
            plain(mono("Attach", 14., BONE))
                .padding([12, 0])
                .on_press(Message::Browse)
        });
        let emoji = plain(mono("Emoji", 14., BONE))
            .padding([12, 0])
            .on_press(Message::ShowEmoji);
        let gif = editing.is_none().then(|| {
            plain(mono("GIF", 14., BONE))
                .padding([12, 0])
                .on_press(Message::ShowGifs)
        });
        let line = row![input, emoji, gif, attach, send]
            .spacing(20)
            .align_y(Center)
            .padding(iced::Padding {
                top: 14.,
                right: 14.,
                bottom: 14.,
                left: 28.,
            });
        all.push(line).into()
    }

    fn panel<'a>(&'a self, h: &'a Home, p: &'a Panel) -> Element<'a, Message> {
        let link = |s: &'static str, m| Element::from(plain(mono(s, 14., BONE)).padding([6, 0]).on_press(m));
        let say = |s: &'a str| text(s).size(15).color(STONE);
        let field = |hint: &str, value: &str, id: &'static str, typed: fn(String) -> Message| {
            text_input(hint, value)
                .on_input(typed)
                .id(id)
                .size(17)
                .padding([6, 0])
                .style(field)
        };
        let (head, body): (Element<'a, Message>, Element<'a, Message>) = match p {
            Panel::Emoji => {
                let made = h.emojis.iter().map(|e| {
                    let name = format!(":{}:", e.name);
                    let b = plain(self.emoji(h, e, 32.))
                        .padding(6)
                        .on_press(Message::Insert(format!("{name} ")));
                    hint(b, name)
                });
                let usual = EMOJI.iter().map(|e| {
                    plain(text(*e).size(26).shaping(Shaping::Advanced))
                        .padding([5, 6])
                        .on_press(Message::Insert(e.to_string()))
                        .into()
                });
                let removable = h.emojis.iter().any(|e| h.may_remove(e));
                let head = row![
                    say("Emoji").width(Fill),
                    link("Add your own", Message::AddEmoji),
                    removable.then(|| link("Remove", Message::Removing)),
                    link("Close", Message::ClosePanel)
                ];
                (
                    head.spacing(20).align_y(Center).into(),
                    Row::with_children(made.chain(usual)).wrap().into(),
                )
            }
            Panel::Removing => {
                let all = h.emojis.iter().filter(|e| h.may_remove(e)).map(|e| {
                    let line = row![self.emoji(h, e, 28.), mono(&e.name, 14., BONE)]
                        .spacing(8)
                        .align_y(Center);
                    plain(line).padding([6, 10]).on_press(Message::RemoveEmoji(e.id)).into()
                });
                let head = row![
                    say("Click an emoji to remove it for everyone").width(Fill),
                    link("Done", Message::Removing)
                ];
                (
                    head.spacing(20).align_y(Center).into(),
                    Row::with_children(all).wrap().into(),
                )
            }
            Panel::Naming { shown, name, busy, .. } => {
                let k = 48. / shown.w.max(shown.h);
                let line = row![
                    self.moving(shown, k),
                    field("its_name", name, "emoji-name", Message::EmojiName)
                        .on_submit(Message::MakeEmoji)
                        .width(260),
                    cut_button(
                        if *busy { "Adding" } else { "Add it" },
                        110.,
                        ORANGE,
                        Message::MakeEmoji
                    ),
                ];
                let head = row![
                    say("Name your emoji. Everyone here can use it.").width(Fill),
                    link("Cancel", Message::ShowEmoji)
                ];
                (
                    head.spacing(20).align_y(Center).into(),
                    line.spacing(20).align_y(Center).into(),
                )
            }
            Panel::Gifs => {
                let g = &h.search;
                let what: Element<'a, Message> = match g.can {
                    Some(true) => field("Search GIFs", &g.words, "gif-words", Message::GifWords).width(Fill).into(),
                    Some(false) if h.admin() => say("GIFs sent here before. To search for more, add a free Giphy key in the dashboard, under Settings.").width(Fill).into(),
                    _ => say("GIFs sent here before").width(Fill).into(),
                };
                let head = row![
                    what,
                    (g.can == Some(true)).then(|| mono("Powered by GIPHY", 14., STONE)),
                    link("Close", Message::ClosePanel)
                ];
                let all = g.found.iter().map(|gif| {
                    let look: Element<'a, Message> = match h.pictures.get(&gif.preview()) {
                        Some(Some(p)) => self.moving(p, 90. / p.h),
                        _ => container(space())
                            .width(120)
                            .height(90)
                            .style(|_| container::background(Color::from_rgb8(0x22, 0x21, 0x1e)))
                            .into(),
                    };
                    plain(look).padding(3).on_press(Message::SendGif(gif.clone())).into()
                });
                let more: Option<Element<'a, Message>> = match (g.loading, g.next) {
                    (true, _) => Some(mono("Loading", 14., STONE).into()),
                    (_, Some(_)) => Some(link("Show more", Message::MoreGifs)),
                    _ if g.found.is_empty() => Some(
                        say(if g.words.trim().is_empty() {
                            "No GIFs yet. Send one with Attach."
                        } else {
                            "Nothing found."
                        })
                        .into(),
                    ),
                    _ => None,
                };
                (
                    head.spacing(20).align_y(Center).into(),
                    column![Row::with_children(all).wrap(), more].spacing(8).into(),
                )
            }
        };
        let body = scrollable(container(body).width(Fill).padding(iced::Padding {
            right: 14.,
            ..iced::Padding::ZERO
        }));
        container(column![head, body].spacing(8))
            .max_height(300)
            .padding(iced::Padding {
                top: 12.,
                right: 28.,
                bottom: 8.,
                left: 28.,
            })
            .into()
    }
}
