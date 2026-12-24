use super::*;

#[derive(Clone, Copy, Debug)]
pub enum Piece<'a> {
    Text(&'a str),
    Emoji(&'a Emoji),
    Name(Option<&'a User>),
}

pub fn pieces<'a>(all: &'a str, emojis: &'a [Emoji], users: &'a [User], from_admin: bool) -> Vec<Vec<Vec<Piece<'a>>>> {
    let word = |w: &'a str| {
        let (mut out, mut rest, mut from) = (vec![], w, 0);
        while let Some(i) = rest[from..].find(':').map(|i| i + from) {
            let Some(len) = rest[i + 1..].find(':') else { break };
            let name = &rest[i + 1..i + 1 + len];
            match emojis.iter().find(|e| e.name.eq_ignore_ascii_case(name)) {
                Some(e) => {
                    if i > 0 {
                        out.push(Piece::Text(&rest[..i]));
                    }
                    out.push(Piece::Emoji(e));
                    (rest, from) = (&rest[i + len + 2..], 0);
                }
                // The second colon may start a name of its own
                None => from = i + 1,
            }
        }
        if !rest.is_empty() || out.is_empty() {
            out.push(Piece::Text(rest));
        }
        out
    };
    let find = |name: &str| users.iter().find(|u| u.username.eq_ignore_ascii_case(name));
    let known = |name: &str| find(name).is_some() || (from_admin && name.eq_ignore_ascii_case(mention::EVERYONE));
    let named = |p: Piece<'a>| {
        let Piece::Text(s) = p else { return vec![p] };
        let (mut out, mut last) = (vec![], 0);
        for (at, name) in mention::names(s, known) {
            if at.start > last {
                out.push(Piece::Text(&s[last..at.start]));
            }
            out.push(Piece::Name(find(name)));
            last = at.end;
        }
        if last < s.len() || out.is_empty() {
            out.push(Piece::Text(&s[last..]));
        }
        out
    };
    let word = |w| word(w).into_iter().flat_map(named).collect();
    all.split('\n')
        .map(|line| line.split(' ').map(word).collect())
        .collect()
}

/// What an emoji can be called.
pub fn emoji_name(typed: &str) -> String {
    let all = typed.trim().chars().map(|c| {
        if matches!(c, ' ' | '-') {
            '_'
        } else {
            c.to_ascii_lowercase()
        }
    });
    all.filter(|c| c.is_ascii_alphanumeric() || *c == '_')
        .take(32)
        .collect()
}

pub fn written(c: &text_editor::Content) -> String {
    let all = c.text().replace("\r\n", "\n").replace('\r', "\n");
    all.trim()
        .chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .collect()
}

pub fn editable(m: &Msg) -> bool {
    m.poll.is_none() && m.sticker.is_none()
}

pub fn when(ms: i64) -> DateTime<Local> {
    DateTime::from_timestamp_millis(ms)
        .unwrap_or_default()
        .with_timezone(&Local)
}

pub fn day_name(day: NaiveDate, today: NaiveDate) -> String {
    match (today - day).num_days() {
        0 => "Today".into(),
        1 => "Yesterday".into(),
        2..7 => day.format("%A").to_string(),
        _ => day.format("%B %-d, %Y").to_string(),
    }
}

pub fn size(bytes: u64) -> String {
    match bytes {
        0..1024 => format!("{bytes} bytes"),
        1024..1_048_576 => format!("{} KB", bytes / 1024),
        _ => format!("{:.1} MB", bytes as f64 / 1_048_576.),
    }
}
