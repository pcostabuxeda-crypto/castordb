//! Decides what SQL to run from the editor's text, selection and cursor, and
//! keeps the editor's undo history (Iced's text editor has none).

use castordb_core::{params::statement_at, DriverKind};
use iced::widget::text_editor::{Action, Content, Cursor, Edit, LineEnding, Position};

mod lines;
pub use lines::LineAction;

/// Steps kept per tab; each holds a copy of the editor text.
const UNDO_LIMIT: usize = 200;

struct Snapshot {
    text: String,
    cursor: Cursor,
}

impl Snapshot {
    fn of(content: &Content) -> Self {
        Self {
            text: content.text(),
            cursor: content.cursor(),
        }
    }

    fn restore(self, content: &mut Content) {
        *content = Content::with_text(&self.text);
        content.move_to(self.cursor);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Group {
    Typing,
    Spacing,
    Deleting,
}

/// Undo and redo for one editor. A typed word with the spaces after it, or a
/// run of deletions, is one step; a paste, a line break, a format or a cursor
/// move starts a new one.
#[derive(Default)]
pub struct Undo {
    undo: Vec<Snapshot>,
    redo: Vec<Snapshot>,
    group: Option<Group>,
}

impl Undo {
    /// Call before `action` reaches the editor.
    pub fn record(&mut self, content: &Content, action: &Action) {
        let group = match action {
            Action::Edit(Edit::Insert(c)) if c.is_whitespace() => Some(Group::Spacing),
            Action::Edit(Edit::Insert(_)) => Some(Group::Typing),
            Action::Edit(Edit::Backspace | Edit::Delete) => Some(Group::Deleting),
            Action::Edit(_) => None,
            Action::Scroll { .. } => return,
            _ => {
                self.group = None;
                return;
            }
        };
        let continues = match (self.group, group) {
            (Some(Group::Typing), Some(Group::Spacing)) => true,
            (Some(current), Some(next)) => current == next,
            _ => false,
        };
        if !continues {
            self.checkpoint(content);
        }
        self.group = group;
    }

    /// Saves the current text as its own undo step, before a whole-text change.
    pub fn checkpoint(&mut self, content: &Content) {
        if self.undo.len() == UNDO_LIMIT {
            self.undo.remove(0);
        }
        self.undo.push(Snapshot::of(content));
        self.redo.clear();
        self.group = None;
    }

    /// Returns whether anything changed.
    pub fn undo(&mut self, content: &mut Content) -> bool {
        Self::step(&mut self.undo, &mut self.redo, content, &mut self.group)
    }

    pub fn redo(&mut self, content: &mut Content) -> bool {
        Self::step(&mut self.redo, &mut self.undo, content, &mut self.group)
    }

    fn step(
        from: &mut Vec<Snapshot>,
        to: &mut Vec<Snapshot>,
        content: &mut Content,
        group: &mut Option<Group>,
    ) -> bool {
        let Some(snapshot) = from.pop() else {
            return false;
        };
        to.push(Snapshot::of(content));
        snapshot.restore(content);
        *group = None;
        true
    }
}

/// Performs `action`. If it leaves one line of many, the text starts again at
/// the top: Iced would hide the first rows of a wrapped line.
pub fn perform(content: &mut Content, action: Action) {
    let many = content.line_count() > 1;
    content.perform(action);
    if many && content.line_count() == 1 {
        Snapshot::of(content).restore(content);
    }
}

/// What a run command covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunScope {
    /// The selection if there is one, otherwise the statement at the cursor.
    Current,
    /// The whole script.
    All,
}

/// Byte offset of the cursor in `content.text()`.
pub fn cursor_offset(content: &Content) -> usize {
    offset_of(content, content.cursor().position)
}

/// Byte offset of `position` in `content.text()`.
pub fn offset_of(content: &Content, position: Position) -> usize {
    let mut offset = 0;
    let mut lines = content.lines().enumerate().peekable();
    while let Some((index, line)) = lines.next() {
        if index == position.line {
            return offset + floor_char_boundary(&line.text, position.column);
        }
        offset += line.text.len();
        if lines.peek().is_some() {
            offset += ending_len(line.ending);
        }
    }
    offset
}

/// The editor position of byte `offset` in `content.text()`.
pub fn position_at(content: &Content, offset: usize) -> Position {
    let mut start = 0;
    let mut lines = content.lines().enumerate().peekable();
    while let Some((index, line)) = lines.next() {
        let end = start + line.text.len();
        let last = lines.peek().is_none();
        if offset <= end || last {
            return Position {
                line: index,
                column: floor_char_boundary(&line.text, offset.saturating_sub(start)),
            };
        }
        start = end + ending_len(line.ending);
    }
    Position { line: 0, column: 0 }
}

/// The byte range `content` has selected, or an empty one at the cursor.
pub fn selection_range(content: &Content) -> std::ops::Range<usize> {
    let cursor = content.cursor();
    let head = offset_of(content, cursor.position);
    let anchor = cursor.selection.map_or(head, |anchor| offset_of(content, anchor));
    head.min(anchor)..head.max(anchor)
}

/// Selects `range`, with the cursor at its end.
pub fn select(content: &mut Content, range: std::ops::Range<usize>) {
    let position = position_at(content, range.end);
    let anchor = position_at(content, range.start);
    content.move_to(Cursor {
        position,
        selection: (anchor != position).then_some(anchor),
    });
}

// Same rule as `Content::text()` uses to join lines.
fn ending_len(ending: LineEnding) -> usize {
    if ending == LineEnding::None {
        LineEnding::default().as_str().len()
    } else {
        ending.as_str().len()
    }
}

fn floor_char_boundary(text: &str, index: usize) -> usize {
    let mut index = index.min(text.len());
    while !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

/// The SQL to send for `scope`, or `None` if there is nothing to run.
pub fn sql_to_run(
    driver: Option<DriverKind>,
    text: &str,
    selection: Option<String>,
    cursor: usize,
    scope: RunScope,
) -> Option<String> {
    let sql = match scope {
        RunScope::All => text.to_owned(),
        RunScope::Current => match selection.filter(|selected| !selected.trim().is_empty()) {
            Some(selected) => selected,
            None => text[statement_at(driver, text, cursor)?].to_owned(),
        },
    };
    (!sql.trim().is_empty()).then_some(sql)
}

#[cfg(test)]
mod tests {
    use super::*;
    use iced::widget::text_editor::{Action, Motion};

    const SCRIPT: &str = "select 1;\nselect 'two';\n\nselect 3";

    #[test]
    fn current_runs_the_statement_at_the_cursor() {
        let at = |cursor| sql_to_run(None, SCRIPT, None, cursor, RunScope::Current);
        assert_eq!(at(3).as_deref(), Some("select 1"));
        assert_eq!(at(12).as_deref(), Some("select 'two'"));
        assert_eq!(at(SCRIPT.len()).as_deref(), Some("select 3"));
    }

    #[test]
    fn selection_wins_and_all_runs_everything() {
        let selected = Some(String::from("select 'two'"));
        assert_eq!(
            sql_to_run(None, SCRIPT, selected, 0, RunScope::Current).as_deref(),
            Some("select 'two'")
        );
        // A blank selection is ignored.
        assert_eq!(
            sql_to_run(None, SCRIPT, Some("  ".into()), 0, RunScope::Current).as_deref(),
            Some("select 1")
        );
        assert_eq!(
            sql_to_run(None, SCRIPT, None, 0, RunScope::All).as_deref(),
            Some(SCRIPT)
        );
        assert_eq!(
            sql_to_run(None, "  -- only a comment", None, 0, RunScope::Current),
            None
        );
        assert_eq!(sql_to_run(None, "   ", None, 0, RunScope::All), None);
    }

    #[test]
    fn undo_groups_typing_and_restores_whole_text_changes() {
        let mut content = Content::new();
        let mut undo = Undo::default();
        let perform = |content: &mut Content, undo: &mut Undo, action: Action| {
            undo.record(content, &action);
            content.perform(action);
        };
        for c in "select".chars() {
            perform(&mut content, &mut undo, Action::Edit(Edit::Insert(c)));
        }
        perform(&mut content, &mut undo, Action::Edit(Edit::Insert(' ')));
        perform(&mut content, &mut undo, Action::Edit(Edit::Insert('1')));
        assert_eq!(content.text(), "select 1");

        undo.checkpoint(&content);
        content = Content::with_text("SELECT\n  1");

        assert!(undo.undo(&mut content));
        assert_eq!(content.text(), "select 1");
        assert!(undo.undo(&mut content));
        assert_eq!(content.text(), "select ");
        assert!(undo.undo(&mut content));
        assert_eq!(content.text(), "");
        assert!(!undo.undo(&mut content));
        assert!(undo.redo(&mut content) && undo.redo(&mut content) && undo.redo(&mut content));
        assert_eq!(content.text(), "SELECT\n  1");
        assert!(!undo.redo(&mut content));

        // A new edit after undoing drops the redo steps.
        assert!(undo.undo(&mut content));
        perform(&mut content, &mut undo, Action::Edit(Edit::Backspace));
        assert!(!undo.redo(&mut content));
    }

    #[test]
    fn cursor_offset_matches_the_text() {
        let mut content = Content::with_text("select 1;\nselect 'é';");
        assert_eq!(cursor_offset(&content), 0);

        content.perform(Action::Move(Motion::DocumentEnd));
        let text = content.text();
        assert_eq!(cursor_offset(&content), text.len());

        content.perform(Action::Move(Motion::Home));
        assert_eq!(&text[cursor_offset(&content)..], "select 'é';");
    }

    #[test]
    fn positions_and_offsets_round_trip() {
        for script in ["select 1;\nselect 'é';\n\nselect 3", "a\r\nb\r\n"] {
            let mut content = Content::with_text(script);
            let text = content.text();
            // Offsets inside a CRLF ending have no position of their own.
            for offset in (0..=text.len()).filter(|&i| text.is_char_boundary(i) && !text[..i].ends_with('\r'))
            {
                assert_eq!(
                    offset_of(&content, position_at(&content, offset)),
                    offset,
                    "{script:?} @ {offset}"
                );
            }
            let end = text.len();
            select(&mut content, 1..end);
            assert_eq!(selection_range(&content), 1..end);
            // Iced joins selected lines with `\n` whatever their ending.
            assert_eq!(content.selection(), Some(text[1..].replace("\r\n", "\n")));
        }
    }
}
