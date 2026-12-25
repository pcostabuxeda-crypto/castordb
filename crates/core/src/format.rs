//! SQL formatter for the editor.
//!
//! It is a layout pass over the [`crate::sql`] lexer's tokens, not a parser:
//! it only rewrites the whitespace between tokens and the case of keywords.
//! Every other token (strings, numbers, identifiers, quoted identifiers,
//! comments, PostgreSQL dollar quotes) is copied byte for byte, so formatting
//! can never change what a statement means, and it never runs anything.

use crate::sql::{tokenize, LexState, TokenKind};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum KeywordCase {
    #[default]
    Upper,
    Lower,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FormatOptions {
    /// Spaces per indentation level (the editor offers 2 or 4).
    pub indent: usize,
    pub keywords: KeywordCase,
}

impl Default for FormatOptions {
    fn default() -> Self {
        Self {
            indent: 2,
            keywords: KeywordCase::Upper,
        }
    }
}

/// Multi-character operators. The lexer yields one token per symbol, so
/// adjacent symbols are joined when the pair is listed here (`-` + `>` = `->`,
/// then `->` + `>` = `->>`).
const OPERATORS: &[&str] = &[
    "::", "<>", "<=", ">=", "!=", "||", "->", "->>", "#>", "#>>", "@>", "<@", "&&", "~*", "!~", "!~*", "<<",
    ">>", "=>", ":=", "**", "^=",
];

/// Statement keywords that make a parenthesis a nested query.
const QUERIES: &[&str] = &["SELECT", "WITH", "VALUES", "INSERT", "UPDATE", "DELETE"];

/// Formats a script (or a fragment of one). Whitespace-only input is returned
/// unchanged.
pub fn format(sql: &str, options: FormatOptions) -> String {
    if sql.trim().is_empty() {
        return sql.to_owned();
    }
    let tokens = prepare(sql);
    let mut layout = Layout::new(options);
    let mut index = 0;
    while index < tokens.len() {
        index += layout.token(&tokens, index);
    }
    let mut text = layout.out.text;
    text.truncate(text.trim_end().len());
    if sql.ends_with('\n') {
        text.push('\n');
    }
    text
}

#[derive(Debug, Clone)]
struct Token<'a> {
    text: &'a str,
    kind: TokenKind,
    /// ASCII upper case of words, for matching keywords.
    upper: String,
    /// Whitespace separated it from the previous token in the input.
    spaced: bool,
    /// That whitespace held a line break.
    broken: bool,
}

impl Token<'_> {
    fn is(&self, word: &str) -> bool {
        self.kind == TokenKind::Keyword && self.upper == word
    }

    fn is_word(&self) -> bool {
        matches!(
            self.kind,
            TokenKind::Keyword | TokenKind::Type | TokenKind::Identifier | TokenKind::QuotedIdentifier
        )
    }
}

fn prepare(sql: &str) -> Vec<Token<'_>> {
    let raw = tokenize(sql, &mut LexState::default());
    let mut tokens: Vec<Token> = Vec::with_capacity(raw.len());
    let mut end = 0;
    let mut skip_to = 0;
    for token in raw {
        let mut range = token.range.clone();
        if range.start < skip_to {
            continue;
        }
        let gap = &sql[end..range.start];
        let mut kind = token.kind;
        let text = &sql[range.clone()];
        let adjacent = gap.is_empty();
        if text == "[" {
            // `[...]` is a SQLite identifier or a PostgreSQL subscript: keep it whole.
            if let Some(close) = closing_bracket(sql, range.start) {
                range = range.start..close;
                skip_to = close;
                kind = TokenKind::QuotedIdentifier;
            }
        } else if kind == TokenKind::Operator && adjacent {
            if let Some(last) = tokens.last_mut() {
                let joined = &sql[end - last.text.len()..range.end];
                if last.kind == TokenKind::Operator && OPERATORS.contains(&joined) {
                    last.text = joined;
                    end = range.end;
                    continue;
                }
            }
        } else if kind == TokenKind::Parameter && adjacent && text.starts_with(':') {
            // The lexer reads `x::int` as `:` followed by the parameter `:int`.
            if let Some(last) = tokens.last_mut().filter(|last| last.text == ":") {
                last.text = &sql[range.start - 1..range.start + 1];
                range.start += 1;
                kind = TokenKind::Identifier;
            }
        }
        let mut text = &sql[range.clone()];
        if kind == TokenKind::Comment && text.starts_with("--") {
            // A CRLF line comment ends in `\r`: that is line break, not comment.
            text = text.trim_end_matches('\r');
        }
        let upper = if kind == TokenKind::Keyword {
            text.to_ascii_uppercase()
        } else {
            String::new()
        };
        tokens.push(Token {
            text,
            kind,
            upper,
            spaced: !gap.is_empty(),
            broken: gap.contains('\n'),
        });
        end = range.end;
    }
    // `t.key` or `key.id`: a keyword next to a dot is a name.
    for index in 0..tokens.len() {
        let dotted = |other: Option<&Token>| other.is_some_and(|token| token.text == ".");
        if tokens[index].kind == TokenKind::Keyword
            && (dotted(index.checked_sub(1).map(|i| &tokens[i])) || dotted(tokens.get(index + 1)))
        {
            tokens[index].kind = TokenKind::Identifier;
            tokens[index].upper.clear();
        }
    }
    tokens
}

