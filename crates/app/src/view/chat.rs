use super::*;
use iced::widget::column;

impl App {
    pub fn chat<'a>(&'a self, h: &'a Home) -> Element<'a, Message> {
        let Some(c) = h.now.and_then(|id| h.channel(id)) else {
            return fill(self.paper(), space()).into();
        };
        let rule = |w, h| {
            container(space())
                .width(w)
                .height(h)
                .style(move |_| container::background(self.ink()))
        };
        let mut list = column![].spacing(20).width(Fill).padding(iced::Padding {
            top: 24.,
            right: 28.,
            bottom: 22.,
            left: 28.,
        });
        static EMPTY: Log = Log {
            msgs: BTreeMap::new(),
            more: false,
            fresh: false,
            loading: false,
            failed: false,
            asked: 0,
            gone: vec![],
            back: false,
        };
        let log = h.logs.get(&c.id).unwrap_or(&EMPTY);
        if log.more {
            list = list.push(
                plain(mono(
                    if log.loading {
                        "Loading"
                    } else {
                        "Show earlier messages"
                    },
                    14.,
                    self.faint(),
                ))
                .padding(0)
                .on_press(Message::Older),
            );
        } else if log.fresh && log.msgs.is_empty() {
            list = list.push(text("Nothing here yet. Say something.").size(17).color(self.faint()));
        } else if !log.fresh && !log.failed && log.msgs.is_empty() {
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
        if log.failed {
            let again = text("These messages could not be loaded. Try again")
                .size(17)
                .color(ORANGE);
            list = list.push(plain(again).padding(0).on_press(Message::Again(Part::Log)));
        }
        // Measured from the bottom: new messages show at once, and older ones on top don't move the rest
        let log = scrollable(list).anchor_bottom().id(LOG).width(Fill).height(Fill);
        let mut middle = row![log].height(Fill);
        if self.people {
            let group = |title: &'static str, online| {
                let who = h.users.iter().filter(move |u| u.online == online && !u.disabled);
                let who = who.map(|u| {
                    let line = row![
                        h.face(u, 34.),
                        text(&u.display_name)
                            .font(bold())
                            .color(if online { self.ink() } else { self.faint() })
                            .shaping(Shaping::Advanced)
                    ];
                    let b = plain(line.spacing(12).align_y(Center)).padding(0);
                    if u.id == h.s.me {
                        b.into()
                    } else {
                        b.on_press(Message::Direct(u.id)).into()
                    }
                });
                let mut who = who.peekable();
                let title = who.peek().is_some().then(|| wide(title, 18., self.ink()));
                column![title].extend(who).spacing(12)
            };
            let both = column![group("ONLINE", true), group("OFFLINE", false)]
                .spacing(24)
                .padding(20)
                .width(Fill);
            middle = middle
                .push(rule(iced::Length::Fixed(2.), Fill))
                .push(scrollable(both).width(230).height(Fill));
        }
        let name = h.name(c);
        let write = self.write(h, c);
        let topic = container(
            text(&c.topic)
                .size(15)
                .color(self.faint())
                .shaping(Shaping::Advanced)
                .wrapping(text::Wrapping::None),
        )
        .width(Fill)
        .clip(true);
        let call = c.dm.then(|| {
            let ours = self.call.as_ref().is_some_and(|call| call.channel == c.id);
            let there = h.voice.values().any(|v| *v == c.id);
            let (label, m) = if ours {
                ("Return to call", Message::Join(c.id))
            } else if there {
                ("Join call", Message::Join(c.id))
            } else {
                ("Call", Message::Call(c.id))
            };
            plain(mono(label, 14., self.ink())).padding([8, 0]).on_press(m)
        });
        let head = row![
            wide(name.to_uppercase(), 20., self.ink()).wrapping(text::Wrapping::None),
            topic,
            call
        ]
        .spacing(16)
        .align_y(Center)
        .height(50)
        .padding([0, 28]);
        column![
            fill(self.paper(), column![head, rule(Fill, iced::Length::Fixed(2.)), middle]),
            write
        ]
        .into()
    }

