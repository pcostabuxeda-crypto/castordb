//! SQL editor commands operating on whole lines. Only replace the affected span
//! so the editor keeps its viewport and the rest of the script stays intact.
use super::{Action, Content, Cursor, Edit, LineEnding, Position, Undo};
use iced::keyboard::{key::Named, Key, Modifiers};
use iced::widget::text_editor::{KeyPress, Status};
use std::sync::Arc;

#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineAction {
    Comment,
    MoveUp,
    MoveDown,
    CopyUp,
    CopyDown,
}

impl LineAction {
    pub const COMMANDS: [(Self, &'static str, &'static str); 5] = [
        (Self::Comment, "Toggle line comment", "Ctrl+/"),
        (Self::MoveUp, "Move lines up", "Alt+↑"),
        (Self::MoveDown, "Move lines down", "Alt+↓"),
        (Self::CopyUp, "Duplicate lines up", "Shift+Alt+↑"),
        (Self::CopyDown, "Duplicate lines down", "Shift+Alt+↓"),
    ];

    pub fn shortcut(press: &KeyPress) -> Option<Self> {
        if !matches!(press.status, Status::Focused { .. }) {
            return None;
        }
        let m = press.modifiers;
        // On layouts such as Spanish, '/' itself requires Shift.
        if m.command()
            && !m.alt()
            && (matches!(press.key.as_ref(), Key::Character("/"))
                || matches!(press.modified_key.as_ref(), Key::Character("/")))
        {
            return Some(Self::Comment);
        }
        if m != Modifiers::ALT && m != (Modifiers::ALT | Modifiers::SHIFT) {
            return None;
        }
        match (press.key.as_ref(), m.shift()) {
            (Key::Named(Named::ArrowUp), false) => Some(Self::MoveUp),
            (Key::Named(Named::ArrowDown), false) => Some(Self::MoveDown),
            (Key::Named(Named::ArrowUp), true) => Some(Self::CopyUp),
            (Key::Named(Named::ArrowDown), true) => Some(Self::CopyDown),
            _ => None,
        }
    }

    pub fn apply(self, content: &mut Content, undo: &mut Undo) -> bool {
        let mut cursor = content.cursor();
        let head = cursor.position;
        let anchor = cursor.selection.unwrap_or(head);
        let first = head.line.min(anchor.line);
        let mut last = head.line.max(anchor.line);
        // Ending a selection at the start of the next line excludes that line.
        if first < last && (if head.line == last { head } else { anchor }).column == 0 {
            last -= 1;
        }
        let count = last - first + 1;
        let (start, end) = match self {
            Self::MoveUp if first == 0 => return false,
            Self::MoveDown if last + 1 >= content.line_count() => return false,
            Self::MoveUp => (first - 1, last),
            Self::MoveDown => (first, last + 1),
            _ => (first, last),
        };

        let mut lines = Vec::new();
        let mut endings = Vec::new();
        for index in start..=end {
            let Some(line) = content.line(index) else {
                return false;
            };
            lines.push(line.text.into_owned());
            endings.push(line.ending);
        }
        let end_column = lines[end - start].len();
        let shift = match self {
            Self::Comment => {
                toggle_comments(&mut lines, first, &mut cursor);
                0
            }
            Self::MoveUp => {
                lines.rotate_left(1);
                -1
            }
            Self::MoveDown => {
                lines.rotate_right(1);
                1
            }
            Self::CopyUp | Self::CopyDown => {
                lines.extend_from_within(..);
                endings.extend_from_within(..);
                if self == Self::CopyDown {
                    count as isize
                } else {
                    0
                }
            }
        };
        let mut replacement = String::new();
        for (i, line) in lines.iter().enumerate() {
            if i > 0 {
                let ending = endings[i - 1];
                replacement.push_str(if ending == LineEnding::None {
                    "\n"
                } else {
                    ending.as_str()
                });
            }
            replacement.push_str(line);
        }
        undo.checkpoint(content);
        content.move_to(Cursor {
            position: Position {
                line: end,
                column: end_column,
            },
            selection: Some(Position {
                line: start,
                column: 0,
            }),
        });
        content.perform(Action::Edit(Edit::Paste(Arc::new(replacement))));
        let translate = |pos: &mut Position| {
            pos.line = pos.line.saturating_add_signed(shift);
            if pos.line >= content.line_count() {
                pos.line = content.line_count().saturating_sub(1);
                pos.column = content.line(pos.line).map_or(0, |line| line.text.len());
            }
        };
        translate(&mut cursor.position);
        if let Some(anchor) = &mut cursor.selection {
            translate(anchor);
        }
        content.move_to(cursor);
        true
    }
}

fn toggle_comments(lines: &mut [String], first: usize, cursor: &mut Cursor) {
    let mut nonempty = lines
        .iter()
        .map(|line| line.trim_start())
        .filter(|s| !s.is_empty())
        .peekable();
    let blank = nonempty.peek().is_none();
    // Require whitespace after '--' so MySQL expressions such as '--2' stay intact.
    let remove = !blank
        && nonempty.all(|s| {
            s.strip_prefix("--")
                .is_some_and(|tail| tail.is_empty() || tail.starts_with(char::is_whitespace))
        });
    let selected = cursor.selection.is_some();
    for (i, line) in lines.iter_mut().enumerate() {
        let body = line.trim_start();
        if body.is_empty() && !blank {
            continue;
        }
        let indent = line.len() - body.len();
        let change = if remove {
            let len = if body.starts_with("-- ") { 3 } else { 2 };
            line.replace_range(indent..indent + len, "");
            -(len as isize)
        } else {
            line.insert_str(indent, "-- ");
            3
        };
        for pos in std::iter::once(&mut cursor.position).chain(cursor.selection.iter_mut()) {
            if pos.line == first + i && (pos.column > indent || (!selected && pos.column == indent)) {
                pos.column = pos.column.saturating_add_signed(change).max(indent);
            }
        }
    }
}
