//! Find and replace in the SQL editor: the bar above the editor and the
//! matching it relies on. Nothing here reaches the database.

use std::ops::Range;

use iced::widget::{button, container, row, text, text_input};
use iced::{Center, Element, Fill};

use crate::app::Message;
use crate::design::{self as ui, Icon};

/// Cmd+H hides the app on macOS, so the Mac gets the usual Cmd+Option+F.
pub const SHORTCUT: &str = if cfg!(target_os = "macos") {
    "Cmd+Option+F"
} else {
    "Ctrl+H"
};

pub const INPUT: &str = "find-input";

#[derive(Debug, Clone)]
pub enum Action {
    Open,
    Close,
    Query(String),
    Replacement(String),
    ToggleCase,
    Next,
    Previous,
    Replace,
    ReplaceAll,
}

pub fn msg(action: Action) -> Message {
    Message::Find(action)
}

/// What the bar holds for one tab.
#[derive(Debug, Default)]
pub struct Find {
    pub query: String,
    pub replacement: String,
    pub case_sensitive: bool,
}

/// Ctrl+H, or Cmd+Option+F on macOS, whatever character the layout types.
pub fn shortcut(
    key: &iced::keyboard::Key,
    physical: iced::keyboard::key::Physical,
    modifiers: iced::keyboard::Modifiers,
) -> bool {
    use iced::keyboard::key::{Code, Physical};
    let is = |code, letter: &str| {
        physical == Physical::Code(code)
            || matches!(key.as_ref(), iced::keyboard::Key::Character(c) if c.eq_ignore_ascii_case(letter))
    };
    if cfg!(target_os = "macos") {
        modifiers.command() && modifiers.alt() && !modifiers.shift() && is(Code::KeyF, "f")
    } else {
        modifiers.command() && !modifiers.alt() && !modifiers.shift() && is(Code::KeyH, "h")
    }
}

/// Byte ranges of every non-overlapping match of `query` in `text`.
pub fn matches(text: &str, query: &str, case_sensitive: bool) -> Vec<Range<usize>> {
    let mut found = Vec::new();
    if query.is_empty() {
        return found;
    }
    let mut start = 0;
    while start < text.len() {
        match match_at(text, start, query, case_sensitive) {
            Some(end) => {
                found.push(start..end);
                start = end;
            }
            None => start += text[start..].chars().next().map_or(1, char::len_utf8),
        }
    }
    found
}

/// End of the match of `query` that starts at `start`, if there is one.
fn match_at(text: &str, start: usize, query: &str, case_sensitive: bool) -> Option<usize> {
    let mut rest = text[start..].char_indices();
    for wanted in query.chars() {
        let (_, found) = rest.next()?;
        let same = found == wanted || (!case_sensitive && found.to_lowercase().eq(wanted.to_lowercase()));
        if !same {
            return None;
        }
    }
    Some(start + rest.next().map_or(text.len() - start, |(offset, _)| offset))
}

/// The match to select from `selection` (the cursor when it is empty): the one
/// after or before it, wrapping around the script.
pub fn step(matches: &[Range<usize>], selection: &Range<usize>, forward: bool) -> Option<usize> {
    let count = matches.len();
    if count == 0 {
        return None;
    }
    if let Some(current) = matches.iter().position(|found| found == selection) {
        return Some(if forward {
            (current + 1) % count
        } else {
            (current + count - 1) % count
        });
    }
    Some(if forward {
        matches
            .iter()
            .position(|found| found.start >= selection.start)
            .unwrap_or(0)
    } else {
        matches
            .iter()
            .rposition(|found| found.start < selection.start)
            .unwrap_or(count - 1)
    })
}

/// `text` with every range replaced by `replacement`.
pub fn replace_all(text: &str, matches: &[Range<usize>], replacement: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    for found in matches {
        out.push_str(&text[copied..found.start]);
        out.push_str(replacement);
        copied = found.end;
    }
    out.push_str(&text[copied..]);
    out
}