    fn message<'a>(&'a self, h: &'a Home, c: &'a Channel, m: &'a Msg, at: DateTime<Local>) -> Element<'a, Message> {
        let who = h.user(m.author.id).unwrap_or(&m.author);
        let time = format!(
            "{}{}",
            at.format("%-I:%M %p"),
            if m.edited_at.is_some() { ", edited" } else { "" }
        );
        let mut body = column![
            row![
                wide(who.display_name.to_uppercase(), 16., self.ink()),
                mono(time, 14., self.faint())
            ]
            .spacing(12)
            .align_y(Center)
        ]
        .spacing(6);
        if let Some(q) = &m.reply_to {
            let mark = container(space())
                .width(4)
                .height(24)
                .style(|_| container::background(VIOLET));
            let quote = match (&q.author, q.content.as_str()) {
                _ if q.deleted => "A deleted message".into(),
                (Some(a), "") => format!("{a}: a file"),
                (Some(a), text) => format!("{a}: {}", text.replace('\n', " ")),
                (None, text) => text.to_owned(),
            };
            body = body.push(
                row![mark, text(quote).color(self.faint()).shaping(Shaping::Advanced)]
                    .spacing(10)
                    .align_y(Center),
            );
        }
        if !m.content.is_empty() {
            let words = self.words(h, &m.content, h.by_admin(m));
            let for_us = m.author.id != h.s.me && h.calls_me(m);
            body = body.push(if for_us {
                let bar = container(space())
                    .width(4)
                    .height(Fill)
                    .style(|_| container::background(ORANGE));
                row![bar, container(words).padding([2, 0])]
                    .spacing(10)
                    .height(iced::Shrink)
                    .into()
            } else {
                words
            });
        }
        if let Some(path) = shown_picture(m) {
            let most = if m.sticker.is_some() {
                (160., 160.)
            } else {
                (420., 320.)
            };
            body = body.push(match h.pictures.get(&path) {
                Some(Some(p)) => {
                    let k = (most.0 / p.w).min(most.1 / p.h).min(1.);
                    self.moving(p, k)
                }
                _ => mono("Picture", 14., self.faint()).into(),
            });
        } else if let Some(f) = &m.attachment {
            let name = flat(f.name.as_deref().unwrap_or("File"));
            let line = row![
                text(format!("{name}  {}", size(f.size.unwrap_or(0))))
                    .font(bold())
                    .color(self.ink())
                    .shaping(Shaping::Advanced),
                mono("Save", 14., self.faint())
            ];
            body = body.push(
                plain(line.spacing(14).align_y(Center))
                    .padding(0)
                    .on_press(Message::SaveAs(f.clone())),
            );
        }
        let mine = |users: &[i64]| users.contains(&h.s.me);
        let chip = |label: Element<'a, Message>, users: &[i64], m| {
            let on = mine(users);
            let c = if on { Color::WHITE } else { self.ink() };
            let line = row![label, mono(users.len().to_string(), 14., c)]
                .spacing(10)
                .align_y(Center);
            under(
                Art::Chip { on, dark: self.dark },
                plain(line).padding([4, 12]).on_press(m),
            )
        };
        let word = |s: &'a str, users: &[i64]| {
            text(s)
                .size(15)
                .color(if mine(users) { Color::WHITE } else { self.ink() })
                .shaping(Shaping::Advanced)
                .into()
        };
        if let Some(p) = &m.poll {
            let choices = p.options.iter().enumerate().map(|(i, c)| {
                chip(
                    word(&c.text, &c.user_ids),
                    &c.user_ids,
                    Message::Vote(m.id, i, !mine(&c.user_ids)),
                )
            });
            body = body.push(Column::with_children(choices).spacing(6));
        }
        if !m.reactions.is_empty() {
            let all = m.reactions.iter().map(|r| {
                let label = match reaction_picture(&r.emoji).map(|path| h.pictures.get(&path)) {
                    Some(Some(Some(p))) => self.moving(p, 24. / p.h),
                    Some(_) => word("Picture", &r.user_ids),
                    None => word(&r.emoji, &r.user_ids),
                };
                chip(
                    label,
                    &r.user_ids,
                    Message::React(m.id, r.emoji.clone(), !mine(&r.user_ids)),
                )
            });
            body = body.push(Row::with_children(all).spacing(6).wrap());
        }
        match h.asking.filter(|a| a.0 == m.id) {
            Some((_, Asking::React)) => {
                let all = EMOJI.iter().map(|e| {
                    plain(text(*e).size(20).shaping(Shaping::Advanced))
                        .padding([4, 6])
                        .on_press(Message::React(m.id, e.to_string(), true))
                        .into()
                });
                let close = plain(mono("Close", 14., self.faint()))
                    .padding([8, 6])
                    .on_press(Message::Ask(None));
                let made = h.emojis.iter().map(|e| {
                    let b = plain(self.emoji(h, e, 24.)).padding([4, 6]).on_press(Message::React(
                        m.id,
                        format!("emo:{}", e.media_id),
                        true,
                    ));
                    hint(b, format!(":{}:", e.name))
                });
                body = body.push(Row::with_children(made.chain(all)).push(close).wrap());
            }
            Some((_, Asking::Delete)) => {
                let line = row![
                    text("Delete this message for everyone?").font(bold()).color(self.ink()),
                    cut_button("Delete it", 120., ORANGE, Message::Delete(m.id)),
                    plain(mono("Keep it", 14., self.ink()))
                        .padding([12, 0])
                        .on_press(Message::Ask(None)),
                ];
                body = body.push(line.spacing(16).align_y(Center));
            }
            None => {}
        }
        hover(
            row![h.face(who, 44.), body.max_width(760)].spacing(16).width(Fill),
            self.actions(h, c, m),
        )
    }

    fn words<'a>(&'a self, h: &'a Home, all: &'a str, from_admin: bool) -> Element<'a, Message> {
        let lines = pieces(all, &h.emojis, &h.users, from_admin);
        let found = lines
            .iter()
            .flatten()
            .flatten()
            .filter(|p| !matches!(p, Piece::Text(_)))
            .count();
        let write = |s: &'a str| text(s).size(17).color(self.ink()).shaping(Shaping::Advanced);
        if found == 0 {
            return write(all).into();
        }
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
                let name = text(format!("@{name}"))
                    .size(17)
                    .font(bold())
                    .color(fg)
                    .shaping(Shaping::Advanced);
                container(name)
                    .padding([0, 5])
                    .style(move |_| container::background(bg))
                    .into()
            }
        };
        let lines = lines.iter().map(|words| {
            let words = words.iter().map(|word| match word.as_slice() {
                [one] => show(one),
                many => Row::with_children(many.iter().map(show)).align_y(Center).into(),
            });
            Row::with_children(words).spacing(4.5).align_y(Center).wrap().into()
        });
        Column::with_children(lines).into()
    }

    fn actions<'a>(&'a self, h: &'a Home, c: &'a Channel, m: &'a Msg) -> Element<'a, Message> {
        let mine = m.author.id == h.s.me;
        let touch = !c.pins || h.admin();
        let all = [
            ("React", touch.then_some(Message::Ask(Some((m.id, Asking::React))))),
            ("Reply", h.may_write(c).then_some(Message::Reply(m.id))),
            ("Edit", (mine && touch && editable(m)).then_some(Message::Edit(m.id))),
            ("Save", m.attachment.clone().map(Message::SaveAs)),
            (
                "Delete",
                ((mine && touch) || h.admin()).then_some(Message::Ask(Some((m.id, Asking::Delete)))),
            ),
        ];
        let all = all
            .into_iter()
            .filter_map(|(s, m)| Some(plain(mono(s, 14., BONE)).padding([6, 10]).on_press(m?).into()));
        container(
            container(Row::with_children(all))
                .style(|_| container::background(BLACK).border(iced::border::width(1).color(STONE))),
        )
        .align_right(Fill)
        .into()
    }
}
