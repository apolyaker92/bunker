use super::*;

pub fn bold() -> Font {
    Font {
        weight: iced::font::Weight::Bold,
        ..TEXT
    }
}

pub fn wide<'a>(s: impl text::IntoFragment<'a>, size: f32, c: Color) -> iced::widget::Text<'a> {
    text(s).font(WIDE).size(size).color(c).shaping(Shaping::Advanced)
}

pub fn mono<'a>(s: impl text::IntoFragment<'a>, size: f32, c: Color) -> iced::widget::Text<'a> {
    text(s).font(MONO).size(size).color(c)
}

pub fn fill<'a>(c: Color, e: impl Into<Element<'a, Message>>) -> container::Container<'a, Message> {
    container(e)
        .width(Fill)
        .height(Fill)
        .style(move |_| container::background(c))
}

pub fn under<'a>(art: Art, e: impl Into<Element<'a, Message>>) -> Element<'a, Message> {
    Stack::with_children([e.into()])
        .push_under(canvas(art).width(Fill).height(Fill))
        .into()
}

pub fn labelled<'a>(e: Element<'a, Message>, label: String, light: bool) -> Element<'a, Message> {
    let tag = container(wide(label, 17., if light { BLACK } else { BONE })).padding(iced::Padding {
        top: 7.,
        right: 22.,
        bottom: 7.,
        left: 14.,
    });
    stack![
        e,
        container(under(Art::Label { light }, tag))
            .width(Fill)
            .height(Fill)
            .align_y(iced::Bottom)
    ]
    .into()
}

pub fn hint<'a>(e: impl Into<Element<'a, Message>>, name: String) -> Element<'a, Message> {
    let name = container(mono(name, 14., BONE))
        .padding([4, 8])
        .style(|_| container::background(BLACK).border(iced::border::width(1).color(STONE)));
    tooltip(e, name, tooltip::Position::Top).into()
}

pub fn plain<'a>(e: impl Into<Element<'a, Message>>) -> button::Button<'a, Message> {
    button(e).style(|_, _| button::Style::default())
}

pub fn solid(s: &'static str, bg: Color, fg: Color, m: Message) -> Element<'static, Message> {
    button(container(mono(s, 16., fg)).center(Fill))
        .width(Fill)
        .height(Fill)
        .on_press(m)
        .style(move |_, _| button::Style {
            background: Some(bg.into()),
            ..Default::default()
        })
        .into()
}

pub fn bar(s: &'static str, c: Color, m: Message) -> Element<'static, Message> {
    plain(container(mono(s, 14., c)).center_y(Fill))
        .height(Fill)
        .padding([0, 20])
        .on_press(m)
        .into()
}

pub fn cut_button(label: &'static str, width: f32, color: Color, press: Message) -> Element<'static, Message> {
    canvas(CutButton { label, color, press }).width(width).height(44).into()
}

pub fn field(_: &Theme, _: text_input::Status) -> text_input::Style {
    text_input::Style {
        background: Color::TRANSPARENT.into(),
        border: Default::default(),
        icon: BONE,
        placeholder: STONE,
        value: BONE,
        selection: VIOLET,
    }
}