/// The bar shown above the editor. `current` is the selected match, if any.
pub fn view<'a>(find: &'a Find, current: Option<usize>, total: usize) -> Element<'a, Message> {
    let query = text_input("Find", &find.query)
        .id(INPUT)
        .size(13)
        .padding(6)
        .style(ui::input)
        .on_input(|s| msg(Action::Query(s)))
        .on_submit(msg(Action::Next));
    let replacement = text_input("Replace", &find.replacement)
        .size(13)
        .padding(6)
        .style(ui::input)
        .on_input(|s| msg(Action::Replacement(s)))
        .on_submit(msg(Action::Replace));
    let count = match (current, total) {
        _ if find.query.is_empty() => String::new(),
        (_, 0) => "No matches".to_owned(),
        (Some(index), _) => format!("{} of {total}", index + 1),
        (None, 1) => "1 match".to_owned(),
        (None, _) => format!("{total} matches"),
    };
    let case = button(text("Aa").size(13).font(ui::BOLD))
        .padding([5, 8])
        .style(if find.case_sensitive {
            ui::selected
        } else {
            ui::quiet
        })
        .on_press(msg(Action::ToggleCase));
    let found = total > 0;
    let small = |label| button(text(label).size(13)).padding([6, 9]).style(ui::quiet);
    container(
        row![
            Icon::Search.draw(15.0, ui::SOFT),
            query.width(Fill),
            case,
            text(count).size(12).color(ui::SOFT).width(84),
            small("Previous").on_press_maybe(found.then_some(msg(Action::Previous))),
            small("Next").on_press_maybe(found.then_some(msg(Action::Next))),
            replacement.width(Fill),
            small("Replace").on_press_maybe(found.then_some(msg(Action::Replace))),
            small("Replace all").on_press_maybe(found.then_some(msg(Action::ReplaceAll))),
            ui::tool(Icon::Close, "Close (Esc)", msg(Action::Close)),
        ]
        .spacing(6)
        .align_y(Center),
    )
    .padding([6, 14])
    .width(Fill)
    .style(ui::surface(ui::RAISED))
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_ignore_case_unless_asked_and_never_overlap() {
        let sql = "select Name from users where name = 'ÉTÉ' -- name";
        let names: Vec<_> = matches(sql, "name", false).into_iter().map(|r| &sql[r]).collect();
        assert_eq!(names, ["Name", "name", "name"]);
        assert_eq!(matches(sql, "name", true).len(), 2);
        let accented = matches(sql, "été", false);
        assert_eq!(accented.len(), 1);
        assert_eq!(&sql[accented[0].clone()], "ÉTÉ");
        assert_eq!(matches("aaaa", "aa", true), [0..2, 2..4]);
        assert!(matches(sql, "", false).is_empty());
        assert!(matches(sql, "missing", false).is_empty());
    }

    #[test]
    fn step_moves_from_the_selection_and_wraps() {
        let found = [2..4, 10..12, 20..22];
        // From a cursor, the next match starts at or after it.
        assert_eq!(step(&found, &(5..5), true), Some(1));
        assert_eq!(step(&found, &(5..5), false), Some(0));
        assert_eq!(step(&found, &(30..30), true), Some(0));
        assert_eq!(step(&found, &(0..0), false), Some(2));
        // From a selected match, its neighbours.
        assert_eq!(step(&found, &(20..22), true), Some(0));
        assert_eq!(step(&found, &(2..4), false), Some(2));
        assert_eq!(step(&[], &(0..0), true), None);
    }

    #[test]
    fn replace_all_keeps_the_text_between_matches() {
        let sql = "select a, A from t";
        let found = matches(sql, "a", false);
        assert_eq!(replace_all(sql, &found, "amount"), "select amount, amount from t");
        assert_eq!(replace_all(sql, &found, ""), "select ,  from t");
    }
}
