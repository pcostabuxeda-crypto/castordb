//! Named query parameters (`:name`), filled in before the SQL is sent.
//!
//! The editor runs scripts with the text protocol, which has no bind step, so
//! each value becomes a literal quoted for its engine. That is only safe if a
//! `:name` inside a string or comment is left alone, hence a scanner that
//! follows each engine's own quoting rules instead of the shared lexer.

use std::collections::BTreeMap;
use std::ops::Range;

use crate::sql::{is_word_char, is_word_start};
use crate::DriverKind;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Param {
    Text(String),
    /// Digits as typed, so decimals keep their precision. Checked by [`is_number`].
    Number(String),
    Null,
}

/// The parameters of `sql`, without the colon, in order of appearance.
pub fn names(kind: DriverKind, sql: &str) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for range in placeholders(kind, sql) {
        let name = &sql[range.start + 1..range.end];
        if !names.iter().any(|known| known == name) {
            names.push(name.to_owned());
        }
    }
    names
}

/// `sql` with a literal in place of each parameter.
pub fn bind(kind: DriverKind, sql: &str, params: &BTreeMap<String, Param>) -> Result<String, String> {
    let mut bound = String::with_capacity(sql.len());
    let mut copied = 0;
    for range in placeholders(kind, sql) {
        let name = &sql[range.start + 1..range.end];
        let literal = match params.get(name) {
            None => return Err(format!("Enter a value for :{name}")),
            Some(Param::Null) => "NULL".into(),
            Some(Param::Number(number)) if is_number(number) => number.trim().to_owned(),
            Some(Param::Number(_)) => return Err(format!(":{name} is not a number")),
            Some(Param::Text(text)) => crate::browse::literal(kind, text)
                .map_err(|_| format!(":{name} cannot contain a NUL character"))?,
        };
        bound.push_str(&sql[copied..range.start]);
        // The spaces keep `-:n` with -1 from starting a comment.
        bound.push(' ');
        bound.push_str(&literal);
        bound.push(' ');
        copied = range.end;
    }
    bound.push_str(&sql[copied..]);
    Ok(bound)
}

/// A plain decimal number, optionally signed or with an exponent.
pub fn is_number(text: &str) -> bool {
    let text = text.trim();
    text.bytes()
        .all(|b| b.is_ascii_digit() || matches!(b, b'.' | b'+' | b'-' | b'e' | b'E'))
        && text.parse::<f64>().is_ok_and(f64::is_finite)
}

fn placeholders(kind: DriverKind, sql: &str) -> Vec<Range<usize>> {
    scan(kind, sql).0
}

/// Ranges of the statements in a script, split with the quoting of its engine.
pub(crate) fn statements(kind: DriverKind, sql: &str) -> Vec<Range<usize>> {
    let ends = scan(kind, sql).1;
    let mut start = 0;
    let mut found = Vec::new();
    for end in ends.into_iter().chain([sql.len()]) {
        let piece = sql[start..end].trim();
        // Leaves out the pieces that are empty or only a comment.
        if !crate::sql::split_statements(piece).is_empty() {
            let from = start + (sql[start..end].len() - sql[start..end].trim_start().len());
            found.push(from..from + piece.len());
        }
        start = end + 1;
    }
    found
}

