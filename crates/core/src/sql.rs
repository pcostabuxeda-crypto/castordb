//! A small, dependency-free SQL lexer.
//!
//! It is not a parser: it only knows enough (strings, quoted identifiers,
//! comments, PostgreSQL dollar quotes) to colour SQL and to split a script
//! into statements without being fooled by a `;` inside a string or comment.
//! It works line by line, carrying a [`LexState`] across line breaks, which is
//! what an editor highlighter needs.

use crate::{DbError, DriverKind};
use std::ops::Range;

/// Shared boundary for plans and protected queries. Execute only the returned text.
pub(crate) fn single_statement(kind: DriverKind, sql: &str) -> Result<&str, DbError> {
    // Check before trimming comments. SQLite ends a block at the first */
    // while the editor's cross-dialect lexer treats nested blocks as one.
    if kind == DriverKind::Sqlite
        && sql.contains("/*")
        && tokenize(sql, &mut LexState::Normal).iter().any(|token| {
            token.kind == TokenKind::Comment
                && sql[token.range.clone()]
                    .strip_prefix("/*")
                    .is_some_and(|body| body.contains("/*"))
        })
    {
        return Err(DbError::InvalidConfig(
            "Remove nested block comments from SQLite queries.".into(),
        ));
    }
    let ranges = if matches!(kind, DriverKind::Oracle | DriverKind::LibSql) {
        crate::params::statements(kind, sql)
    } else {
        split_statements(sql)
    };
    let [range] = ranges.as_slice() else {
        return Err(DbError::InvalidConfig("Select exactly one SQL statement.".into()));
    };
    let statement = &sql[range.clone()];
    // DuckDB prepares a script by executing all but the last statement.
    // Reject ambiguous boundaries in protected queries and EXPLAIN.
    if kind == DriverKind::DuckDb && statement.contains(';') {
        return Err(DbError::InvalidConfig(
            "Remove embedded semicolons from protected DuckDB queries.".into(),
        ));
    }
    if kind == DriverKind::Sqlite {
        // SQLite can run a batch even through a prepared query. The shared
        // lexer also accepts PostgreSQL dollar quotes.
        // Only allow embedded semicolons when the quoting rules agree.
        if statement.contains(';')
            && (statement.contains(['$', '[', '`', '@', ':']) || statement.contains("/*"))
        {
            return Err(DbError::InvalidConfig(
                "Cannot verify a single SQLite statement with this quoting and embedded semicolons.".into(),
            ));
        }
    }
    Ok(statement)
}

pub(crate) fn read_only_statement(kind: DriverKind, sql: &str) -> Result<&str, DbError> {
    let statement = single_statement(kind, sql)?;
    let first = statement
        .split(|c: char| !c.is_ascii_alphabetic())
        .next()
        .unwrap_or_default();
    match first.to_ascii_uppercase().as_str() {
        // Oracle runs the PL/SQL functions of `WITH FUNCTION`.
        "WITH" if kind == DriverKind::Oracle && crate::params::is_pl_sql(statement) => Err(DbError::ReadOnly),
        "SELECT" | "WITH" | "VALUES" => Ok(statement),
        "SHOW" | "TABLE" if !kind.is_sqlite() => Ok(statement),
        _ => Err(DbError::ReadOnly),
    }
}

/// A warning for editor submissions, independent of driver access control.
/// Look through CTEs and entire scripts, ignoring comments and quoted text.
pub fn destructive_operation(sql: &str) -> Option<&'static str> {
    let mut at_start = true;
    tokenize(sql, &mut LexState::Normal)
        .into_iter()
        .find_map(|token| {
            if token.kind == TokenKind::Comment {
                return None;
            }
            let first = at_start;
            at_start = token.kind == TokenKind::Semicolon;
            if !matches!(token.kind, TokenKind::Keyword | TokenKind::Identifier) {
                return None;
            }
            let word = &sql[token.range.clone()];
            if first && word.eq_ignore_ascii_case("DO") {
                return Some("DO");
            }
            if word.eq_ignore_ascii_case("replace") && sql[token.range.end..].trim_start().starts_with('(') {
                return None;
            }
            [
                "DELETE", "UPDATE", "DROP", "TRUNCATE", "ALTER", "REPLACE", "MERGE", "VACUUM", "REINDEX",
                "GRANT", "REVOKE", "CALL", "EXECUTE",
            ]
            .into_iter()
            .find(|action| word.eq_ignore_ascii_case(action))
        })
}

