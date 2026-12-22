//! Find and replace in the SQL editor: the bar above the editor and the
//! matching it relies on. Nothing here reaches the database.

use std::ops::Range;

use iced::widget::{button, column, container, responsive, row, text, text_input};
use iced::{Center, Element, Fill, Shrink};

use crate::app::Message;
use crate::design::{self as ui, Icon};

/// Cmd+H hides the app on macOS, so the Mac gets the usual Cmd+Option+F.
pub const SHORTCUT: &str = if cfg!(target_os = "macos") {
    "Cmd+Option+F"
} else {
    "Ctrl+H"
};

pub const INPUT: &str = "find-input";

/// Below this width the buttons leave little room for the text fields on one
/// row. The slack covers Linux, whose default font makes the buttons wider.
const ONE_ROW: f32 = 900.0;

#[derive(Debug, Clone)]
pub enum Action {
    Open,
    Close,
    Query(String),
    Replacement(String),
    ToggleCase,
    ToggleWholeWord,
    ToggleInSelection,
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
    pub whole_word: bool,
    /// Byte range of the editor text that In selection limits the search to.
    /// It moves with edits, not with the cursor, so jumping between matches
    /// (which selects them) keeps the original block.
    pub scope: Option<Range<usize>>,
    /// The multi-line selection the bar opened with, for turning In selection
    /// back on after the search has moved the selection to a match.
    pub opened_with: Option<Range<usize>>,
}

impl Find {
    /// Matches of the query in `text` that the options allow.
    pub fn found(&self, text: &str) -> Vec<Range<usize>> {
        let mut found = matches(text, &self.query, self.case_sensitive, self.whole_word);
        if let Some(scope) = &self.scope {
            found.retain(|range| range.start >= scope.start && range.end <= scope.end);
        }
        found
    }

    /// Keeps the scope on the same text after an edit turned `before` into
    /// `after` (a replacement, undo, redo or typing).
    pub fn follow_edit(&mut self, before: &str, after: &str) {
        if let Some(scope) = &mut self.scope {
            *scope = shift(scope.clone(), before, after);
        }
    }
}

