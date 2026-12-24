//! The cut-corner block letters. Drawn on a 100 x 160 grid with 30-unit strokes, as on the website.
//! Paths only use M, H, V, L and Z with absolute coordinates.

use iced::Point;
use iced::widget::canvas::path::Builder;

const LETTERS: &[(char, f32, &str)] = &[
    ('A', 100., "M18 0H82L100 18V160H70V108H30V160H0V18ZM30 30V78H70V30Z"),
    (
        'B',
        100.,
        "M0 0H82L100 18V66L88 80L100 94V142L82 160H0ZM30 30V65H70V30ZM30 95V130H70V95Z",
    ),
    (
        'C',
        100.,
        "M18 0H82L100 18V50H70V30H30V130H70V110H100V142L82 160H18L0 142V18Z",
    ),
    ('D', 100., "M0 0H82L100 18V142L82 160H0ZM30 30V130H70V30Z"),
    ('E', 100., "M0 0H100V30H30V65H86V95H30V130H100V160H0Z"),
    ('F', 100., "M0 0H100V30H30V65H86V95H30V160H0Z"),
    (
        'G',
        100.,
        "M18 0H82L100 18V46H70V30H30V130H70V98H52V70H100V142L82 160H18L0 142V18Z",
    ),
    ('H', 100., "M0 0H30V65H70V0H100V160H70V95H30V160H0Z"),
    ('I', 30., "M0 0H30V160H0Z"),
    ('J', 100., "M70 0H100V142L82 160H18L0 142V108H30V130H70Z"),
    (
        'K',
        100.,
        "M0 0H30V65H52L70 45V0H100V58L82 80L100 102V160H70V115L52 95H30V160H0Z",
    ),
    ('L', 100., "M0 0H30V130H100V160H0Z"),
    ('M', 150., "M0 160V18L18 0H132L150 18V160H120V30H90V136H60V30H30V160Z"),
    ('N', 100., "M0 0H82L100 18V160H70V30H30V160H0Z"),
    ('O', 100., "M18 0H82L100 18V142L82 160H18L0 142V18ZM30 30V130H70V30Z"),
    ('P', 100., "M0 0H82L100 18V88L82 106H30V160H0ZM30 30V76H70V30Z"),
    ('Q', 100., "M18 0H82L100 18V160H66L60 160H18L0 142V18ZM30 30V130H70V30Z"),
    (
        'R',
        100.,
        "M0 0H82L100 18V74L90 86L100 98V160H70V104H30V160H0ZM30 30V74H70V30Z",
    ),
    (
        'S',
        100.,
        "M18 0H82L100 18V46H70V30H30V65H82L100 83V142L82 160H18L0 142V114H30V130H70V95H18L0 77V18Z",
    ),
    ('T', 100., "M0 0H100V30H65V160H35V30H0Z"),
    ('U', 100., "M0 0H30V130H70V0H100V142L82 160H18L0 142Z"),
    ('V', 100., "M0 0H30V110L50 130L70 110V0H100V122L62 160H38L0 122Z"),
    ('W', 150., "M0 0H30V130H60V24H90V130H120V0H150V142L132 160H18L0 142Z"),
    (
        'X',
        100.,
        "M0 0H30V50L50 66L70 50V0H100V60L76 80L100 100V160H70V110L50 94L30 110V160H0V100L24 80L0 60Z",
    ),
    ('Y', 100., "M0 0H30V66H70V0H100V78L82 96H65V160H35V96H18L0 78Z"),
    ('Z', 100., "M0 0H100V44L36 130H100V160H0V116L64 30H0Z"),
    ('0', 100., "M18 0H82L100 18V142L82 160H18L0 142V18ZM30 30V130H70V30Z"),
    ('1', 65., "M0 0H65V160H35V30H0Z"),
    ('2', 100., "M0 0H82L100 18V77L82 95H30V130H100V160H0V83L18 65H70V30H0Z"),
    (
        '3',
        100.,
        "M0 0H82L100 18V66L88 80L100 94V142L82 160H0V130H70V95H20V65H70V30H0Z",
    ),
    ('4', 100., "M0 0H30V70H70V0H100V160H70V100H18L0 82Z"),
    ('5', 100., "M0 0H100V30H30V65H82L100 83V142L82 160H0V130H70V95H0Z"),
    (
        '6',
        100.,
        "M18 0H100V30H30V65H82L100 83V142L82 160H18L0 142V18ZM30 95V130H70V95Z",
    ),
    ('7', 100., "M0 0H100V44L60 160H28L68 30H0Z"),
    (
        '8',
        100.,
        "M18 0H82L100 18V66L88 80L100 94V142L82 160H18L0 142V94L12 80L0 66V18ZM30 30V65H70V30ZM30 95V130H70V95Z",
    ),
    ('9', 100., "M18 0H82L100 18V160H70V95H18L0 77V18ZM30 30V65H70V30Z"),
    ('-', 60., "M0 65H60V95H0Z"),
];