/// Whether a script may create, change or drop tables, so a list of them is old.
/// shortcut: misses `SELECT ... INTO` and `EXEC sp_rename`, add them if their
/// users have to refresh by hand too often.
pub fn changes_tables(sql: &str) -> bool {
    tokenize(sql, &mut LexState::Normal).into_iter().any(|token| {
        matches!(token.kind, TokenKind::Keyword | TokenKind::Identifier)
            && ["CREATE", "ALTER", "DROP", "RENAME"]
                .iter()
                .any(|word| sql[token.range.clone()].eq_ignore_ascii_case(word))
    })
}

/// Lexer state at a line boundary: what construct is still open.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum LexState {
    #[default]
    Normal,
    /// Inside `/* ... */`; PostgreSQL allows nesting.
    BlockComment { depth: u32 },
    /// Inside `'...'`.
    SingleQuoted,
    /// Inside `"..."`.
    DoubleQuoted,
    /// Inside `$tag$ ... $tag$` (the tag may be empty: `$$`).
    DollarQuoted { tag: String },
    /// Inside Oracle's `q'[ ... ]'`, which ends at `close` and a quote.
    Delimited { close: char },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenKind {
    Keyword,
    /// Built-in type names (`integer`, `text`, `varchar`...).
    Type,
    Identifier,
    QuotedIdentifier,
    String,
    Number,
    Comment,
    /// Bind parameters: `$1`, `?`, `:name`, `@name`.
    Parameter,
    Operator,
    /// `(`, `)`, `,`, `.`
    Punctuation,
    /// The `;` that ends a statement.
    Semicolon,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Token {
    /// Byte range in the lexed text.
    pub range: Range<usize>,
    pub kind: TokenKind,
}

/// Sorted (ASCII upper case) so that lookups can use a binary search.
pub const KEYWORDS: &[&str] = &[
    "ADD",
    "ALL",
    "ALTER",
    "ANALYZE",
    "AND",
    "ANY",
    "AS",
    "ASC",
    "ATTACH",
    "AUTOINCREMENT",
    "BEGIN",
    "BETWEEN",
    "BY",
    "CASCADE",
    "CASE",
    "CAST",
    "CHECK",
    "COLLATE",
    "COLUMN",
    "COMMIT",
    "CONFLICT",
    "CONSTRAINT",
    "CREATE",
    "CROSS",
    "CURRENT_DATE",
    "CURRENT_TIME",
    "CURRENT_TIMESTAMP",
    "DATABASE",
    "DEFAULT",
    "DEFERRABLE",
    "DELETE",
    "DESC",
    "DETACH",
    "DISTINCT",
    "DO",
    "DROP",
    "ELSE",
    "END",
    "ESCAPE",
    "EXCEPT",
    "EXISTS",
    "EXPLAIN",
    "EXTENSION",
    "FALSE",
    "FETCH",
    "FILTER",
    "FIRST",
    "FOR",
    "FOREIGN",
    "FROM",
    "FULL",
    "FUNCTION",
    "GLOB",
    "GRANT",
    "GROUP",
    "HAVING",
    "IF",
    "IGNORE",
    "ILIKE",
    "IN",
    "INDEX",
    "INNER",
    "INSERT",
    "INTERSECT",
    "INTO",
    "IS",
    "ISNULL",
    "JOIN",
    "KEY",
    "LANGUAGE",
    "LAST",
    "LATERAL",
    "LEFT",
    "LIKE",
    "LIMIT",
    "MATERIALIZED",
    "NATURAL",
    "NEXT",
    "NOT",
    "NOTHING",
    "NOTNULL",
    "NULL",
    "NULLS",
    "OF",
    "OFFSET",
    "ON",
    "ONLY",
    "OR",
    "ORDER",
    "OUTER",
    "OVER",
    "PARTITION",
    "PRAGMA",
    "PRIMARY",
    "PROCEDURE",
    "RECURSIVE",
    "REFERENCES",
    "REINDEX",
    "RENAME",
    "REPLACE",
    "RESTRICT",
    "RETURNING",
    "RETURNS",
    "REVOKE",
    "RIGHT",
    "ROLLBACK",
    "ROW",
    "ROWS",
    "SAVEPOINT",
    "SCHEMA",
    "SELECT",
    "SEQUENCE",
    "SET",
    "SHOW",
    "TABLE",
    "TEMP",
    "TEMPORARY",
    "THEN",
    "TO",
    "TRANSACTION",
    "TRIGGER",
    "TRUE",
    "TRUNCATE",
    "TYPE",
    "UNION",
    "UNIQUE",
    "UPDATE",
    "USING",
    "VACUUM",
    "VALUES",
    "VIEW",
    "WHEN",
    "WHERE",
    "WINDOW",
    "WITH",
    "WITHOUT",
];

pub const TYPES: &[&str] = &[
    "BIGINT",
    "BIGSERIAL",
    "BIT",
    "BLOB",
    "BOOL",
    "BOOLEAN",
    "BYTEA",
    "CHAR",
    "CHARACTER",
    "CIDR",
    "DATE",
    "DECIMAL",
    "DOUBLE",
    "FLOAT",
    "FLOAT4",
    "FLOAT8",
    "INET",
    "INT",
    "INT2",
    "INT4",
    "INT8",
    "INTEGER",
    "INTERVAL",
    "JSON",
    "JSONB",
    "MONEY",
    "NUMERIC",
    "PRECISION",
    "REAL",
    "SERIAL",
    "SMALLINT",
    "SMALLSERIAL",
    "TEXT",
    "TIME",
    "TIMESTAMP",
    "TIMESTAMPTZ",
    "TIMETZ",
    "UUID",
    "VARCHAR",
    "VARYING",
    "XML",
    "ZONE",
];

fn contains_ignore_case(list: &[&str], word: &str) -> bool {
    list.binary_search_by(|candidate| {
        let candidate = candidate.bytes();
        let word = word.bytes().map(|b| b.to_ascii_uppercase());
        candidate.cmp(word)
    })
    .is_ok()
}

fn classify_word(word: &str) -> TokenKind {
    if contains_ignore_case(KEYWORDS, word) {
        TokenKind::Keyword
    } else if contains_ignore_case(TYPES, word) {
        TokenKind::Type
    } else {
        TokenKind::Identifier
    }
}

pub(crate) fn is_word_start(c: char) -> bool {
    c.is_alphabetic() || c == '_'
}

pub(crate) fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '$'
}