/// `scope` moved through the one changed region between `before` and `after`:
/// text before the change keeps its offsets, text after it shifts, and a
/// scope that holds the change grows or shrinks with it.
fn shift(scope: Range<usize>, before: &str, after: &str) -> Range<usize> {
    let prefix: usize = before
        .chars()
        .zip(after.chars())
        .take_while(|(a, b)| a == b)
        .map(|(a, _)| a.len_utf8())
        .sum();
    let room = before.len().min(after.len()) - prefix;
    let mut suffix = 0;
    for (a, b) in before.chars().rev().zip(after.chars().rev()) {
        if a != b || suffix + a.len_utf8() > room {
            break;
        }
        suffix += a.len_utf8();
    }
    let (old_end, new_end) = (before.len() - suffix, after.len() - suffix);
    let start = if scope.start >= old_end {
        scope.start - old_end + new_end
    } else {
        scope.start.min(prefix)
    };
    let end = if scope.end <= prefix {
        scope.end
    } else {
        scope.end.max(old_end) - old_end + new_end
    };
    start..end.max(start)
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

/// Byte ranges of every non-overlapping match of `query` in `text`. A whole
/// word match has no letter, digit or `_` right before or after it, so `id`
/// does not match inside `customer_id` or `idé`.
pub fn matches(text: &str, query: &str, case_sensitive: bool, whole_word: bool) -> Vec<Range<usize>> {
    let mut found = Vec::new();
    if query.is_empty() {
        return found;
    }
    let mut start = 0;
    while start < text.len() {
        let end = match_at(text, start, query, case_sensitive)
            .filter(|&end| !whole_word || (!word_before(text, start) && !word_after(text, end)));
        match end {
            Some(end) => {
                found.push(start..end);
                start = end;
            }
            None => start += text[start..].chars().next().map_or(1, char::len_utf8),
        }
    }
    found
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn word_before(text: &str, at: usize) -> bool {
    text[..at].chars().next_back().is_some_and(is_word)
}

fn word_after(text: &str, at: usize) -> bool {
    text[at..].chars().next().is_some_and(is_word)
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
pub fn view(find: &Find, current: Option<usize>, total: usize) -> Element<'_, Message> {
    responsive(move |size| bar(find, current, total, size.width < ONE_ROW))
        .height(Shrink)
        .into()
}

fn bar(find: &Find, current: Option<usize>, total: usize, narrow: bool) -> Element<'_, Message> {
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
    let toggle = |label, hint, on: bool, action| {
        let button = button(text(label).size(13).font(ui::BOLD))
            .padding([5, 8])
            .style(if on { ui::selected } else { ui::quiet })
            .on_press(msg(action));
        iced::widget::tooltip(
            button,
            text(hint).size(12),
            iced::widget::tooltip::Position::Bottom,
        )
        .style(ui::frame(ui::RAISED, ui::LINE))
        .padding(7)
        .gap(4)
    };
    let case = toggle("Aa", "Match case", find.case_sensitive, Action::ToggleCase);
    let word = toggle("ab", "Whole word", find.whole_word, Action::ToggleWholeWord);
    let scope = toggle(
        "In selection",
        "Search only the selected text",
        find.scope.is_some(),
        Action::ToggleInSelection,
    );
    let found = total > 0;
    let small = |label| button(text(label).size(13)).padding([6, 9]).style(ui::quiet);
    let search = row![
        Icon::Search.draw(15.0, ui::SOFT),
        query.width(Fill),
        case,
        word,
        scope,
        text(count).size(12).color(ui::SOFT).width(84),
    ]
    .spacing(6)
    .align_y(Center);
    let actions: [Element<'_, Message>; 5] = [
        small("Previous")
            .on_press_maybe(found.then_some(msg(Action::Previous)))
            .into(),
        small("Next")
            .on_press_maybe(found.then_some(msg(Action::Next)))
            .into(),
        replacement.width(Fill).into(),
        small("Replace")
            .on_press_maybe(found.then_some(msg(Action::Replace)))
            .into(),
        small("Replace all")
            .on_press_maybe(found.then_some(msg(Action::ReplaceAll)))
            .into(),
    ];
    let close = ui::tool(Icon::Close, "Close (Esc)", msg(Action::Close));
    // Both shapes start with the same row, so the search field keeps its focus on a resize.
    let rows = if narrow {
        column![search.push(close), row(actions).spacing(6).align_y(Center)]
    } else {
        column![search.extend(actions).push(close)]
    };
    container(rows.spacing(6))
        .padding([6, 14])
        .width(Fill)
        .style(ui::surface(ui::RAISED))
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use iced::advanced::layout::{self, Layout};
    use iced::advanced::renderer::Headless;
    use iced::advanced::widget::{operation::Focusable, Id, Operation, Tree};
    use iced::{Rectangle, Size};

    #[test]
    fn matches_ignore_case_unless_asked_and_never_overlap() {
        let sql = "select Name from users where name = 'ÉTÉ' -- name";
        let names: Vec<_> = matches(sql, "name", false, false)
            .into_iter()
            .map(|r| &sql[r])
            .collect();
        assert_eq!(names, ["Name", "name", "name"]);
        assert_eq!(matches(sql, "name", true, false).len(), 2);
        let accented = matches(sql, "été", false, false);
        assert_eq!(accented.len(), 1);
        assert_eq!(&sql[accented[0].clone()], "ÉTÉ");
        assert_eq!(matches("aaaa", "aa", true, false), [0..2, 2..4]);
        assert!(matches(sql, "", false, false).is_empty());
        assert!(matches(sql, "missing", false, false).is_empty());
    }

    #[test]
    fn whole_word_needs_a_boundary_on_both_sides() {
        let sql = "select id, customer_id, id_x, \"id\", t.id, idé, éid, ID from t where id=1";
        let words: Vec<_> = matches(sql, "id", false, true)
            .into_iter()
            .map(|r| &sql[r])
            .collect();
        assert_eq!(words, ["id", "id", "id", "ID", "id"]);
        assert_eq!(matches(sql, "id", true, true).len(), 4);
        // Accents count as letters, case folding still applies.
        let sql = "été, Été, étés";
        assert_eq!(matches(sql, "ÉTÉ", false, true), [0..5, 7..12]);
    }

    #[test]
    fn scope_limits_matches_and_follows_edits() {
        let sql = "select id from a;\nselect id from b;\nselect id from c;";
        let second = sql.find("select id from b").unwrap();
        let mut find = Find {
            query: "id".into(),
            scope: Some(second..second + "select id from b;".len()),
            ..Find::default()
        };
        assert_eq!(find.found(sql), vec![(second + 7)..(second + 9)]);
        // A change before the scope moves it; one inside resizes it; one after leaves it.
        let edited = format!("-- é\n{sql}");
        find.follow_edit(sql, &edited);
        assert_eq!(find.found(&edited).len(), 1);
        assert_eq!(&edited[find.scope.clone().unwrap()], "select id from b;");
        let longer = edited.replacen("from b", "from bigger", 1);
        find.follow_edit(&edited, &longer);
        assert_eq!(&longer[find.scope.clone().unwrap()], "select id from bigger;");
        let tail = format!("{longer}\nselect id;");
        find.follow_edit(&longer, &tail);
        assert_eq!(&tail[find.scope.clone().unwrap()], "select id from bigger;");
    }

    /// Focuses a field when `focus` names it, and notes each field's width and focus.
    #[derive(Default)]
    struct Fields {
        focus: Option<Id>,
        seen: Vec<(f32, bool)>,
    }

    impl Operation for Fields {
        fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation)) {
            operate(self);
        }
        fn focusable(&mut self, id: Option<&Id>, bounds: Rectangle, state: &mut dyn Focusable) {
            if id.is_some() && id == self.focus.as_ref() {
                state.focus();
            }
            self.seen.push((bounds.width, state.is_focused()));
        }
    }

    #[tokio::test]
    async fn bar_keeps_room_for_both_fields_and_the_focus_at_any_width() {
        let renderer = iced::Renderer::new(iced::Font::DEFAULT, iced::Pixels(16.0), Some("tiny-skia"))
            .await
            .expect("headless renderer");
        let find = Find {
            query: "id".into(),
            ..Find::default()
        };
        let mut tree = Tree::empty();
        let mut lay_out = |width: f32, focus: Option<Id>| {
            let mut view = view(&find, Some(0), 2);
            tree.diff(view.as_widget());
            let limits = layout::Limits::new(Size::ZERO, Size::new(width, 400.0));
            let node = view.as_widget_mut().layout(&mut tree, &renderer, &limits);
            let mut fields = Fields {
                focus,
                ..Fields::default()
            };
            view.as_widget_mut()
                .operate(&mut tree, Layout::new(&node), &renderer, &mut fields);
            (node.size().height, fields.seen)
        };
        let (one_row, _) = lay_out(960.0, Some(Id::new(INPUT)));
        // 540 px is the smallest window with the sidebar open. The buttons and
        // labels are laid out first, so a field with room means that they fit.
        for (width, rows) in [(960.0, 1), (900.0, 1), (899.0, 2), (540.0, 2), (960.0, 1)] {
            let (height, fields) = lay_out(width, None);
            assert_eq!(height > one_row, rows == 2, "{width}: {height}");
            assert_eq!(fields.len(), 2, "{width}");
            assert!(
                fields.iter().all(|(field, _)| *field >= 90.0),
                "{width}: {fields:?}"
            );
            assert!(fields[0].1, "the search field lost its focus at {width}");
        }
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
        let found = matches(sql, "a", false, false);
        assert_eq!(replace_all(sql, &found, "amount"), "select amount, amount from t");
        assert_eq!(replace_all(sql, &found, ""), "select ,  from t");
    }
}