fn find(c: char) -> Option<(f32, &'static str)> {
    LETTERS.iter().find(|l| l.0 == c).map(|l| (l.1, l.2))
}

/// How wide the word is on the letter grid, or `None` when a character has no block letter
/// (the caller then uses an ordinary font).
pub fn width(word: &str) -> Option<f32> {
    let mut x = 0.;
    for c in word.to_uppercase().chars() {
        x += if c == ' ' { 50. } else { find(c)?.0 + 10. };
    }
    Some((x - 10.).max(0.))
}

/// Adds the word's outlines, with the top left at `at`. Fill it with the even-odd rule.
pub fn draw(b: &mut Builder, word: &str, at: Point, sx: f32, sy: f32) {
    let mut x = 0.;
    for c in word.to_uppercase().chars() {
        let Some((w, d)) = find(c) else {
            x += 50.;
            continue;
        };
        trace(b, d, |p| Point::new(at.x + (x + p.x) * sx, at.y + p.y * sy));
        x += w + 10.;
    }
}

fn trace(b: &mut Builder, d: &str, place: impl Fn(Point) -> Point) {
    let mut now = Point::ORIGIN;
    let mut rest = d;
    while let Some(op) = rest.chars().next() {
        let body = &rest[1..];
        let end = body.find(|c: char| c.is_ascii_uppercase()).unwrap_or(body.len());
        let n: Vec<f32> = body[..end].split_whitespace().filter_map(|v| v.parse().ok()).collect();
        match (op, n.as_slice()) {
            ('M' | 'L', [x, y]) => now = Point::new(*x, *y),
            ('H', [x]) => now.x = *x,
            ('V', [y]) => now.y = *y,
            _ => {}
        }
        match op {
            'M' => b.move_to(place(now)),
            'Z' => b.close(),
            _ => b.line_to(place(now)),
        }
        rest = &body[end..];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whole_alphabet_and_digits_exist() {
        assert!(('A'..='Z').chain('0'..='9').all(|c| find(c).is_some()));
    }

    #[test]
    fn every_path_is_valid_and_stays_on_its_grid() {
        for (c, w, d) in LETTERS {
            assert!(d.starts_with('M') && d.ends_with('Z'), "{c}");
            for part in d.split_inclusive(|c: char| c.is_ascii_uppercase()) {
                let op_args = part.trim_end_matches(|c: char| c.is_ascii_uppercase());
                assert!(
                    op_args.split_whitespace().all(|v| v.parse::<f32>().is_ok()),
                    "{c}: {part}"
                );
            }
            trace(&mut Builder::new(), d, |p| {
                assert!((0. ..=*w).contains(&p.x) && (0. ..=160.).contains(&p.y), "{c}: {p:?}");
                p
            });
        }
    }

    #[test]
    fn names_without_block_letters_are_reported() {
        assert_eq!(width("AB"), Some(210.));
        assert_eq!(width("привет"), None);
        assert_eq!(width("a&b"), None);
    }
}