/// Lexes `text` starting in `state`; on return `state` holds the state at the
/// end of `text`, ready for the next line.
pub fn tokenize(text: &str, state: &mut LexState) -> Vec<Token> {
    let mut tokens = Vec::new();
    let mut pos = 0;
    let len = text.len();

    while pos < len {
        let rest = &text[pos..];
        let start = pos;

        // Continue (or start) a construct that can span lines.
        let (kind, end) = match state {
            LexState::BlockComment { depth } => {
                let end = scan_block_comment(text, pos, depth);
                if *depth == 0 {
                    *state = LexState::Normal;
                }
                (TokenKind::Comment, end)
            }
            LexState::SingleQuoted => {
                let (end, closed) = scan_quoted(text, pos, '\'');
                if closed {
                    *state = LexState::Normal;
                }
                (TokenKind::String, end)
            }
            LexState::DoubleQuoted => {
                let (end, closed) = scan_quoted(text, pos, '"');
                if closed {
                    *state = LexState::Normal;
                }
                (TokenKind::QuotedIdentifier, end)
            }
            LexState::DollarQuoted { tag } => {
                let delimiter = format!("${tag}$");
                match rest.find(&delimiter) {
                    Some(found) => {
                        *state = LexState::Normal;
                        (TokenKind::String, pos + found + delimiter.len())
                    }
                    None => (TokenKind::String, len),
                }
            }
            LexState::Delimited { close } => match rest.find(&format!("{close}'")) {
                Some(found) => {
                    let end = pos + found + close.len_utf8() + 1;
                    *state = LexState::Normal;
                    (TokenKind::String, end)
                }
                None => (TokenKind::String, len),
            },
            LexState::Normal => {
                let Some(c) = rest.chars().next() else { break };
                if c.is_whitespace() {
                    pos += c.len_utf8();
                    continue;
                }
                if rest.starts_with("--") {
                    let end = rest.find('\n').map_or(len, |i| pos + i);
                    (TokenKind::Comment, end)
                } else if rest.starts_with("/*") {
                    let mut depth = 1;
                    let end = scan_block_comment(text, pos + 2, &mut depth);
                    if depth > 0 {
                        *state = LexState::BlockComment { depth };
                    }
                    (TokenKind::Comment, end)
                } else if c == '\'' {
                    let (end, closed) = scan_quoted(text, pos + 1, '\'');
                    if !closed {
                        *state = LexState::SingleQuoted;
                    }
                    (TokenKind::String, end)
                } else if c == '"' {
                    let (end, closed) = scan_quoted(text, pos + 1, '"');
                    if !closed {
                        *state = LexState::DoubleQuoted;
                    }
                    (TokenKind::QuotedIdentifier, end)
                } else if c == '`' {
                    // SQLite (and MySQL) also quote identifiers with backticks.
                    (TokenKind::QuotedIdentifier, scan_quoted(text, pos + 1, '`').0)
                } else if c == '$' {
                    lex_dollar(text, pos, state)
                } else if c.is_ascii_digit() || (c == '.' && next_is_digit(rest)) {
                    (TokenKind::Number, scan_number(text, pos))
                } else if let Some((body, close)) = delimited_open(rest) {
                    // No other engine accepts a quote right after the word `q`.
                    match rest[body..].find(&format!("{close}'")) {
                        Some(found) => (TokenKind::String, pos + body + found + close.len_utf8() + 1),
                        None => {
                            *state = LexState::Delimited { close };
                            (TokenKind::String, len)
                        }
                    }
                } else if is_word_start(c) {
                    let end = scan_while(text, pos, is_word_char);
                    (classify_word(&text[pos..end]), end)
                } else if c == '?' {
                    (TokenKind::Parameter, pos + 1)
                } else if (c == ':' || c == '@') && rest[1..].starts_with(is_word_start) {
                    (TokenKind::Parameter, scan_while(text, pos + 1, is_word_char))
                } else if c == ';' {
                    (TokenKind::Semicolon, pos + 1)
                } else if matches!(c, '(' | ')' | ',' | '.' | '[' | ']') {
                    (TokenKind::Punctuation, pos + 1)
                } else {
                    (TokenKind::Operator, pos + c.len_utf8())
                }
            }
        };

        // Every branch consumes at least one byte, so the loop always advances.
        let end = end.max(start + 1).min(len);
        tokens.push(Token {
            range: start..end,
            kind,
        });
        pos = end;
    }
    tokens
}

