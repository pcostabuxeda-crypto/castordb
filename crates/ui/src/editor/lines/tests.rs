use super::LineAction::*;
use super::*;
use iced::keyboard::key::{Code, Physical};

fn pos(line: usize, column: usize) -> Position {
    Position { line, column }
}

fn block(start: Position, end: Position) -> Cursor {
    Cursor {
        position: end,
        selection: Some(start),
    }
}

#[test]
fn comment_preserves_indent_blank_lines_unicode_and_reverse_selection() {
    let source = "  SELECT 'é'\n\n\tFROM orders\nWHERE active";
    let mut text = Content::with_text(source);
    let cursor = block(pos(3, 0), pos(0, 0));
    text.move_to(cursor);
    let mut undo = Undo::default();
    assert!(Comment.apply(&mut text, &mut undo));
    assert_eq!(text.text(), "  -- SELECT 'é'\n\n\t-- FROM orders\nWHERE active");
    assert_eq!(text.cursor(), cursor);
    assert!(Comment.apply(&mut text, &mut undo));
    assert_eq!(text.text(), source);
    assert_eq!(text.cursor(), cursor);
    assert!(undo.undo(&mut text));
    assert!(text.text().contains("-- SELECT"));
    assert!(undo.redo(&mut text));
    assert_eq!(text.text(), source);
}

#[test]
fn comment_handles_blank_lines_mixed_comments_and_mysql_minus() {
    for (before, after) in [
        ("", "-- "),
        ("  ", "  -- "),
        ("--2", "-- --2"),
        ("--", ""),
        ("-- text", "text"),
        ("-- existing\nSELECT 1", "-- -- existing\n-- SELECT 1"),
    ] {
        let mut text = Content::with_text(before);
        let end = super::super::position_at(&text, before.len());
        text.move_to(block(pos(0, 0), end));
        assert!(Comment.apply(&mut text, &mut Undo::default()));
        assert_eq!(text.text(), after);
    }
}

#[test]
fn comment_keeps_caret_on_same_character() {
    let mut text = Content::with_text("é中");
    let mut undo = Undo::default();
    text.move_to(Cursor {
        position: pos(0, 2),
        selection: None,
    });
    Comment.apply(&mut text, &mut undo);
    assert_eq!(text.cursor().position, pos(0, 5));
    Comment.apply(&mut text, &mut undo);
    assert_eq!(text.cursor().position, pos(0, 2));
}

#[test]
fn moves_block_as_one_undo_step_and_excludes_next_line() {
    let mut text = Content::with_text("a\nb\nc\nd");
    let cursor = block(pos(1, 0), pos(3, 0));
    text.move_to(cursor);
    let mut undo = Undo::default();
    assert!(MoveUp.apply(&mut text, &mut undo));
    assert_eq!(text.text(), "b\nc\na\nd");
    assert_eq!(text.cursor(), block(pos(0, 0), pos(2, 0)));
    assert!(!MoveUp.apply(&mut text, &mut undo));
    assert!(undo.undo(&mut text));
    assert_eq!(text.text(), "a\nb\nc\nd");
    assert_eq!(text.cursor(), cursor);
    assert!(!undo.undo(&mut text));
    assert!(MoveDown.apply(&mut text, &mut undo));
    assert_eq!(text.text(), "a\nd\nb\nc");
    assert_eq!(text.cursor(), block(pos(2, 0), pos(3, 1)));
    assert!(!MoveDown.apply(&mut text, &mut undo));
}

#[test]
fn duplicate_follows_the_copy_and_keeps_a_partial_selection() {
    for (action, line) in [(CopyUp, 1), (CopyDown, 3)] {
        let mut text = Content::with_text("a\nbé\ncd\ne\n");
        let original = text.text();
        let cursor = block(pos(2, 1), pos(1, 1));
        text.move_to(cursor);
        let mut undo = Undo::default();
        assert!(action.apply(&mut text, &mut undo));
        assert_eq!(text.text(), "a\nbé\ncd\nbé\ncd\ne\n");
        assert_eq!(text.cursor(), block(pos(line + 1, 1), pos(line, 1)));
        assert!(undo.undo(&mut text));
        assert_eq!(text.text(), original);
        assert_eq!(text.cursor(), cursor);
    }
}

#[test]
fn duplicate_last_line_and_empty_line() {
    for (before, after) in [("one", "one\none"), ("", "\n"), ("a\n", "a\n\n")] {
        let mut text = Content::with_text(before);
        let end = super::super::position_at(&text, before.len());
        text.move_to(Cursor {
            position: end,
            selection: None,
        });
        CopyDown.apply(&mut text, &mut Undo::default());
        assert_eq!(text.text(), after);
        assert_eq!(text.cursor().position, pos(end.line + 1, end.column));
    }
}

#[test]
fn focused_shortcuts_accept_shifted_slash_and_leave_plain_arrows_alone() {
    let mut press = KeyPress {
        key: Key::Character("7".into()),
        modified_key: Key::Character("/".into()),
        physical_key: Physical::Code(Code::Digit7),
        modifiers: Modifiers::COMMAND | Modifiers::SHIFT,
        text: None,
        status: Status::Focused { is_hovered: true },
    };
    assert_eq!(LineAction::shortcut(&press), Some(Comment));
    press.key = Key::Named(Named::ArrowDown);
    press.modified_key = press.key.clone();
    press.modifiers = Modifiers::empty();
    assert_eq!(LineAction::shortcut(&press), None);
    press.modifiers = Modifiers::ALT;
    assert_eq!(LineAction::shortcut(&press), Some(MoveDown));
    press.modifiers |= Modifiers::SHIFT;
    assert_eq!(LineAction::shortcut(&press), Some(CopyDown));
    press.status = Status::Active;
    assert_eq!(LineAction::shortcut(&press), None);
}