/// Byte ranges of `:name` and offsets of `;`, outside strings, comments and quoted names.
fn scan(kind: DriverKind, sql: &str) -> (Vec<Range<usize>>, Vec<usize>) {
    use DriverKind::{ClickHouse, DuckDb, MySql, Postgres, SqlServer, Sqlite};
    let postgres_like = matches!(kind, Postgres | DuckDb);
    let mut found = Vec::new();
    let mut ends = Vec::new();
    let mut pos = 0;
    while let Some(c) = sql[pos..].chars().next() {
        let rest = &sql[pos..];
        let before = sql[..pos].chars().next_back().unwrap_or(' ');
        let len = match c {
            '\'' => quoted(
                rest,
                '\'',
                matches!(kind, MySql | ClickHouse) || (postgres_like && escape_prefix(&sql[..pos])),
            ),
            '"' => quoted(rest, '"', matches!(kind, MySql | ClickHouse)),
            '`' if matches!(kind, MySql | Sqlite | ClickHouse) => quoted(rest, '`', kind == ClickHouse),
            '[' if kind == SqlServer => quoted(rest, ']', false),
            '[' if kind == Sqlite => rest.find(']').map_or(rest.len(), |end| end + 1),
            // MySQL reads `5--1` as a subtraction.
            '-' if rest.starts_with("--")
                && (kind != MySql || !rest[2..].starts_with(|c: char| c > ' ' && !c.is_control())) =>
            {
                line(rest)
            }
            '#' if kind == MySql => line(rest),
            '#' if kind == ClickHouse && rest[1..].starts_with([' ', '!']) => line(rest),
            '/' if rest.starts_with("/*") => comment(rest, !matches!(kind, MySql | Sqlite)),
            '$' if (postgres_like || kind == ClickHouse) && !is_word_char(before) => dollar_quoted(rest),
            // Glued to an operand it is a cast (`x::int`), a slice (`a[1:n]`),
            // a struct key (`{'k':v}`) or a label.
            ':' if rest[1..].starts_with(is_word_start)
                && !is_word_char(before)
                && !matches!(before, ':' | '\'' | '"' | '`' | ')' | ']' | '}') =>
            {
                let len = 1 + word(&rest[1..]);
                found.push(pos..pos + len);
                len
            }
            ';' => {
                ends.push(pos);
                1
            }
            _ => c.len_utf8(),
        };
        pos += len;
    }
    (found, ends)
}

fn word(text: &str) -> usize {
    text.find(|c| !is_word_char(c)).unwrap_or(text.len())
}

fn line(rest: &str) -> usize {
    rest.find('\n').unwrap_or(rest.len())
}

/// Is the quote after `before` an `E'...'` string, where `\'` is a quote?
fn escape_prefix(before: &str) -> bool {
    let mut chars = before.chars().rev();
    matches!(chars.next(), Some('e' | 'E')) && !chars.next().is_some_and(is_word_char)
}

/// Length of a quoted run, where a doubled `close` stands for itself.
fn quoted(rest: &str, close: char, backslash: bool) -> usize {
    let mut chars = rest.char_indices().skip(1).peekable();
    while let Some((at, c)) = chars.next() {
        if backslash && c == '\\' {
            chars.next();
        } else if c == close && chars.next_if(|&(_, next)| next == close).is_none() {
            return at + close.len_utf8();
        }
    }
    rest.len()
}

fn comment(rest: &str, nested: bool) -> usize {
    let bytes = rest.as_bytes();
    let (mut depth, mut at) = (1, 2);
    while at < bytes.len() {
        if bytes[at..].starts_with(b"*/") {
            depth -= 1;
            at += 2;
            if depth == 0 {
                return at;
            }
        } else if nested && bytes[at..].starts_with(b"/*") {
            depth += 1;
            at += 2;
        } else {
            at += 1;
        }
    }
    rest.len()
}