fn next_is_digit(rest: &str) -> bool {
    rest[1..].starts_with(|c: char| c.is_ascii_digit())
}

fn scan_while(text: &str, from: usize, keep: impl Fn(char) -> bool) -> usize {
    text[from..]
        .char_indices()
        .find(|&(_, c)| !keep(c))
        .map_or(text.len(), |(i, _)| from + i)
}

fn scan_number(text: &str, from: usize) -> usize {
    let mut end = scan_while(text, from, |c| c.is_ascii_digit() || c == '.' || c == '_');
    // Exponent: 1e10, 2.5E-3
    let rest = &text[end..];
    if rest.starts_with(['e', 'E']) {
        let after = &rest[1..];
        let sign = usize::from(after.starts_with(['+', '-']));
        if after[sign..].starts_with(|c: char| c.is_ascii_digit()) {
            end = scan_while(text, end + 1 + sign, |c| c.is_ascii_digit());
        }
    }
    end
}

/// Scans a quoted run that started before `from`; a doubled quote is an
/// escaped quote. Returns the end offset and whether the quote was closed.
fn scan_quoted(text: &str, from: usize, quote: char) -> (usize, bool) {
    let mut chars = text[from..].char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        if c == quote {
            if chars.peek().is_some_and(|&(_, next)| next == quote) {
                chars.next();
                continue;
            }
            return (from + i + 1, true);
        }
    }
    (text.len(), false)
}

