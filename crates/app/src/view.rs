mod call;
mod chat;
pub mod parts;
mod side;
mod sign_in;
mod write;

use super::*;
use iced::widget::column;

/// The height of the two bars at the bottom, so that what is above them lines up.
const BOTTOM: f32 = 72.;

const EMOJI: [&str; 24] = [
    "👍", "👎", "❤️", "😂", "😮", "😢", "😡", "🎉", "🔥", "👀", "🙏", "👏", "💯", "✅", "❌", "🤔", "😎", "😭", "💀",
    "🫡", "🤝", "🚀", "👋", "✨",
];

impl App {
    pub fn view(&self) -> Element<'_, Message> {
        let Some(h) = &self.home else { return self.sign_in() };
        let title = plain(
            container(
                text(&h.s.title)
                    .font(MONO)
                    .size(14)
                    .color(ORANGE)
                    .shaping(Shaping::Advanced),
            )
            .center_y(Fill),
        )
        .height(Fill)
        .padding([0, 20]);
        let top = row![
            title.on_press(Message::BackToChat),
            space::horizontal(),
            h.admin().then(|| bar(
                "Dashboard",
                if self.view == View::Desk { ORANGE } else { BONE },
                if self.view == View::Desk {
                    Message::BackToChat
                } else {
                    Message::Desk(desk::Act::Go(desk::Tab::Overview))
                }
            )),
            bar("People", if self.people { ORANGE } else { BONE }, Message::People),
            bar(
                "Settings",
                if self.view == View::Options { ORANGE } else { BONE },
                Message::Options
            ),
            bar(if self.dark { "Light" } else { "Dark" }, BONE, Message::Dark),
            bar("Sign out", BONE, Message::SignOut),
        ]
        .height(48);
        let main = match &self.call {
            Some(c) if self.view == View::Call => self.call(h, c),
            _ if self.view == View::Desk && h.admin() => self.desk_view(h),
            _ if self.view == View::Options => self.options(),
            _ => self.chat(h),
        };
        let mut page = column![top];
        if !h.connected {
            let line = if h.users.is_empty() {
                "Connecting"
            } else {
                "No connection to the server. Trying again."
            };
            page = page.push(
                fill(STONE, text(line).font(bold()).color(BLACK))
                    .padding([10, 20])
                    .height(iced::Shrink),
            );
        }
        if let Some(r) = &self.ring {
            let name = container(
                wide(format!("{} IS CALLING", r.name.to_uppercase()), 20., Color::WHITE).wrapping(text::Wrapping::None),
            )
            .width(Fill)
            .clip(true);
            let line = row![
                name,
                cut_button("Answer", 120., ORANGE, Message::Answer(true)),
                cut_button("Not now", 120., BONE, Message::Answer(false))
            ];
            page = page.push(fill(VIOLET, line.spacing(10).align_y(Center).padding([12, 20])).height(iced::Shrink));
        }
        if let Some(r) = &h.renewal {
            page = page.push(self.renewal(r));
        }
        if let Some(n) = &self.note {
            let line = row![
                text(n).font(bold()).color(BLACK),
                space::horizontal(),
                plain(mono("Close", 14., BLACK)).on_press(Message::CloseNote)
            ];
            page = page.push(fill(ORANGE, line.align_y(Center).padding([10, 20])).height(iced::Shrink));
        }
        fill(BLACK, page.push(row![self.side(h), main])).into()
    }

    pub fn paper(&self) -> Color {
        if self.dark {
            Color::from_rgb8(0x0d, 0x0c, 0x0b)
        } else {
            BONE
        }
    }

    pub fn ink(&self) -> Color {
        if self.dark { BONE } else { BLACK }
    }

    pub fn faint(&self) -> Color {
        if self.dark {
            STONE
        } else {
            Color::from_rgb8(0x55, 0x53, 0x4c)
        }
    }

    fn moving<'a>(&self, picture: &'a Picture, k: f32) -> Element<'a, Message> {
        Moving {
            picture,
            size: iced::Size::new(picture.w * k, picture.h * k),
            since: self.started,
            on: self.focused,
        }
        .into()
    }

    fn emoji<'a>(&'a self, h: &'a Home, e: &'a Emoji, size: f32) -> Element<'a, Message> {
        match h.pictures.get(&format!("media/{}", e.media_id)) {
            Some(Some(p)) => {
                let k = size / p.w.max(p.h);
                container(self.moving(p, k)).center(size).into()
            }
            _ => container(mono(&e.name, 10., STONE)).center(size).clip(true).into(),
        }
    }
}

impl Home {
    fn face(&self, u: &User, size: f32) -> Element<'static, Message> {
        match face_path(u).and_then(|path| self.pictures.get(&path)) {
            Some(Some(p)) => image(p.still())
                .width(size)
                .height(size)
                .content_fit(iced::ContentFit::Cover)
                .into(),
            _ => canvas(Art::Face(u.display_name.clone()))
                .width(size)
                .height(size)
                .into(),
        }
    }
}
