//! SQL syntax highlighting for the query editor, built on the core's
//! dependency-free lexer (no grammar files, no regex engine).

use std::ops::Range;

use castordb_core::sql::{tokenize, LexState, TokenKind};
use iced::advanced::text::highlighter::{self, Format};
use iced::{color, Color, Font, Theme};

/// Incremental highlighter: remembers the lexer state at the start of each
/// line, so editing line N only re-lexes from line N onwards.
pub struct SqlHighlighter {
    /// `line_states[i]` is the state at the start of line `i`.
    line_states: Vec<LexState>,
    current_line: usize,
}

impl highlighter::Highlighter for SqlHighlighter {
    type Settings = ();
    type Highlight = TokenKind;
    type Iterator<'a> = std::vec::IntoIter<(Range<usize>, TokenKind)>;

    fn new(_settings: &Self::Settings) -> Self {
        Self {
            line_states: vec![LexState::Normal],
            current_line: 0,
        }
    }

    fn update(&mut self, _new_settings: &Self::Settings) {}

    fn change_line(&mut self, line: usize) {
        let line = line.min(self.line_states.len().saturating_sub(1));
        self.line_states.truncate(line + 1);
        self.current_line = line;
    }

    fn highlight_line(&mut self, line: &str) -> Self::Iterator<'_> {
        let mut state = self
            .line_states
            .get(self.current_line)
            .cloned()
            .unwrap_or_default();
        let tokens: Vec<_> = tokenize(line, &mut state)
            .into_iter()
            .map(|token| (token.range, token.kind))
            .collect();
        self.line_states.truncate(self.current_line + 1);
        self.line_states.push(state);
        self.current_line += 1;
        tokens.into_iter()
    }

    fn current_line(&self) -> usize {
        self.current_line
    }
}

/// Colours for each token kind, tuned for both light and dark themes.
pub fn format(kind: &TokenKind, theme: &Theme) -> Format<Font> {
    let dark = theme.extended_palette().is_dark;
    let pick = |on_dark: Color, on_light: Color| Some(if dark { on_dark } else { on_light });
    let color = match kind {
        TokenKind::Keyword => pick(color!(0x569cd6), color!(0x0000ff)),
        TokenKind::Type => pick(color!(0x4ec9b0), color!(0x267f99)),
        TokenKind::String => pick(color!(0xce9178), color!(0xa31515)),
        TokenKind::Number => pick(color!(0xb5cea8), color!(0x098658)),
        TokenKind::Comment => pick(color!(0x6a9955), color!(0x008000)),
        TokenKind::Parameter => pick(color!(0xc586c0), color!(0xaf00db)),
        TokenKind::QuotedIdentifier => pick(color!(0x9cdcfe), color!(0x001080)),
        TokenKind::Identifier | TokenKind::Operator | TokenKind::Punctuation | TokenKind::Semicolon => None,
    };
    Format { color, font: None }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iced::advanced::text::highlighter::Highlighter as _;

    fn kinds(highlighter: &mut SqlHighlighter, line: &str) -> Vec<TokenKind> {
        highlighter.highlight_line(line).map(|(_, kind)| kind).collect()
    }

    #[test]
    fn carries_block_comments_across_lines_and_reacts_to_edits() {
        let mut h = SqlHighlighter::new(&());
        assert_eq!(
            kinds(&mut h, "select 1 /* open"),
            [TokenKind::Keyword, TokenKind::Number, TokenKind::Comment]
        );
        assert_eq!(
            kinds(&mut h, "still inside */ from"),
            [TokenKind::Comment, TokenKind::Keyword]
        );
        assert_eq!(h.current_line(), 2);

        // The user closes the comment on line 0: line 1 must be re-lexed as code.
        h.change_line(0);
        assert_eq!(
            kinds(&mut h, "select 1 /* closed */"),
            [TokenKind::Keyword, TokenKind::Number, TokenKind::Comment]
        );
        assert_eq!(kinds(&mut h, "still inside */ from")[0], TokenKind::Identifier);
    }
}