/// The start of Oracle's `q'[...]'` or `nq'[...]'`: its length and what closes it.
fn delimited_open(rest: &str) -> Option<(usize, char)> {
    let quoted = rest.strip_prefix(['n', 'N']).unwrap_or(rest);
    let body = quoted.strip_prefix(['q', 'Q'])?.strip_prefix('\'')?;
    let open = body.chars().next().filter(|c| !c.is_whitespace())?;
    Some((rest.len() - body.len() + open.len_utf8(), closing(open)))
}

/// The character that ends a `q'[...]'` string opened with `open`.
pub(crate) fn closing(open: char) -> char {
    match open {
        '[' => ']',
        '(' => ')',
        '{' => '}',
        '<' => '>',
        other => other,
    }
}

/// Scans block-comment text from `from`, updating the nesting `depth`.
fn scan_block_comment(text: &str, from: usize, depth: &mut u32) -> usize {
    let bytes = text.as_bytes();
    let mut i = from;
    while i < bytes.len() {
        if bytes[i..].starts_with(b"*/") {
            *depth -= 1;
            i += 2;
            if *depth == 0 {
                return i;
            }
        } else if bytes[i..].starts_with(b"/*") {
            *depth += 1;
            i += 2;
        } else {
            i += 1;
        }
    }
    text.len()
}

/// `$1` parameter, or a `$tag$` dollar-quoted string.
fn lex_dollar(text: &str, pos: usize, state: &mut LexState) -> (TokenKind, usize) {
    let rest = &text[pos + 1..];
    if rest.starts_with(|c: char| c.is_ascii_digit()) {
        return (
            TokenKind::Parameter,
            scan_while(text, pos + 1, |c| c.is_ascii_digit()),
        );
    }
    let tag_end = scan_while(text, pos + 1, |c| c.is_alphanumeric() || c == '_');
    if text[tag_end..].starts_with('$') {
        let tag = text[pos + 1..tag_end].to_owned();
        let body = tag_end + 1;
        let delimiter = format!("${tag}$");
        return match text[body..].find(&delimiter) {
            Some(found) => (TokenKind::String, body + found + delimiter.len()),
            None => {
                *state = LexState::DollarQuoted { tag };
                (TokenKind::String, text.len())
            }
        };
    }
    (TokenKind::Operator, pos + 1)
}

/// Splits a script into statements. Each range covers one statement without
/// its `;` and without surrounding whitespace; empty and comment-only pieces
/// are skipped.
pub fn split_statements(sql: &str) -> Vec<Range<usize>> {
    pieces(sql)
        .into_iter()
        .filter_map(|piece| piece.content)
        .collect()
}

/// The statement around byte `offset` (e.g. the editor cursor). A cursor in
/// the blank space after a statement belongs to that statement.
pub fn statement_at(sql: &str, offset: usize) -> Option<Range<usize>> {
    let pieces = pieces(sql);
    let index = pieces
        .iter()
        .position(|piece| offset <= piece.end)
        .unwrap_or(pieces.len().saturating_sub(1));
    // Walk back to the nearest piece with content (cursor after the last `;`).
    pieces[..=index.min(pieces.len().saturating_sub(1))]
        .iter()
        .rev()
        .find_map(|piece| piece.content.clone())
        .or_else(|| pieces.iter().find_map(|piece| piece.content.clone()))
}

