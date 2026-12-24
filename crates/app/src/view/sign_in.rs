use super::*;
use iced::widget::column;

impl App {
    pub fn sign_in(&self) -> Element<'_, Message> {
        let g = &self.gate;
        let line = |label: &'static str, hint: &'static str, value: &str, m: fn(String) -> Message| {
            let input = text_input(hint, value)
                .on_input(m)
                .on_submit(Message::Enter)
                .secure(label == "Password")
                .id(label)
                .size(18)
                .padding([8, 0])
                .style(field);
            let rule = container(space())
                .width(Fill)
                .height(2)
                .style(|_| container::background(BONE));
            column![text(label).font(bold()).color(BONE), input, rule]
        };
        let mut who = row![
            line("Server", "chat.example.com", &g.server, Message::Server),
            line("Username", "", &g.user, Message::User),
            line("Password", "", &g.pass, Message::Pass)
        ];
        if g.new {
            who = who.push(line("Invite code", "", &g.invite, Message::Invite));
        }
        let button = if g.busy {
            "One moment"
        } else if g.old_key().is_some() {
            "Try again"
        } else if g.new {
            "Create account"
        } else {
            "Sign in"
        };
        who = who
            .push(cut_button(button, 170., ORANGE, Message::Enter))
            .spacing(20)
            .align_y(iced::Bottom);
        let other = if g.new {
            "I have an account"
        } else {
            "I have an invite code"
        };
        let mut foot = row![plain(mono(other, 14., STONE)).padding(0).on_press(Message::NewHere)]
            .spacing(28)
            .align_y(Center)
            .height(22);
        if let Some(why) = &g.why {
            foot = foot.push(text(why).font(bold()).color(ORANGE));
        }
        fill(
            BLACK,
            column![
                canvas(Art::SignIn("Bunker")).width(Fill).height(Fill),
                column![who, foot].spacing(18).padding([24, 40])
            ],
        )
        .into()
    }
}