fn closing_bracket(sql: &str, open: usize) -> Option<usize> {
    let mut depth = 0;
    for (offset, c) in sql[open..].char_indices() {
        match c {
            '[' => depth += 1,
            ']' => {
                depth -= 1;
                if depth == 0 {
                    return Some(open + offset + 1);
                }
            }
            '\n' => return None,
            _ => {}
        }
    }
    None
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Clause {
    None,
    /// Content stays on the keyword's line (`LIMIT 10`, `ON CONFLICT (id)`).
    Inline,
    /// One item per line after a comma.
    List,
    /// One condition per line before `AND` / `OR`.
    Conditions,
}

#[derive(Debug)]
enum Frame {
    /// A statement or a parenthesised query or column list.
    Block {
        base: usize,
        /// Level of the closing parenthesis; `None` for a statement.
        close: Option<usize>,
        /// `CREATE TABLE (...)` columns: one per line, no clauses.
        columns: bool,
        clause: Clause,
        /// Inside a `JOIN ... ON` condition.
        join: bool,
        /// After `BETWEEN`, whose `AND` stays on the line.
        between: bool,
        first: Option<String>,
        table: bool,
    },
    /// Function calls, `IN (...)`, tuples: kept on one line.
    Inline,
    Case {
        level: usize,
        inline: bool,
    },
}

impl Frame {
    fn block(base: usize, close: Option<usize>, columns: bool) -> Self {
        Frame::Block {
            base,
            close,
            columns,
            clause: Clause::None,
            join: false,
            between: false,
            first: None,
            table: false,
        }
    }
}

struct Out {
    text: String,
    width: usize,
    level: usize,
    /// At the start of a line, before its indentation.
    fresh: bool,
}

impl Out {
    fn newline(&mut self, level: usize) {
        if !self.fresh {
            self.text.truncate(self.text.trim_end_matches(' ').len());
            self.text.push('\n');
            self.fresh = true;
        }
        self.level = level;
    }

    fn blank_line(&mut self) {
        self.newline(0);
        if !self.text.is_empty() && !self.text.ends_with("\n\n") {
            self.text.push('\n');
        }
    }

    fn write(&mut self, text: &str, space: bool) {
        if self.fresh {
            self.text
                .extend(std::iter::repeat_n(' ', self.level * self.width));
            self.fresh = false;
        } else if space {
            self.text.push(' ');
        }
        self.text.push_str(text);
    }

    /// A comment that followed code on its line stays on that line, even if
    /// the layout already broke it.
    fn attach(&mut self, comment: &str) {
        if self.fresh && self.text.ends_with('\n') {
            self.text.pop();
            self.text.push(' ');
            self.text.push_str(comment);
            self.text.push('\n');
        } else {
            self.write(comment, true);
            if comment.starts_with("--") {
                let level = self.level;
                self.newline(level);
            }
        }
    }
}

struct Previous {
    kind: TokenKind,
    text: String,
    unary: bool,
}

struct Layout {
    options: FormatOptions,
    out: Out,
    frames: Vec<Frame>,
    previous: Option<Previous>,
    /// A statement just ended: the next one starts after a blank line.
    gap: bool,
}

impl Layout {
    fn new(options: FormatOptions) -> Self {
        Self {
            out: Out {
                text: String::new(),
                width: options.indent,
                level: 0,
                fresh: true,
            },
            options,
            frames: vec![Frame::block(0, None, false)],
            previous: None,
            gap: false,
        }
    }

    /// Lays out the token at `index` (with any words it groups with) and
    /// returns how many tokens it consumed.
    fn token(&mut self, tokens: &[Token], index: usize) -> usize {
        let token = &tokens[index];
        if token.kind == TokenKind::Comment {
            self.comment(token, index == 0);
            return 1;
        }
        if self.gap {
            self.out.blank_line();
            self.gap = false;
        }
        match token.text {
            // Alone on its line it ends a PL/SQL block in Oracle.
            "/" if token.broken
                && tokens.get(index + 1).is_none_or(|next| next.broken)
                && self.previous.as_ref().is_some_and(|last| last.text == ";") =>
            {
                self.out.text.truncate(self.out.text.trim_end().len());
                self.out.fresh = false;
                self.out.newline(0);
                self.emit(token, false);
                self.out.newline(0);
                self.gap = true;
                1
            }
            ";" => {
                self.emit(token, false);
                self.frames.truncate(1);
                self.frames[0] = Frame::block(0, None, false);
                self.out.newline(0);
                self.gap = true;
                1
            }
            "(" => {
                self.open(tokens, index);
                1
            }
            ")" => {
                self.close(token);
                1
            }
            "," => {
                self.emit(token, false);
                if let Some(Frame::Block {
                    base,
                    columns,
                    clause,
                    ..
                }) = self.frames.last()
                {
                    if *columns {
                        let base = *base;
                        self.out.newline(base);
                    } else if *clause == Clause::List {
                        let base = *base;
                        self.out.newline(base + 1);
                    }
                }
                1
            }
            _ if token.kind == TokenKind::Keyword => self.keyword(tokens, index),
            _ => {
                self.note_first(token);
                self.emit(token, self.space(token));
                1
            }
        }
    }

    fn comment(&mut self, token: &Token, first: bool) {
        if token.broken || first {
            if self.gap {
                self.out.blank_line();
                self.gap = false;
            }
            let level = self.current_level();
            self.out.newline(level);
            self.out.write(token.text, false);
            self.out.newline(level);
        } else {
            self.out.attach(token.text);
        }
        self.previous = Some(Previous {
            kind: TokenKind::Comment,
            text: String::new(),
            unary: false,
        });
    }

    fn current_level(&self) -> usize {
        if self.out.fresh {
            return self.out.level;
        }
        match self.frames.last() {
            Some(Frame::Block { base, clause, .. }) => base + usize::from(*clause != Clause::None),
            Some(Frame::Case { level, .. }) => *level,
            _ => self.out.level,
        }
    }

    fn open(&mut self, tokens: &[Token], index: usize) {
        let token = &tokens[index];
        let next = tokens[index + 1..]
            .iter()
            .find(|token| token.kind != TokenKind::Comment);
        let query = next
            .is_some_and(|next| next.kind == TokenKind::Keyword && QUERIES.contains(&next.upper.as_str()));
        let columns = !query
            && matches!(
                self.frames.last(),
                Some(Frame::Block { first: Some(first), table: true, clause: Clause::None, columns: false, .. })
                    if first == "CREATE"
            );
        let space = self.space(token);
        self.note_first(token);
        self.emit(token, space);
        if query || columns {
            let level = self.out.level;
            self.frames.push(Frame::block(level + 1, Some(level), columns));
            self.out.newline(level + 1);
            if let Some(Frame::Block { table, .. }) = self.frames.iter_mut().rev().nth(1) {
                // Only the first parenthesis of `CREATE TABLE` lists columns.
                *table = false;
            }
        } else {
            self.frames.push(Frame::Inline);
        }
    }

    fn close(&mut self, token: &Token) {
        let mut close = None;
        while self.frames.len() > 1 {
            match self.frames.pop() {
                Some(Frame::Block { close: level, .. }) => {
                    close = level;
                    break;
                }
                Some(Frame::Inline) => break,
                _ => {}
            }
        }
        if let Some(level) = close {
            self.out.newline(level);
        }
        self.emit(token, false);
    }

    fn keyword(&mut self, tokens: &[Token], index: usize) -> usize {
        let token = &tokens[index];
        let word = token.upper.as_str();
        let next = |offset: usize| {
            tokens
                .get(index + offset)
                .filter(|token| token.kind == TokenKind::Keyword)
        };
        let next_is = |offset: usize, words: &[&str]| {
            next(offset).is_some_and(|token| words.contains(&token.upper.as_str()))
        };

        match self.frames.last_mut() {
            Some(Frame::Case { level, inline }) => {
                let (level, inline) = (*level, *inline);
                match word {
                    "WHEN" | "ELSE" if !inline => self.out.newline(level),
                    "END" => {
                        if !inline {
                            self.out.newline(level.saturating_sub(1));
                        }
                        self.frames.pop();
                        self.emit(token, self.space(token));
                        return 1;
                    }
                    "CASE" => {
                        let space = self.space(token);
                        self.emit(token, space);
                        self.frames.push(Frame::Case {
                            level: self.out.level + 1,
                            inline,
                        });
                        return 1;
                    }
                    _ => {}
                }
                self.emit(token, self.space(token));
                return 1;
            }
            Some(Frame::Inline) => {
                let space = self.space(token);
                self.emit(token, space);
                if word == "CASE" {
                    self.frames.push(Frame::Case {
                        level: 0,
                        inline: true,
                    });
                }
                return 1;
            }
            _ => {}
        }

        let Some(Frame::Block {
            base,
            columns,
            clause,
            join,
            between,
            first,
            table,
            ..
        }) = self.frames.last_mut()
        else {
            return 1;
        };
        let base = *base;
        let starts = first.is_none();
        let statement = first.clone().unwrap_or_default();
        if word == "TABLE" {
            *table = true;
        }
        if *columns {
            self.note_first(token);
            self.emit(token, self.space(token));
            return 1;
        }

        // Clause keywords, with the words that belong to them.
        let heading = |count: usize| (count, Some(Clause::List));
        let (count, kind) = match word {
            "SELECT" => heading(1 + usize::from(next_is(1, &["DISTINCT", "ALL"]))),
            "FROM"
                if !self
                    .previous
                    .as_ref()
                    .is_some_and(|p| p.text.eq_ignore_ascii_case("DISTINCT")) =>
            {
                heading(1)
            }
            "WHERE" | "HAVING" => (1, Some(Clause::Conditions)),
            "GROUP" | "ORDER" if next_is(1, &["BY"]) => heading(2),
            "WINDOW" | "RETURNING" | "VALUES" => heading(1),
            "SET" if matches!(statement.as_str(), "UPDATE" | "INSERT" | "REPLACE") => heading(1),
            "WITH" if starts => heading(1 + usize::from(next_is(1, &["RECURSIVE"]))),
            "INSERT" if starts => {
                // `INSERT OR IGNORE INTO`: only words, never a comment, join the heading.
                let into = (1..=4)
                    .take_while(|&offset| tokens.get(index + offset).is_some_and(Token::is_word))
                    .find(|&offset| next_is(offset, &["INTO"]));
                (into.map_or(1, |offset| offset + 1), Some(Clause::List))
            }
            "REPLACE" if starts && next_is(1, &["INTO"]) => heading(2),
            "UPDATE" if starts => heading(1),
            "DELETE" if starts && next_is(1, &["FROM"]) => heading(2),
            "LIMIT" | "OFFSET" | "FETCH" => (1, Some(Clause::Inline)),
            "ON" if next_is(1, &["CONFLICT"]) => (2, Some(Clause::Inline)),
            _ => (0, None),
        };
        if let Some(kind) = kind {
            *clause = kind;
            *join = false;
            *between = false;
            if starts {
                *first = Some(word.to_owned());
            }
            self.out.newline(base);
            self.heading(&tokens[index..index + count]);
            if kind != Clause::Inline {
                self.out.newline(base + 1);
            }
            return count;
        }

        let joins = [
            "JOIN", "LEFT", "RIGHT", "FULL", "INNER", "CROSS", "NATURAL", "OUTER",
        ];
        if word != "OUTER" && joins.contains(&word) {
            let length = (0..5).take_while(|&offset| next_is(offset, &joins)).count();
            if length > 0 && tokens[index + length - 1].is("JOIN") {
                *join = true;
                *between = false;
                self.out.newline(base + 1);
                self.heading(&tokens[index..index + length]);
                return length;
            }
        }

        match word {
            "UNION" | "INTERSECT" | "EXCEPT" => {
                *clause = Clause::None;
                *join = false;
                let count = 1 + usize::from(next_is(1, &["ALL", "DISTINCT"]));
                self.out.newline(base);
                self.heading(&tokens[index..index + count]);
                self.out.newline(base);
                return count;
            }
            "AND" | "OR" if *between && word == "AND" => *between = false,
            "AND" | "OR" if *join || *clause == Clause::Conditions => {
                let level = base + 1 + usize::from(*join);
                self.out.newline(level);
                self.emit(token, false);
                return 1;
            }
            "BETWEEN" => *between = true,
            _ => {}
        }
        if starts {
            *first = Some(word.to_owned());
        }
        let space = self.space(token);
        self.emit(token, space);
        if word == "CASE" {
            self.frames.push(Frame::Case {
                level: self.out.level + 1,
                inline: false,
            });
        }
        1
    }

    fn heading(&mut self, words: &[Token]) {
        for (position, word) in words.iter().enumerate() {
            self.emit(word, position > 0);
        }
    }

    fn note_first(&mut self, token: &Token) {
        if let Some(Frame::Block {
            first: first @ None, ..
        }) = self.frames.last_mut()
        {
            *first = Some(token.upper.clone());
        }
    }

    /// Whether `token` is separated from the previous one by a space.
    fn space(&self, token: &Token) -> bool {
        let Some(previous) = &self.previous else {
            return false;
        };
        let text = token.text;
        if matches!(text, "," | ";" | ")" | "]" | "." | "::") {
            return false;
        }
        if matches!(previous.text.as_str(), "(" | "[" | "." | "::") {
            return false;
        }
        let after_word = matches!(
            previous.kind,
            TokenKind::Keyword | TokenKind::Type | TokenKind::Identifier | TokenKind::QuotedIdentifier
        );
        // `count(`, `E'\n'`, `X'00'`, `arr[1]`: keep what the author glued.
        if text == "(" && after_word
            || after_word && matches!(token.kind, TokenKind::String | TokenKind::QuotedIdentifier)
            || text.starts_with('[')
        {
            return token.spaced;
        }
        // `- 1` after an operator is a sign, but `- -1` must not become a comment.
        if previous.unary && token.kind != TokenKind::Operator {
            return false;
        }
        true
    }

    fn emit(&mut self, token: &Token, space: bool) {
        let text = match (token.kind, self.options.keywords) {
            (TokenKind::Keyword, KeywordCase::Upper) => token.text.to_ascii_uppercase(),
            (TokenKind::Keyword, KeywordCase::Lower) => token.text.to_ascii_lowercase(),
            _ => token.text.to_owned(),
        };
        let unary = token.kind == TokenKind::Operator
            && matches!(token.text, "-" | "+" | "~")
            && self.previous.as_ref().is_none_or(|previous| {
                previous.kind == TokenKind::Operator
                    || matches!(previous.text.as_str(), "(" | "," | "[")
                    || previous.kind == TokenKind::Keyword
                        && !matches!(
                            previous.text.to_ascii_uppercase().as_str(),
                            "END"
                                | "NULL"
                                | "TRUE"
                                | "FALSE"
                                | "CURRENT_DATE"
                                | "CURRENT_TIME"
                                | "CURRENT_TIMESTAMP"
                        )
            });
        self.out.write(&text, space);
        self.previous = Some(Previous {
            kind: token.kind,
            text,
            unary,
        });
    }
}

#[cfg(test)]
mod tests;