struct Piece {
    /// Up to and including the terminating `;` (or the end of the text).
    end: usize,
    /// Trimmed range of the statement's tokens, if it has any real token.
    content: Option<Range<usize>>,
}

fn pieces(sql: &str) -> Vec<Piece> {
    let mut state = LexState::Normal;
    let mut pieces = Vec::new();
    let mut first: Option<usize> = None;
    let mut last = 0;
    for token in tokenize(sql, &mut state) {
        match token.kind {
            TokenKind::Semicolon => {
                pieces.push(Piece {
                    end: token.range.end,
                    content: first.map(|start| start..last),
                });
                first = None;
            }
            TokenKind::Comment => {}
            _ => {
                first.get_or_insert(token.range.start);
                last = token.range.end;
            }
        }
    }
    pieces.push(Piece {
        end: sql.len(),
        content: first.map(|start| start..last),
    });
    pieces
}

#[cfg(test)]
mod tests {
    #[test]
    fn warnings_scan_scripts_and_ctes_but_ignore_quoted_text() {
        use super::destructive_operation as warning;
        assert_eq!(
            warning(
                "SELECT 'delete', $$DROP$$, \"alter\", replace('update', 'a', 'b') /* MERGE */ -- truncate"
            ),
            None
        );
        assert_eq!(warning("SELECT 1; /* ok */ DrOp TABLE test"), Some("DROP"));
        assert_eq!(
            warning("WITH old AS (DELETE FROM test RETURNING *) SELECT * FROM old"),
            Some("DELETE")
        );
        assert_eq!(warning("UPDATE test SET price=1"), Some("UPDATE"));
        assert_eq!(warning("DO $$ BEGIN DELETE FROM test; END $$;"), Some("DO"));
        assert_eq!(warning("INSERT INTO t VALUES (1) ON CONFLICT DO NOTHING"), None);
        assert_eq!(warning("INSERT OR REPLACE INTO test VALUES(1)"), Some("REPLACE"));
    }

    #[test]
    fn scripts_that_change_tables_are_told_apart() {
        assert!(changes_tables("SELECT 1; -- new\ncreate table t (id int)"));
        assert!(changes_tables("BEGIN; ALTER TABLE t ADD b int; COMMIT"));
        assert!(!changes_tables("SELECT 'drop', \"create\" FROM t /* ALTER */"));
        assert!(!changes_tables("INSERT INTO t VALUES (1)"));
    }

    use super::*;

    fn is_sorted(list: &[&str]) -> bool {
        list.windows(2).all(|pair| pair[0] < pair[1])
    }

    fn kinds(text: &str) -> Vec<(&str, TokenKind)> {
        let mut state = LexState::Normal;
        tokenize(text, &mut state)
            .into_iter()
            .map(|token| (&text[token.range], token.kind))
            .collect()
    }

    #[test]
    fn keyword_lists_are_sorted_for_binary_search() {
        assert!(is_sorted(KEYWORDS));
        assert!(is_sorted(TYPES));
    }

    #[test]
    fn classifies_common_tokens() {
        use TokenKind::*;
        assert_eq!(
            kinds("select id, \"Name\" from t where x >= 1.5e3 and y = 'it''s' -- done"),
            [
                ("select", Keyword),
                ("id", Identifier),
                (",", Punctuation),
                ("\"Name\"", QuotedIdentifier),
                ("from", Keyword),
                ("t", Identifier),
                ("where", Keyword),
                ("x", Identifier),
                (">", Operator),
                ("=", Operator),
                ("1.5e3", Number),
                ("and", Keyword),
                ("y", Identifier),
                ("=", Operator),
                ("'it''s'", String),
                ("-- done", Comment),
            ]
        );
        assert_eq!(
            kinds("select `order id` from t"),
            [
                ("select", Keyword),
                ("`order id`", QuotedIdentifier),
                ("from", Keyword),
                ("t", Identifier),
            ]
        );
        assert_eq!(
            kinds("CAST(x AS varchar) $1 ? :name"),
            [
                ("CAST", Keyword),
                ("(", Punctuation),
                ("x", Identifier),
                ("AS", Keyword),
                ("varchar", Type),
                (")", Punctuation),
                ("$1", Parameter),
                ("?", Parameter),
                (":name", Parameter),
            ]
        );
    }

