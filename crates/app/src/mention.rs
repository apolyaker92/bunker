//! Calling on people by name: `@name` in a message, and suggestions while it is being written.

use crate::net::User;

pub const EVERYONE: &str = "everyone";

fn part_of_name(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '.' | '-')
}

/// Every `@name` that is a word of its own: where it is, from the @ on, and the name. A name can end in a
/// full stop, but one that ends a sentence is not part of it, so `known` is asked about both.
pub fn names(all: &str, known: impl Fn(&str) -> bool) -> Vec<(std::ops::Range<usize>, &str)> {
    let mut found = vec![];
    for (i, _) in all.match_indices('@') {
        if all[..i]
            .chars()
            .next_back()
            .is_some_and(|c| part_of_name(c) || c == '@')
        {
            continue;
        }
        let rest = &all[i + 1..];
        let name = &rest[..rest.find(|c| !part_of_name(c)).unwrap_or(rest.len())];
        if let Some(name) = [name, name.trim_end_matches(['.', '-'])]
            .into_iter()
            .find(|n| !n.is_empty() && known(n))
        {
            found.push((i..i + 1 + name.len(), name));
        }
    }
    found
}

pub fn calls(all: &str, me: &User, from_admin: bool) -> bool {
    !names(all, |n| {
        n.eq_ignore_ascii_case(&me.username) || (from_admin && n.eq_ignore_ascii_case(EVERYONE))
    })
    .is_empty()
}

pub fn begun(line: &str, at: usize) -> Option<&str> {
    let before = line.get(..at)?;
    let i = before.rfind('@')?;
    let name = &before[i + 1..];
    let own_word = before[..i]
        .chars()
        .next_back()
        .is_none_or(|c| !part_of_name(c) && c != '@');
    (own_word && name.chars().all(part_of_name)).then_some(name)
}

/// How well what was typed fits someone. Less is better.
pub fn fits(u: &User, typed: &str) -> Option<u8> {
    let (typed, name, shown) = (
        typed.to_lowercase(),
        u.username.to_lowercase(),
        u.display_name.to_lowercase(),
    );
    if name.starts_with(&typed) || shown.starts_with(&typed) {
        return Some(0);
    }
    shown
        .split(' ')
        .any(|w| w.starts_with(&typed))
        .then_some(1)
        .or(name.contains(&typed).then_some(2))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user(name: &str, shown: &str) -> User {
        serde_json::from_value(serde_json::json!({ "id": 1, "username": name, "displayName": shown })).unwrap()
    }

    #[test]
    fn names_are_words_of_their_own() {
        let known = |n: &str| ["ann", "j.r", "bob-"].contains(&n);
        let found = |s| {
            names(s, known)
                .into_iter()
                .map(|(r, n)| (r.start, n))
                .collect::<Vec<_>>()
        };
        assert_eq!(found("@ann, hi (@ann) @ann."), [(0, "ann"), (10, "ann"), (16, "ann")]);
        assert_eq!(found("@j.r. and @bob-"), [(0, "j.r"), (10, "bob-")]);
        assert!(found("mail me@ann @@ann @annie @ é@ann").is_empty());
        assert_eq!(found("é @ann"), [(3, "ann")]);
    }

    #[test]
    fn a_message_calls_on_someone() {
        let ann = user("ann", "Ann Lee");
        assert!(calls("hey @ANN!", &ann, false) && !calls("hey ann, @annie", &ann, false));
        assert!(calls("@everyone dinner", &ann, true) && !calls("@everyone dinner", &ann, false));
    }

    #[test]
    fn suggestions_follow_the_cursor() {
        assert_eq!(begun("hi @an there", 6), Some("an"));
        assert_eq!(begun("hi @", 4), Some(""));
        for (line, at) in [("hi @an there", 7), ("a@an", 4), ("hi", 2), ("é", 1), ("@@", 2)] {
            assert_eq!(begun(line, at), None, "{line:?}");
        }
        let ann = user("ann_l", "Mary Ann");
        assert_eq!(
            ["an", "MARY", "_l", "bob"].map(|t| fits(&ann, t)),
            [Some(0), Some(0), Some(2), None]
        );
        assert_eq!(fits(&user("x", "Mary Ann"), "ann"), Some(1));
    }
}
