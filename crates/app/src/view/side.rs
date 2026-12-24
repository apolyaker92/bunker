use super::*;
use iced::widget::column;

impl App {
    pub fn side<'a>(&'a self, h: &'a Home) -> Element<'a, Message> {
        let line = |c: &'a Channel| {
            let here = Some(c.id) == h.now && self.view == View::Chat;
            let color = if here {
                BLACK
            } else if c.unread > 0 {
                BONE
            } else {
                STONE
            };
            let name = wide(h.name(c).to_uppercase(), 19., color).wrapping(text::Wrapping::None);
            let mut line = row![container(name).width(Fill).clip(true)].spacing(8).align_y(Center);
            if c.unread > 0 {
                line = line.push(under(
                    Art::Unread,
                    container(mono(
                        if h.called.contains(&c.id) {
                            format!("@{}", c.unread)
                        } else {
                            c.unread.to_string()
                        },
                        14.,
                        BLACK,
                    ))
                    .padding([3, 9]),
                ));
            }
            let b = plain(line)
                .width(Fill)
                .padding(if here { [15, 20] } else { [10, 20] })
                .on_press(Message::Open(c.id));
            if here { under(Art::Tab, b) } else { b.into() }
        };
        let head = |s: &'a str| {
            container(text(s).font(MONO).size(14).color(STONE).shaping(Shaping::Advanced)).padding(iced::Padding {
                top: 22.,
                right: 20.,
                bottom: 8.,
                left: 20.,
            })
        };
        let mut list: Vec<Element<'a, Message>> = vec![];
        let mut add = |title, pick: &dyn Fn(&Channel) -> bool| {
            let mut found = h
                .channels
                .iter()
                .filter(|c| c.kind == "text" && pick(c))
                .map(line)
                .peekable();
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

        let rooms: Vec<_> = h
            .channels
            .iter()
            .filter(|c| c.kind == "voice" || (c.dm && self.call.as_ref().is_some_and(|call| call.channel == c.id)))
            .collect();
        let there = |c: &Channel| {
            h.users
                .iter()
                .filter(|u| h.voice.get(&u.id) == Some(&c.id))
                .collect::<Vec<_>>()
        };
        let ours = |c: &Channel| self.call.as_ref().is_some_and(|call| call.channel == c.id);
        let rooms: Option<Element<'a, Message>> = match rooms.as_slice() {
            [] => None,
            [c] => {
                let mut room =
                    column![wide(h.name(c).to_uppercase(), 23., Color::WHITE).wrapping(text::Wrapping::None)]
                        .spacing(12);
                let there = there(c);
                if !there.is_empty() {
                    room = room.push(Row::with_children(there.into_iter().take(5).map(|u| h.face(u, 34.))).spacing(6));
                }
                room = room.push(cut_button(
                    if ours(c) { "Return to call" } else { "Join call" },
                    180.,
                    BONE,
                    Message::Join(c.id),
                ));
                Some(under(Art::Crosses(3, 0), container(room).width(Fill).padding([16, 20])))
            }
            many => {
                let lines = many.iter().map(|c| {
                    let (there, ours) = (there(c), ours(c));
                    let name =
                        container(wide(h.name(c).to_uppercase(), 17., Color::WHITE).wrapping(text::Wrapping::None))
                            .width(Fill)
                            .clip(true);
                    let more = (there.len() > 3).then(|| mono(format!("+{}", there.len() - 3), 14., Color::WHITE));
                    let faces = Row::with_children(there.iter().take(3).map(|u| h.face(u, 24.)))
                        .push(more)
                        .spacing(4)
                        .align_y(Center);
                    let b = plain(row![name, faces].spacing(8).align_y(Center).height(24))
                        .width(Fill)
                        .padding([10, 20])
                        .on_press(Message::Join(c.id));
                    if ours {
                        under(Art::Label { light: false }, b)
                    } else {
                        b.into()
                    }
                });
                let head = container(mono("Voice", 14., Color::WHITE)).padding(iced::Padding {
                    top: 14.,
                    right: 20.,
                    bottom: 6.,
                    left: 20.,
                });
                Some(
                    scrollable(column![head].extend(lines).padding(iced::Padding {
                        bottom: 8.,
                        ..iced::Padding::ZERO
                    }))
                    .into(),
                )
            }
        };
        let me = h.user(h.s.me);
        let mut own = row![].spacing(12).align_y(Center).padding([12, 20]).height(BOTTOM);
        if let Some(u) = me {
            let name = container(
                text(&u.display_name)
                    .font(bold())
                    .color(BONE)
                    .shaping(Shaping::Advanced)
                    .wrapping(text::Wrapping::None),
            )
            .width(Fill)
            .clip(true);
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

    fn own<'a>(&'a self, h: &'a Home, u: &'a User, o: &'a Own) -> Element<'a, Message> {
        let link = |s: &'static str, m| plain(mono(s, 14., BONE)).padding([5, 0]).on_press(m);
        let (face, choices) = match &o.new {
            _ if o.busy => (None, column![mono("Saving", 14., STONE)]),
            Some(_) => (
                None,
                column![
                    cut_button("Save", 110., ORANGE, Message::SetFace(true)),
                    link("Choose another", Message::ChooseFace),
                    link("Cancel", Message::Own)
                ],
            ),
            None => {
                let remove = u.avatar_at.map(|_| link("Remove", Message::SetFace(false)));
                (
                    Some(h.face(u, 96.)),
                    column![
                        link("Choose picture", Message::ChooseFace),
                        remove,
                        link("Close", Message::Own)
                    ],
                )
            }
        };
        let face = face
            .or_else(|| o.new.as_ref().map(|n| image(n.1.still()).width(96).height(96).into()))
            .unwrap_or_else(|| h.face(u, 96.));
        let all = column![
            mono("Your picture", 14., STONE),
            row![face, choices.spacing(2)].spacing(14).align_y(Center)
        ]
        .spacing(10);
        container(all)
            .width(Fill)
            .padding(iced::Padding {
                top: 16.,
                right: 12.,
                bottom: 6.,
                left: 20.,
            })
            .into()
    }
}
