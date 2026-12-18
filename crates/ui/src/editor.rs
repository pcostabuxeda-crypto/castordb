//! Decides what SQL to run from the editor's text, selection and cursor.

use castordb_core::sql::statement_at;
use iced::widget::text_editor::{Content, LineEnding};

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
