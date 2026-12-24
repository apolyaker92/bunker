//! Everything drawn by hand: halftone ink, faces, crosses, cut-corner shapes and the poster.

use crate::glyphs;
use iced::widget::canvas::{self, Action, Cache, Event, Fill, Frame, Geometry, Path, fill::Rule};
use iced::{Color, Font, Pixels, Point, Rectangle, Renderer, Size, Theme, Vector, alignment, mouse};
use std::cell::Cell;
use std::hash::{DefaultHasher, Hash, Hasher};

pub const ORANGE: Color = Color::from_rgb8(0xff, 0x4d, 0x00);
pub const VIOLET: Color = Color::from_rgb8(0x3d, 0x17, 0xff);
pub const BONE: Color = Color::from_rgb8(0xec, 0xeb, 0xe6);
pub const STONE: Color = Color::from_rgb8(0xa8, 0xa5, 0x9b);
pub const BLACK: Color = Color::BLACK;

// Bold, so that scripts the font lacks fall back to a bold system font
pub const WIDE: Font = Font { weight: iced::font::Weight::Bold, ..Font::with_name("Client Wide") };
pub const TEXT: Font = Font::with_name("Client Text");
pub const MONO: Font = Font::with_name("Client Mono");

/// A rectangle with corners cut off: top left, top right, bottom right, bottom left.
pub fn cut(at: Point, s: Size, c: [f32; 4]) -> Path {
    let (l, t, r, b) = (at.x, at.y, at.x + s.width, at.y + s.height);
    Path::new(|p| {
        p.move_to(Point::new(l + c[0], t));
        p.line_to(Point::new(r - c[1], t));
        p.line_to(Point::new(r, t + c[1]));
        p.line_to(Point::new(r, b - c[2]));
        p.line_to(Point::new(r - c[2], b));
        p.line_to(Point::new(l + c[3], b));
        p.line_to(Point::new(l, b - c[3]));
        p.line_to(Point::new(l, t + c[0]));
        p.close();
    })
}

/// Black dots on a staggered grid; `dark` gives how much ink (0 to 1) goes at a point.
fn halftone(f: &mut Frame, area: Size, cell: f32, dark: impl Fn(f32, f32) -> f32) {
    let dots = Path::new(|p| {
        let (mut y, mut odd) = (cell / 2., false);
        while y < area.height + cell {
            let mut x = if odd { cell } else { cell / 2. };
            while x < area.width + cell {
                let v = dark(x / area.width, y / area.height).clamp(0., 1.);
                if v > 0.04 {
                    p.circle(Point::new(x, y), v.sqrt() * cell * 0.74);
                }
                x += cell;
            }
            y += cell;
            odd = !odd;
        }
    });
    f.fill(&dots, BLACK);
}

fn slope(seed: f32, x: f32, y: f32) -> f32 {
    let ridge = 0.5 + 0.2 * (x * 5. + seed).sin() + 0.09 * (x * 13. + seed * 2.).sin() + 0.04 * (x * 31. + seed * 3.).sin();
    let t = ridge - (1. - x) * 0.55;
    let sky = if y < t { ((t - y) * 5.).min(1.) * if x > 0.45 { 1. } else { 0.2 } } else { 0. };
    let snow = if y > t { (0.55 - (y - t) * 1.5).max(0.) * x * x * (0.7 + 0.5 * (x * 18. - y * 26. + seed).sin()) } else { 0. };
    sky + snow
}

fn bust(light: f32, stretch: f32, x: f32, y: f32) -> f32 {
    let x = (x - 0.5) * stretch + 0.5;
    if ((x - 0.5) / 0.2).hypot((y - 0.4) / 0.25) < 1. {
        0.1 + ((x - light).abs() * 1.9 - 0.17).max(0.) + if y < 0.27 { 0.8 } else { 0. }
    } else if ((x - 0.5) / 0.42).hypot((y - 1.08) / 0.42) < 1. {
        0.6 + 0.3 * (x * 22.).sin()
    } else {
        0.
    }
}

