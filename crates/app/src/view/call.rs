use super::*;
use iced::widget::column;

impl App {
    pub fn call<'a>(&'a self, h: &'a Home, call: &'a Call) -> Element<'a, Message> {
        let tile = |p: &Person| -> Element<'a, Message> {
            let name = if p.me { "YOU".into() } else { p.name.to_uppercase() };
            let label = if p.talking {
                format!("{name}, TALKING")
            } else if p.muted {
                format!("{name}, MUTED")
            } else {
                name
            };
            let tile = labelled(
                canvas(Art::Tile {
                    name: p.name.clone(),
                    talking: p.talking,
                })
                .width(Fill)
                .height(Fill)
                .into(),
                label,
                p.talking,
            );
            if p.me {
                return tile;
            }
            // One person can be here from more than one computer
            let id = p.id.split('-').next().unwrap_or_default().to_owned();
            let loud = self.prefs.people.get(&h.loud_key(&id)).copied().unwrap_or(1.);
            let slide = options::loudness(
                loud,
                2.,
                BONE,
                move |v| Message::Set(Set::Person(id.clone(), v)),
                Message::Set(Set::Done { try_it: false }),
            );
            let line = row![
                mono("Volume", 14., BONE),
                slide,
                mono(options::percent(loud), 14., BONE).width(44)
            ]
            .spacing(12)
            .align_y(Center);
            hover(
                tile,
                container(container(line).padding([8, 14]).style(|_| container::background(BLACK))).width(Fill),
            )
        };
        let grid = |across: usize| {
            Column::with_children(
                call.people
                    .chunks(across.max(1))
                    .map(|r| Row::with_children(r.iter().map(tile)).spacing(12).into()),
            )
            .spacing(12)
        };
        let stage: Element<'_, Message> = if let Some(list) = &call.picking {
            pick(list)
        } else if let Some(who) = &call.showing {
            let label = if who.me {
                "YOUR SCREEN".into()
            } else {
                format!("{}, SHARING", who.name.to_uppercase())
            };
            let waiting = fill(
                BLACK,
                container(mono("Waiting for the picture", 14., STONE)).center(Fill),
            );
            let screen = labelled(
                stack![waiting, Shader::new(Screen(self.feed.clone())).width(Fill).height(Fill)].into(),
                label,
                false,
            );
            row![
                container(screen).width(iced::FillPortion(3)),
                grid(if call.people.len() > 5 { 2 } else { 1 }).width(iced::FillPortion(1))
            ]
            .spacing(12)
            .into()
        } else {
            grid((call.people.len() as f32).sqrt().ceil() as usize)
                .height(Fill)
                .into()
        };
        let count = match (call.status, call.people.len()) {
            ("", 0 | 1) if call.ringing.is_some() => "Ringing".into(),
            ("", 0 | 1) if call.unanswered => "No answer".into(),
            ("", 0 | 1) => "Only you are here".into(),
            ("", n) => format!("{n} people in the call"),
            (s, _) => s.to_owned(),
        };
        let name = h.channel(call.channel).map_or("", |c| h.name(c)).to_uppercase();
        let head = row![
            container(wide(name, 20., Color::WHITE).wrapping(text::Wrapping::None))
                .width(Fill)
                .clip(true),
            mono(count, 14., Color::WHITE)
        ]
        .spacing(20)
        .align_y(Center)
        .height(50);
        let ctl = |s, on: bool, m| {
            let (bg, fg) = if on { (BONE, BLACK) } else { (BLACK, BONE) };
            solid(s, bg, fg, m)
        };
        let alone = call.status.is_empty()
            && call.people.len() < 2
            && call.ringing.is_none()
            && h.channel(call.channel).is_some_and(|c| c.dm);
        let controls = row![
            alone.then(|| ctl("Ring again", false, Message::Call(call.channel))),
            ctl("Mute", self.muted, Message::Mute),
            ctl(
                if self.prefs.noise_filter {
                    "Noise filter on"
                } else {
                    "Noise filter off"
                },
                self.prefs.noise_filter,
                Message::Noise
            ),
            ctl(
                if call.sharing { "Stop sharing" } else { "Share screen" },
                call.sharing || call.picking.is_some(),
                Message::Share
            ),
            ctl("Back to chat", false, Message::BackToChat),
            solid("Leave", ORANGE, BLACK, Message::Leave),
        ]
        .spacing(1)
        .height(BOTTOM);
        let body = column![head, stage].padding(iced::Padding {
            top: 0.,
            right: 28.,
            bottom: 20.,
            left: 28.,
        });
        column![
            fill(
                VIOLET,
                stack![canvas(Art::Crosses(0, 2)).width(Fill).height(Fill), body]
            ),
            controls
        ]
        .into()
    }
}

fn pick(list: &[(String, Pick)]) -> Element<'_, Message> {
    let rows = list.iter().map(|(name, p)| {
        let kind = if matches!(p, Pick::Window(_)) {
            "Window"
        } else {
            "Screen"
        };
        let line = row![
            mono(kind, 14., STONE).width(80),
            text(name)
                .font(bold())
                .color(BONE)
                .shaping(Shaping::Advanced)
                .wrapping(text::Wrapping::None)
        ]
        .align_y(Center);
        button(line)
            .width(Fill)
            .padding([12, 20])
            .clip(true)
            .on_press(Message::Pick(Some(p.clone())))
            .style(|_, s| button::Style {
                background: (s == button::Status::Hovered).then_some(VIOLET.into()),
                ..Default::default()
            })
            .into()
    });
    let head = row![
        wide("SHARE WHAT?", 23., BONE),
        space::horizontal(),
        cut_button("Cancel", 110., BONE, Message::Pick(None))
    ]
    .align_y(Center)
    .padding(20);
    fill(
        BLACK,
        column![head, scrollable(Column::with_children(rows)).width(Fill).height(Fill)],
    )
    .into()
}