    #[test]
    fn state_carries_across_lines() {
        let mut state = LexState::Normal;
        let first = tokenize("select 'multi", &mut state);
        assert_eq!(first.last().map(|t| t.kind), Some(TokenKind::String));
        assert_eq!(state, LexState::SingleQuoted);

        let second = tokenize("line' from t /* open", &mut state);
        assert_eq!(second[0].kind, TokenKind::String);
        assert_eq!(second[0].range, 0..5);
        assert_eq!(state, LexState::BlockComment { depth: 1 });

        let third = tokenize("still comment */ select", &mut state);
        assert_eq!(third[0].kind, TokenKind::Comment);
        assert_eq!(third[1].kind, TokenKind::Keyword);
        assert_eq!(state, LexState::Normal);
    }

    #[test]
    fn oracle_quotes_choose_their_end() {
        let mut state = LexState::Normal;
        let sql = "select q'[it's; --]', nQ'!a'b!', q";
        let tokens: Vec<_> = tokenize(sql, &mut state)
            .into_iter()
            .map(|token| &sql[token.range])
            .collect();
        assert_eq!(tokens, ["select", "q'[it's; --]'", ",", "nQ'!a'b!'", ",", "q"]);
        tokenize("select q'<it's", &mut state);
        assert_eq!(state, LexState::Delimited { close: '>' });
        assert_eq!(tokenize("on>', 1", &mut state)[0].range, 0..4);
        assert_eq!(state, LexState::Normal);
    }

    #[test]
    fn dollar_quotes_and_nested_comments() {
        let mut state = LexState::Normal;
        let tokens = tokenize("select $fn$ a; b $fn$, /* a /* b */ c */ 1", &mut state);
        let kinds: Vec<_> = tokens.iter().map(|t| t.kind).collect();
        assert_eq!(
            kinds,
            [
                TokenKind::Keyword,
                TokenKind::String,
                TokenKind::Punctuation,
                TokenKind::Comment,
                TokenKind::Number,
            ]
        );
        assert_eq!(state, LexState::Normal);

        tokenize("do $$ begin", &mut state);
        assert_eq!(state, LexState::DollarQuoted { tag: String::new() });
        tokenize("end $$;", &mut state);
        assert_eq!(state, LexState::Normal);
    }

    #[test]
    fn non_ascii_text_is_handled() {
        let text = "select 'cafè ☕', naïve from taula";
        let kinds = kinds(text);
        assert_eq!(kinds[1], ("'cafè ☕'", TokenKind::String));
        assert_eq!(kinds[3], ("naïve", TokenKind::Identifier));
    }

    #[test]
    fn splits_statements_ignoring_semicolons_in_strings_and_comments() {
        let sql = "select ';' as a; -- not ; here\n\n/* ; */ select 2;;\n  update t set x = $$;$$  ";
        let statements: Vec<_> = split_statements(sql).into_iter().map(|r| &sql[r]).collect();
        assert_eq!(
            statements,
            ["select ';' as a", "select 2", "update t set x = $$;$$"]
        );
    }

    #[test]
    fn finds_the_statement_under_the_cursor() {
        let sql = "select 1;\nselect 2;\n\n-- trailing comment\n";
        let at = |offset: usize| statement_at(sql, offset).map(|r| &sql[r]);
        assert_eq!(at(0), Some("select 1"));
        assert_eq!(at(8), Some("select 1")); // just before `;`
        assert_eq!(at(9), Some("select 1")); // right after `;`
        assert_eq!(at(10), Some("select 2"));
        // In the blank lines/comment after the last statement: the last statement.
        assert_eq!(at(sql.len()), Some("select 2"));
        assert_eq!(statement_at("  -- nothing  ", 3), None);
        assert_eq!(statement_at("", 0), None);
    }
}