/// A colour and a light direction for each person, always the same for the same name.
pub fn person(name: &str) -> (Color, f32) {
    let colors = [ORANGE, BONE, Color::from_rgb8(0x8f, 0x7b, 0xff), Color::from_rgb8(0xff, 0xb1, 0x99), Color::from_rgb8(0xc9, 0xc6, 0xbb)];
    let n = name.bytes().fold(0usize, |n, b| n.wrapping_mul(31).wrapping_add(b as usize));
    (colors[n % 5], [0.3, 0.7, 0.35, 0.72, 0.5][n % 5])
}

/// Still artwork. It is drawn once and kept until its size or content changes.
#[derive(Clone, Debug, Hash)]
pub enum Art {
    /// The orange header with the channel's name.
    Poster(String),
    /// The sign-in screen with the server's name.
    SignIn(String),
    Face(String),
    Tile { name: String, talking: bool },
    /// Registration crosses, starting at this column and row so they stay off text.
    Crosses(u8, u8),
    /// The selected channel: one cut corner.
    Tab,
    Chip { on: bool, dark: bool },
    Unread,
    Label { light: bool },
}

#[derive(Default)]
pub struct Kept {
    cache: Cache,
    key: Cell<u64>,
}

impl<M> canvas::Program<M> for Art {
    type State = Kept;

    fn draw(&self, kept: &Kept, r: &Renderer, _: &Theme, bounds: Rectangle, _: mouse::Cursor) -> Vec<Geometry> {
        let mut h = DefaultHasher::new();
        self.hash(&mut h);
        if kept.key.replace(h.finish()) != h.finish() {
            kept.cache.clear();
        }
        vec![kept.cache.draw(r, bounds.size(), |f| self.paint(f))]
    }
}

impl Art {
    fn paint(&self, f: &mut Frame) {
        let s = f.size();
        let all = |f: &mut Frame, c| f.fill_rectangle(Point::ORIGIN, s, c);
        match self {
            Art::Poster(name) => {
                all(f, ORANGE);
                let end = word(f, name, Point::new(28., 26.), Size::new(s.width - 56., 96.), false) / s.width;
                let seed = name.chars().count() as f32 * 1.7;
                // The ink thins out over the name so it stays readable
                halftone(f, s, 6., |x, y| slope(seed, x, y) * (0.22 + 0.78 * ((x - end + 0.06) * 9.).clamp(0., 1.)));
            }
            Art::SignIn(name) => {
                all(f, ORANGE);
                let words: Vec<_> = name.split_whitespace().collect();
                let side = s.width * 0.032;
                let line = s.height * 0.72 / words.len() as f32;
                for (i, w) in words.iter().enumerate() {
                    let y = s.height * 0.22 + line * i as f32;
                    word(f, w, Point::new(side, y), Size::new(s.width - side * 2., line * 0.965), true);
                }
                halftone(f, s, 8., |x, y| {
                    let t = 0.05 + 0.3 * x.powf(2.2) - 0.05 * (x * 9.).sin();
                    let sky = if y < t { ((t - y) * 9.).min(1.) * if x > 0.5 { 1. } else { 0.35 } } else { 0. };
                    sky + 0.8 * (x - 0.55).max(0.) * (1. - (y - 0.93 + 0.25 * x).abs() * 5.).max(0.)
                });
            }
            Art::Face(name) => {
                let (color, light) = person(name);
                f.fill(&cut(Point::ORIGIN, s, [s.width * 0.2, 0., s.width * 0.2, 0.]), color);
                halftone(f, s, if s.width < 40. { 2.6 } else { 3. }, |x, y| {
                    // Keep the cut corners clear
                    if x > 0.98 || y > 0.98 || x + y > 1.76 { 0. } else { bust(light, 1., x, y) }
                });
            }
            Art::Tile { name, talking } => {
                all(f, if *talking { ORANGE } else { STONE });
                halftone(f, s, 6., |x, y| bust(person(name).1, s.width / s.height, x, y));
            }
            Art::Crosses(col, line) => {
                let lines = Path::new(|p| {
                    let mut y = 32. + 64. * *line as f32;
                    while y < s.height {
                        let mut x = 32. + 64. * *col as f32;
                        while x < s.width {
                            p.rectangle(Point::new(x - 5., y - 0.75), Size::new(10., 1.5));
                            p.rectangle(Point::new(x - 0.75, y - 5.), Size::new(1.5, 10.));
                            x += 64.;
                        }
                        y += 64.;
                    }
                });
                f.fill(&lines, Color { a: 0.55, ..BLACK });
            }
            Art::Tab => f.fill(&cut(Point::ORIGIN, s, [0., 0., 14., 0.]), ORANGE),
            Art::Chip { on, dark } => {
                let c = match (on, dark) {
                    (true, _) => VIOLET,
                    (_, true) => Color::from_rgb8(0x21, 0x1f, 0x1c),
                    _ => Color::from_rgb8(0xdf, 0xdd, 0xd5),
                };
                f.fill(&cut(Point::ORIGIN, s, [6., 0., 6., 0.]), c);
            }
            Art::Unread => f.fill(&cut(Point::ORIGIN, s, [5., 0., 5., 0.]), ORANGE),
            Art::Label { light } => f.fill(&cut(Point::ORIGIN, s, [0., 12., 0., 0.]), if *light { BONE } else { BLACK }),
        }
    }
}