/// Length of `$tag$ ... $tag$`, or of the lone `$` of `$1`.
fn dollar_quoted(rest: &str) -> usize {
    let tag = rest[1..]
        .find(|c: char| !(c.is_alphanumeric() || c == '_'))
        .map_or(rest.len(), |end| end + 1);
    if !rest[tag..].starts_with('$') || rest[1..].starts_with(|c: char| c.is_ascii_digit()) {
        return 1;
    }
    let delimiter = &rest[..=tag];
    let body = delimiter.len();
    rest[body..]
        .find(delimiter)
        .map_or(rest.len(), |end| body + end + delimiter.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use DriverKind::*;

    const ALL: [DriverKind; 5] = [Sqlite, DuckDb, Postgres, MySql, SqlServer];

    fn text(name: &str, value: &str) -> BTreeMap<String, Param> {
        BTreeMap::from([(name.into(), Param::Text(value.into()))])
    }

    #[test]
    fn names_are_unique_ordered_and_case_sensitive() {
        for kind in ALL {
            assert_eq!(
                names(
                    kind,
                    "SELECT :b, (:a), x=:b FROM t WHERE año IN (:A,:año) LIMIT :n;"
                ),
                ["b", "a", "A", "año", "n"]
            );
            assert!(names(kind, "").is_empty());
        }
    }

    #[test]
    fn quoted_text_comments_casts_and_slices_are_left_alone() {
        for kind in ALL {
            let sql = "SELECT ':a', 'it''s :a', \":a\", '10:mm' /* :a */ -- :a\n, x::int, 'a':b, ':=' FROM t";
            assert!(names(kind, sql).is_empty(), "{kind:?}");
        }
        for (kind, sql) in [
            (Postgres, r"SELECT E'\':a', $$ :a $$, $f$ $$ :a $f$, a[1:n], $1"),
            (Postgres, "/* /* */ :a */ SELECT 1"),
            (DuckDb, "SELECT {'k':v}, l[1:n], total:price"),
            (MySql, r#"SELECT 'it\'s :a', "\":a", `:a` # :a"#),
            (Sqlite, "SELECT [ :a ], ` :a `"),
            (SqlServer, "SELECT [ ]] :a ], geography::Point(1, 2, 4326)"),
        ] {
            assert!(names(kind, sql).is_empty(), "{sql}");
        }
        // The same characters are code, not quotes, in the other engines.
        for (kind, sql) in [
            (Postgres, r"SELECT '\', :a"),
            (Postgres, r"SELECT name'\', :a"),
            (Postgres, "SELECT ARRAY[ :a ], a#>:a"),
            (MySql, "SELECT 5--:a"),
            (MySql, "/* /* */ SELECT :a"),
            (Sqlite, "/* /* */ SELECT :a"),
            (SqlServer, r"SELECT '\', :a"),
        ] {
            assert_eq!(names(kind, sql), ["a"], "{sql}");
        }
    }

    #[test]
    fn unfinished_sql_never_panics() {
        for kind in ALL {
            for sql in [
                ":", "'", "\"é", "[", "`", "/*", "/", "--", "$", "$é", "$a$", "E'\\", ":é", "'\\",
            ] {
                let _ = names(kind, sql);
            }
        }
    }

    #[test]
    fn values_stay_inside_their_literal() {
        let hostile = r"\'; DROP TABLE t; -- :b";
        let bound = |kind| bind(kind, "SELECT :a, ':a'", &text("a", hostile)).unwrap();
        assert_eq!(bound(Sqlite), r"SELECT  '\''; DROP TABLE t; -- :b' , ':a'");
        assert_eq!(bound(DuckDb), bound(Sqlite));
        assert_eq!(bound(SqlServer), r"SELECT  N'\''; DROP TABLE t; -- :b' , ':a'");
        assert_eq!(bound(Postgres), r"SELECT  E'\\''; DROP TABLE t; -- :b' , ':a'");
        assert_eq!(
            bind(MySql, "SELECT :a", &text("a", "'\\")).unwrap(),
            "SELECT  CONVERT(X'275c' USING utf8mb4) "
        );
        assert!(bind(Sqlite, ":a", &text("a", "x\0")).is_err());
    }

    #[test]
    fn numbers_nulls_and_missing_values() {
        let mut params = BTreeMap::from([
            ("n".into(), Param::Number(" -12.50 ".into())),
            ("none".into(), Param::Null),
        ]);
        assert_eq!(
            bind(Postgres, "SELECT 1-:n, :none::int", &params).unwrap(),
            "SELECT 1- -12.50 ,  NULL ::int"
        );
        assert_eq!(
            bind(Postgres, "SELECT :other", &params).unwrap_err(),
            "Enter a value for :other"
        );
        for bad in ["", "1 OR 1=1", "inf", "NaN", "0x10", "1e999", "1--", "1,5"] {
            params.insert("n".into(), Param::Number(bad.into()));
            assert!(bind(Postgres, "SELECT :n", &params).is_err(), "{bad}");
        }
        for good in ["0", "+1", ".5", "1e-3", "123456789012345678901234567890"] {
            assert!(is_number(good), "{good}");
        }
    }
}
