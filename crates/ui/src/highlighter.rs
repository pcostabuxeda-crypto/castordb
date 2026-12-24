//! SQL syntax highlighting for the query editor, built on the core's
//! dependency-free lexer (no grammar files, no regex engine).

use std::ops::Range;

use castordb_core::sql::{tokenize, LexState, TokenKind};
use iced::advanced::text::highlighter::{self, Format};
use iced::{color, Color, Font, Theme};

/// The find bar's search, so matches stay visible while the editor has no
/// focus (Iced only draws the selection of a focused editor).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Search {
    pub query: String,
    pub case_sensitive: bool,
    pub whole_word: bool,
    /// Line and byte column where In selection starts and ends.
    pub scope: Option<((usize, usize), (usize, usize))>,
    /// Line and byte column where the selected match starts.
    pub current: Option<(usize, usize)>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Mark {
    Token(TokenKind),
    Match,
    Current,
}

/// Incremental highlighter: remembers the lexer state at the start of each
/// line, so editing line N only re-lexes from line N onwards.
pub struct SqlHighlighter {
    /// `line_states[i]` is the state at the start of line `i`.
    line_states: Vec<LexState>,
    current_line: usize,
    search: Search,
}

impl highlighter::Highlighter for SqlHighlighter {
    type Settings = Search;
    type Highlight = Mark;
    type Iterator<'a> = std::vec::IntoIter<(Range<usize>, Mark)>;

    fn new(search: &Self::Settings) -> Self {
        Self {
            line_states: vec![LexState::Normal],
            current_line: 0,
            search: search.clone(),
        }
    }

    fn update(&mut self, search: &Self::Settings) {
        self.search = search.clone();
        self.change_line(0);
    }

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
        let mut tokens: Vec<_> = tokenize(line, &mut state)
            .into_iter()
            .map(|token| (token.range, Mark::Token(token.kind)))
            .collect();
        // Later spans win, so matches are drawn over the token colours.
        let search = &self.search;
        let matches = crate::find::matches(line, &search.query, search.case_sensitive, search.whole_word);
        let at = |column| (self.current_line, column);
        for found in matches {
            if search
                .scope
                .is_some_and(|(start, end)| at(found.start) < start || at(found.end) > end)
            {
                continue;
            }
            let mark = if search.current == Some((self.current_line, found.start)) {
                Mark::Current
            } else {
                Mark::Match
            };
            tokens.push((found, mark));
        }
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
pub fn format(mark: &Mark, theme: &Theme) -> Format<Font> {
    let dark = theme.extended_palette().is_dark;
    let pick = |on_dark: Color, on_light: Color| Some(if dark { on_dark } else { on_light });
    let kind = match mark {
        Mark::Token(kind) => kind,
        Mark::Match => {
            return Format {
                color: pick(color!(0xe5c07b), color!(0x9a6700)),
                font: None,
            }
        }
        Mark::Current => {
            return Format {
                color: pick(color!(0xff8f3f), color!(0xc2410c)),
                font: Some(Font {
                    weight: iced::font::Weight::Bold,
                    ..Font::MONOSPACE
                }),
            }
        }
    };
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
        highlighter
            .highlight_line(line)
            .filter_map(|(_, mark)| match mark {
                Mark::Token(kind) => Some(kind),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn every_colour_is_readable_in_both_themes() {
        use crate::design::{set_appearance, theme, Appearance, BASE};
        for choice in [Appearance::Dark, Appearance::Light] {
            set_appearance(choice);
            let marks = [
                TokenKind::Keyword,
                TokenKind::Type,
                TokenKind::String,
                TokenKind::Number,
                TokenKind::Comment,
                TokenKind::Parameter,
                TokenKind::QuotedIdentifier,
            ]
            .map(Mark::Token);
            for mark in marks.into_iter().chain([Mark::Match, Mark::Current]) {
                let color = format(&mark, &theme()).color.unwrap();
                let ratio = color.relative_contrast(BASE.get());
                assert!(ratio >= 4.5, "{choice:?} {mark:?}: {ratio}");
            }
        }
    }

    #[test]
    fn carries_block_comments_across_lines_and_reacts_to_edits() {
        let mut h = SqlHighlighter::new(&Search::default());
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

    #[test]
    fn marks_matches_and_the_current_one_and_relexes_on_a_new_search() {
        let marks = |h: &mut SqlHighlighter, line: &str| -> Vec<(Range<usize>, Mark)> {
            h.highlight_line(line)
                .filter(|(_, mark)| !matches!(mark, Mark::Token(_)))
                .collect()
        };
        let mut h = SqlHighlighter::new(&Search::default());
        assert!(marks(&mut h, "select id from t").is_empty());
        h.update(&Search {
            query: "ID".into(),
            case_sensitive: false,
            current: Some((1, 7)),
            ..Search::default()
        });
        assert_eq!(h.current_line(), 0);
        assert_eq!(marks(&mut h, "select id from t"), [(7..9, Mark::Match)]);
        assert_eq!(
            marks(&mut h, "select id, id"),
            [(7..9, Mark::Current), (11..13, Mark::Match)]
        );
        // Whole word skips `customer_id`; In selection skips what lies outside it.
        h.update(&Search {
            query: "id".into(),
            whole_word: true,
            scope: Some(((0, 0), (1, 9))),
            ..Search::default()
        });
        assert_eq!(marks(&mut h, "select customer_id, id"), [(20..22, Mark::Match)]);
        assert_eq!(marks(&mut h, "select id, id"), [(7..9, Mark::Match)]);
    }
}