/// Draws a name in block letters inside `room` and returns where it ends. `stretch` fills the room
/// exactly. Names with characters we have no block letter for use the wide font instead.
fn word(f: &mut Frame, name: &str, at: Point, room: Size, stretch: bool) -> f32 {
    let Some(w) = glyphs::width(name) else {
        let size = (room.height * 0.8).min(room.width / name.chars().count().max(1) as f32 / 0.85);
        f.fill_text(canvas::Text {
            content: name.to_uppercase(),
            position: Point::new(at.x, at.y + room.height / 2.),
            color: BONE,
            size: Pixels(size),
            font: WIDE,
            align_y: alignment::Vertical::Center,
            shaping: iced::widget::text::Shaping::Advanced,
            ..Default::default()
        });
        return at.x + name.chars().count() as f32 * size * 0.85;
    };
    let (sx, sy) = if stretch { (room.width / w, room.height / 160.) } else { let k = (room.height / 160.).min(room.width / w); (k, k) };
    let shape = Path::new(|b| glyphs::draw(b, name, at, sx, sy));
    f.fill(&shape, Fill { rule: Rule::EvenOdd, ..Fill::from(BONE) });
    at.x + w * sx
}

/// A button with two cut corners.
pub struct CutButton<M> {
    pub label: &'static str,
    pub color: Color,
    pub press: M,
}

impl<M: Clone> canvas::Program<M> for CutButton<M> {
    type State = bool;

    fn update(&self, over: &mut bool, event: &Event, bounds: Rectangle, cursor: mouse::Cursor) -> Option<Action<M>> {
        match event {
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) if cursor.is_over(bounds) => {
                Some(Action::publish(self.press.clone()).and_capture())
            }
            Event::Mouse(_) if std::mem::replace(over, cursor.is_over(bounds)) != *over => Some(Action::request_redraw()),
            _ => None,
        }
    }

    fn draw(&self, over: &bool, r: &Renderer, _: &Theme, bounds: Rectangle, _: mouse::Cursor) -> Vec<Geometry> {
        let mut f = Frame::new(r, bounds.size());
        let hover = if self.color == BONE { ORANGE } else { BONE };
        f.fill(&cut(Point::ORIGIN, f.size(), [12., 0., 12., 0.]), if *over { hover } else { self.color });
        f.fill_text(canvas::Text {
            content: self.label.into(),
            position: f.center() + Vector::new(0., 0.),
            color: BLACK,
            size: Pixels(16.),
            font: MONO,
            align_x: iced::widget::text::Alignment::Center,
            align_y: alignment::Vertical::Center,
            ..Default::default()
        });
        vec![f.into_geometry()]
    }

    fn mouse_interaction(&self, _: &bool, bounds: Rectangle, cursor: mouse::Cursor) -> mouse::Interaction {
        if cursor.is_over(bounds) { mouse::Interaction::Pointer } else { mouse::Interaction::default() }
    }
}
