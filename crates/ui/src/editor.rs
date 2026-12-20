//! Decides what SQL to run from the editor's text, selection and cursor, and
//! keeps the editor's undo history (Iced's text editor has none).

use castordb_core::sql::statement_at;
use iced::widget::text_editor::{Action, Content, Cursor, Edit, LineEnding};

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
    let cursor = content.cursor().position;
    let mut offset = 0;
    let mut lines = content.lines().enumerate().peekable();
    while let Some((index, line)) = lines.next() {
        if index == cursor.line {
            return offset + floor_char_boundary(&line.text, cursor.column);
        }
        offset += line.text.len();
        // Same rule as `Content::text()` uses to join lines.
        if lines.peek().is_some() {
            offset += if line.ending == LineEnding::None {
                LineEnding::default().as_str().len()
            } else {
                line.ending.as_str().len()
            };
        }
    }
    offset
}

fn floor_char_boundary(text: &str, index: usize) -> usize {
    let mut index = index.min(text.len());
    while !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

/// The SQL to send for `scope`, or `None` if there is nothing to run.
pub fn sql_to_run(text: &str, selection: Option<String>, cursor: usize, scope: RunScope) -> Option<String> {
    let sql = match scope {
        RunScope::All => text.to_owned(),
        RunScope::Current => match selection.filter(|selected| !selected.trim().is_empty()) {
            Some(selected) => selected,
            None => text[statement_at(text, cursor)?].to_owned(),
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
        let at = |cursor| sql_to_run(SCRIPT, None, cursor, RunScope::Current);
        assert_eq!(at(3).as_deref(), Some("select 1"));
        assert_eq!(at(12).as_deref(), Some("select 'two'"));
        assert_eq!(at(SCRIPT.len()).as_deref(), Some("select 3"));
    }

    #[test]
    fn selection_wins_and_all_runs_everything() {
        let selected = Some(String::from("select 'two'"));
        assert_eq!(
            sql_to_run(SCRIPT, selected, 0, RunScope::Current).as_deref(),
            Some("select 'two'")
        );
        // A blank selection is ignored.
        assert_eq!(
            sql_to_run(SCRIPT, Some("  ".into()), 0, RunScope::Current).as_deref(),
            Some("select 1")
        );
        assert_eq!(
            sql_to_run(SCRIPT, None, 0, RunScope::All).as_deref(),
            Some(SCRIPT)
        );
        assert_eq!(
            sql_to_run("  -- only a comment", None, 0, RunScope::Current),
            None
        );
        assert_eq!(sql_to_run("   ", None, 0, RunScope::All), None);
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
}
