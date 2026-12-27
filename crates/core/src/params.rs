//! Named query parameters (`:name`), filled in before the SQL is sent.
//!
//! The editor runs scripts with the text protocol, which has no bind step, so
//! each value becomes a literal quoted for its engine. That is only safe if a
//! `:name` inside a string or comment is left alone, hence a scanner that
//! follows each engine's own quoting rules instead of the shared lexer.

use std::borrow::Cow;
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
    pieces(kind, sql)
        .into_iter()
        .filter_map(|(_, range)| range)
        .collect()
}

/// A MySQL script without its `DELIMITER` lines, which only MySQL's own client
/// understands. The server needs no help to find where a trigger ends.
pub(crate) fn without_delimiters(sql: &str) -> Cow<'_, str> {
    let command = |rest: &str| {
        let line = &rest[..line(rest)];
        let (word, delimiter) = line.trim_end().split_once([' ', '\t'])?;
        let delimiter = delimiter.trim();
        (word.eq_ignore_ascii_case("DELIMITER") && !delimiter.is_empty())
            .then(|| (line.len(), delimiter.to_owned()))
    };
    if !sql.lines().any(|line| command(line).is_some()) {
        return Cow::Borrowed(sql);
    }
    let mut out = String::with_capacity(sql.len());
    let mut delimiter = String::from(";");
    let mut pos = 0;
    while let Some(c) = sql[pos..].chars().next() {
        let rest = &sql[pos..];
        if pos == 0 || sql[..pos].ends_with('\n') {
            if let Some((len, next)) = command(rest) {
                delimiter = next;
                pos += len;
                continue;
            }
        }
        if delimiter != ";" && rest.starts_with(&delimiter) {
            if !out.trim_end().ends_with(';') {
                out.push(';');
            }
            pos += delimiter.len();
            continue;
        }
        let len = match c {
            '-' if rest.starts_with("-- ") => line(rest),
            '#' => line(rest),
            '/' if rest.starts_with("/*") && !rest.starts_with("/*!") => comment(rest, false),
            '\'' | '"' => quoted(rest, c, true),
            '`' => quoted(rest, c, false),
            _ => c.len_utf8(),
        };
        out.push_str(&rest[..len]);
        pos += len;
    }
    Cow::Owned(out)
}

/// The statement around byte `offset`, as [`crate::sql::statement_at`] finds
/// it, but with Oracle's rules for PL/SQL and libSQL's for triggers, because
/// their drivers send one statement at a time.
pub fn statement_at(kind: Option<DriverKind>, sql: &str, offset: usize) -> Option<Range<usize>> {
    let kind = match kind {
        Some(kind @ (DriverKind::Oracle | DriverKind::LibSql)) => kind,
        Some(DriverKind::MySql) => return mysql_statement_at(sql, offset),
        Some(DriverKind::SqlServer) => {
            return batch_at(sql, offset).or_else(|| crate::sql::statement_at(sql, offset))
        }
        _ => return crate::sql::statement_at(sql, offset),
    };
    let pieces = pieces(kind, sql);
    let next = pieces.partition_point(|(end, _)| *end < offset) + 1;
    let mut before = pieces.iter().take(next).rev();
    before
        .find_map(|(_, range)| range.clone())
        .or_else(|| pieces.iter().find_map(|(_, range)| range.clone()))
}

/// The statement of a MySQL script around `offset`. After a `DELIMITER` line,
/// a statement ends with that delimiter and can have `;` inside.
fn mysql_statement_at(sql: &str, offset: usize) -> Option<Range<usize>> {
    let trimmed = |range: Range<usize>| {
        let text = &sql[range.clone()];
        let from = range.start + text.len() - text.trim_start().len();
        (!text.trim().is_empty()).then(|| from..from + text.trim().len())
    };
    let mut delimiter = ";";
    // Where the current statement starts, or the text after the last delimiter.
    let (mut start, mut pos) = (0, 0);
    let mut last = None;
    for line in sql.split_inclusive('\n') {
        let end = pos + line.len();
        let next = line
            .trim_end()
            .split_once([' ', '\t'])
            .filter(|(word, next)| word.eq_ignore_ascii_case("DELIMITER") && !next.trim().is_empty())
            .map(|(_, next)| next.trim());
        if let Some(next) = next {
            if delimiter == ";" && offset < pos {
                break;
            }
            if delimiter != ";" && offset < end {
                return trimmed(start..pos).or(last);
            }
            (delimiter, start) = (next, end);
        } else if delimiter != ";" {
            let mut from = pos;
            while let Some(found) = sql[from..end].find(delimiter) {
                let stop = from + found;
                last = trimmed(start..stop).or(last);
                from = stop + delimiter.len();
                start = from;
                if offset <= from && last.is_some() {
                    return last;
                }
            }
        }
        pos = end;
    }
    if delimiter != ";" || (last.is_some() && offset >= start && trimmed(start..sql.len()).is_none()) {
        return trimmed(start..sql.len()).or(last);
    }
    // Outside those lines, the text after the last one or all of it.
    let start = if offset >= start { start } else { 0 };
    crate::sql::statement_at(&sql[start..], offset - start)
        .map(|range| range.start + start..range.end + start)
}

/// In SQL Server, a procedure, function or trigger goes on until the end of
/// the script, whatever `;` it has.
fn batch_at(sql: &str, offset: usize) -> Option<Range<usize>> {
    let start = crate::sql::split_statements(sql).into_iter().find(|range| {
        let mut words = sql[range.clone()]
            .split(|c| !is_word_char(c))
            .filter(|word| !word.is_empty())
            .map(str::to_ascii_uppercase);
        matches!(words.next().as_deref(), Some("CREATE" | "ALTER"))
            && words
                .find(|word| !matches!(word.as_str(), "OR" | "ALTER"))
                .is_some_and(|word| matches!(word.as_str(), "PROCEDURE" | "PROC" | "FUNCTION" | "TRIGGER"))
    })?;
    (offset >= start.start).then(|| start.start..sql.trim_end().len())
}

/// Where each piece of a script ends, after its `;`, and its statement. There
/// is none in a piece that is empty or only a comment.
fn pieces(kind: DriverKind, sql: &str) -> Vec<(usize, Option<Range<usize>>)> {
    let mut start = 0;
    scan(kind, sql)
        .1
        .into_iter()
        .map(|(end, code)| {
            let piece = &sql[start..end];
            // These drivers look at the first word, so comments stay out.
            let from = match code {
                Some(code) if matches!(kind, DriverKind::Oracle | DriverKind::LibSql) => code,
                _ => end - piece.trim_start().len(),
            };
            start = end + 1;
            (
                start,
                code.map(|_| from..end - (piece.len() - piece.trim_end().len())),
            )
        })
        .collect()
}

/// PL/SQL has a `;` after every line, so only a `/` on a line of its own ends it.
#[derive(Clone, Copy, PartialEq)]
enum PlSql {
    Block,
    /// Its `:new` and `:old` are not parameters.
    Create,
}

/// Does Oracle need the `;` at the end of this statement?
pub(crate) fn is_pl_sql(statement: &str) -> bool {
    pl_sql(statement).is_some()
}

fn pl_sql(statement: &str) -> Option<PlSql> {
    let mut words = statement
        .split(|c| !is_word_char(c))
        .filter(|word| !word.is_empty())
        .map(str::to_ascii_uppercase);
    match words.next()?.as_str() {
        "BEGIN" | "DECLARE" => Some(PlSql::Block),
        "WITH" => matches!(words.next()?.as_str(), "FUNCTION" | "PROCEDURE").then_some(PlSql::Block),
        "CREATE" => {
            let object = words
                .find(|word| !matches!(word.as_str(), "OR" | "REPLACE" | "EDITIONABLE" | "NONEDITIONABLE"))?;
            matches!(
                object.as_str(),
                "PROCEDURE" | "FUNCTION" | "PACKAGE" | "TRIGGER" | "TYPE"
            )
            .then_some(PlSql::Create)
        }
        _ => None,
    }
}

fn is_trigger(statement: &str) -> bool {
    let mut words = statement
        .split(|c| !is_word_char(c))
        .filter(|word| !word.is_empty())
        .map(str::to_ascii_uppercase);
    words.next().as_deref() == Some("CREATE")
        && words
            .find(|word| !matches!(word.as_str(), "TEMP" | "TEMPORARY"))
            .as_deref()
            == Some("TRIGGER")
}

/// A statement's end, before its `;`, and where its code starts, if it has any.
type End = (usize, Option<usize>);

/// Byte ranges of `:name` and the ends of statements, outside strings, comments and quoted names.
fn scan(kind: DriverKind, sql: &str) -> (Vec<Range<usize>>, Vec<End>) {
    use DriverKind::{ClickHouse, DuckDb, MySql, Oracle, Postgres, SqlServer};
    let postgres_like = matches!(kind, Postgres | DuckDb);
    let mut found = Vec::new();
    let mut ends = Vec::new();
    let mut code = None;
    let mut block = None;
    // Inside `CREATE TRIGGER` of SQLite: where its last statement starts.
    let mut trigger = None;
    let mut pos = 0;
    while let Some(c) = sql[pos..].chars().next() {
        let rest = &sql[pos..];
        let before = sql[..pos].chars().next_back().unwrap_or(' ');
        let skipped = match c {
            // MySQL reads `5--1` as a subtraction.
            '-' if rest.starts_with("--")
                && (kind != MySql || !rest[2..].starts_with(|c: char| c > ' ' && !c.is_control())) =>
            {
                line(rest)
            }
            '#' if kind == MySql => line(rest),
            '#' if kind == ClickHouse && rest[1..].starts_with([' ', '!']) => line(rest),
            '/' if rest.starts_with("/*") => {
                comment(rest, !(kind.is_sqlite() || matches!(kind, MySql | Oracle)))
            }
            c if c.is_whitespace() => c.len_utf8(),
            _ => 0,
        };
        if skipped > 0 {
            trigger = trigger.map(|at| if at == pos { pos + skipped } else { at });
            pos += skipped;
            continue;
        }
        if c == ';' && trigger.is_some_and(|at| !sql[at..pos].trim_end().eq_ignore_ascii_case("END")) {
            pos += 1;
            trigger = Some(pos);
            continue;
        }
        if c == ';' && block.is_none() || kind == Oracle && alone_on_line(sql, pos) {
            ends.push((pos, code.take()));
            (block, trigger) = (None, None);
            pos += 1;
            continue;
        }
        if code.is_none() {
            code = Some(pos);
            block = if kind == Oracle { pl_sql(rest) } else { None };
            trigger = (kind.is_sqlite() && is_trigger(rest)).then_some(pos);
        }
        let len = match c {
            '\'' if kind == Oracle && delimited_prefix(&sql[..pos]) => delimited(rest),
            '\'' => quoted(
                rest,
                '\'',
                matches!(kind, MySql | ClickHouse) || (postgres_like && escape_prefix(&sql[..pos])),
            ),
            '"' => quoted(rest, '"', matches!(kind, MySql | ClickHouse)),
            '`' if kind.is_sqlite() || matches!(kind, MySql | ClickHouse) => {
                quoted(rest, '`', kind == ClickHouse)
            }
            '[' if kind == SqlServer => quoted(rest, ']', false),
            '[' if kind.is_sqlite() => rest.find(']').map_or(rest.len(), |end| end + 1),
            '$' if (postgres_like || kind == ClickHouse) && !is_word_char(before) => dollar_quoted(rest),
            // Glued to an operand it is a cast (`x::int`), a slice (`a[1:n]`),
            // a struct key (`{'k':v}`) or a label.
            ':' if block != Some(PlSql::Create)
                && rest[1..].starts_with(is_word_start)
                && !is_word_char(before)
                && !matches!(before, ':' | '\'' | '"' | '`' | ')' | ']' | '}') =>
            {
                let len = 1 + word(&rest[1..]);
                found.push(pos..pos + len);
                len
            }
            _ => c.len_utf8(),
        };
        pos += len;
    }
    ends.push((sql.len(), code));
    (found, ends)
}

/// Is this the `/` that ends a statement in Oracle's own tools?
fn alone_on_line(sql: &str, pos: usize) -> bool {
    let blank = |text: &str| text.chars().all(char::is_whitespace);
    sql[pos..].starts_with('/')
        && blank(sql[..pos].rsplit('\n').next().unwrap_or_default())
        && blank(sql[pos + 1..].split('\n').next().unwrap_or_default())
}

/// Is the quote after `before` an Oracle `q'[...]'` or `nq'[...]'` string?
fn delimited_prefix(before: &str) -> bool {
    let Some(before) = before.strip_suffix(['q', 'Q']) else {
        return false;
    };
    !before
        .strip_suffix(['n', 'N'])
        .unwrap_or(before)
        .ends_with(is_word_char)
}

/// Length of `'[...]'`, where the character after the quote sets the end.
fn delimited(rest: &str) -> usize {
    let Some(open) = rest[1..].chars().next() else {
        return rest.len();
    };
    let close = crate::sql::closing(open);
    let body = 1 + open.len_utf8();
    rest[body..]
        .find(&format!("{close}'"))
        .map_or(rest.len(), |at| body + at + close.len_utf8() + 1)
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

    const ALL: [DriverKind; 6] = [Sqlite, DuckDb, Postgres, MySql, SqlServer, Oracle];

    fn text(name: &str, value: &str) -> BTreeMap<String, Param> {
        BTreeMap::from([(name.into(), Param::Text(value.into()))])
    }

    #[test]
    fn run_takes_a_whole_routine() {
        let at = |kind, sql: &str, text: &str| {
            let offset = sql.find(text).expect("text");
            statement_at(Some(kind), sql, offset).map(|range| sql[range].to_owned())
        };
        let body = "CREATE PROCEDURE p() BEGIN SELECT 1; SELECT 2; END";
        let script =
            format!("SELECT 0;\nDELIMITER $$\n{body} $$\nCREATE x; y$$\n\nDELIMITER ;\nSELECT 3; SELECT 4;");
        let mysql = |text| at(DriverKind::MySql, &script, text);
        assert_eq!(mysql("CT 0").as_deref(), Some("SELECT 0"));
        for text in ["DELIMITER $$", "CREATE P", "SELECT 2", "$$\nC"] {
            assert_eq!(mysql(text).as_deref(), Some(body), "{text}");
        }
        for text in ["CREATE x", "y$$", "DELIMITER ;"] {
            assert_eq!(mysql(text).as_deref(), Some("CREATE x; y"), "{text}");
        }
        assert_eq!(mysql("SELECT 3").as_deref(), Some("SELECT 3"));
        assert_eq!(mysql("CT 4").as_deref(), Some("SELECT 4"));
        let alone = format!("DELIMITER $$\n{body} $$\nDELIMITER ;\n");
        for offset in [0, 30, alone.len()] {
            let range = statement_at(Some(DriverKind::MySql), &alone, offset).expect("statement");
            assert_eq!(&alone[range], body, "{offset}");
        }
        assert_eq!(statement_at(Some(DriverKind::MySql), "", 0), None);

        let script = "SELECT 0;\n/* p; */ create or alter proc p AS SELECT 1; SELECT 2;\n";
        let server = |text| at(DriverKind::SqlServer, script, text);
        assert_eq!(server("CT 0").as_deref(), Some("SELECT 0"));
        let all = Some("create or alter proc p AS SELECT 1; SELECT 2;");
        assert_eq!(server("proc"), all.map(String::from));
        assert_eq!(server("SELECT 2"), all.map(String::from));
        let table = "CREATE TABLE function_log(a int); SELECT 1";
        assert_eq!(
            at(DriverKind::SqlServer, table, "SELECT 1").as_deref(),
            Some("SELECT 1")
        );
    }

    #[test]
    fn delimiter_lines_of_mysql_are_left_out() {
        assert!(matches!(
            without_delimiters("SELECT 'a\\nDELIMITER'"),
            Cow::Borrowed(_)
        ));
        let script = "DELIMITER $$\nCREATE TRIGGER t BEGIN SET a = '$$\nDELIMITER x'; END $$\r\ndelimiter ;\r\nSELECT 1;";
        assert_eq!(
            without_delimiters(script),
            "\nCREATE TRIGGER t BEGIN SET a = '$$\nDELIMITER x'; END ;\r\n\nSELECT 1;"
        );
        assert_eq!(without_delimiters("DELIMITER //\nSELECT 1;\n//"), "\nSELECT 1;\n");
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
            (Oracle, "SELECT q'[it's :a]', nQ'!' :a !', Q'(' :a )' FROM dual"),
            (
                Oracle,
                "CREATE OR REPLACE TRIGGER t BEFORE INSERT ON x FOR EACH ROW BEGIN :new.a := :old.a; END;",
            ),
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
            (Oracle, "SELECT eq'[', :a FROM dual -- '"),
            (Oracle, "/* /* */ SELECT :a FROM dual"),
            (Oracle, "BEGIN x := :a; END;"),
        ] {
            assert_eq!(names(kind, sql), ["a"], "{sql}");
        }
    }

    #[test]
    fn unfinished_sql_never_panics() {
        for kind in ALL {
            for sql in [
                ":", "'", "\"é", "[", "`", "/*", "/", "--", "$", "$é", "$a$", "E'\\", ":é", "'\\", "q'",
                "q'é", "q'[", "WITH", "CREATE",
            ] {
                let _ = names(kind, sql);
            }
        }
    }

    #[test]
    fn oracle_scripts_follow_its_own_tools() {
        let script = "-- first\nSELECT 'a;' FROM dual;\n\
                      BEGIN\n  x;\n  y := 1 / 2;\nEND;\n/\n\
                      create or replace editionable package body p as z; end;\n / \n\
                      /* /* only a comment */;\n\
                      CREATE TABLE t (a INT);\n/\nSELECT q'[;'\n]' FROM t";
        let found: Vec<_> = statements(Oracle, script)
            .into_iter()
            .map(|range| &script[range])
            .collect();
        assert_eq!(
            found,
            [
                "SELECT 'a;' FROM dual",
                "BEGIN\n  x;\n  y := 1 / 2;\nEND;",
                "create or replace editionable package body p as z; end;",
                "CREATE TABLE t (a INT)",
                "SELECT q'[;'\n]' FROM t",
            ]
        );
        let at = |needle: &str| {
            let offset = script.find(needle).expect("needle");
            statement_at(Some(Oracle), script, offset).map(|range| &script[range])
        };
        assert_eq!(at("first"), Some(found[0]));
        assert_eq!(at("y := 1"), Some(found[1]));
        assert_eq!(at("only a"), Some(found[2]));
        assert_eq!(at("SELECT q"), Some(found[4]));
        assert_eq!(statement_at(Some(Oracle), " -- nothing\n;", 3), None);
    }

    #[test]
    fn values_stay_inside_their_literal() {
        let hostile = r"\'; DROP TABLE t; -- :b";
        let bound = |kind| bind(kind, "SELECT :a, ':a'", &text("a", hostile)).unwrap();
        assert_eq!(bound(Sqlite), r"SELECT  '\''; DROP TABLE t; -- :b' , ':a'");
        assert_eq!(bound(DuckDb), bound(Sqlite));
        assert_eq!(bound(Oracle), bound(Sqlite));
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

    #[test]
    fn libsql_triggers_stay_whole() {
        let trigger = "CREATE TEMP TRIGGER a AFTER INSERT ON t BEGIN
  UPDATE t SET n = CASE WHEN n THEN 1 END; -- not the last
  DELETE FROM [a;b];
  /* now */ end";
        let script = format!("/* a */ SELECT ';' AS x;\n{trigger};\n-- done\n;SELECT 2 AS trigger");
        let found: Vec<_> = statements(LibSql, &script)
            .into_iter()
            .map(|range| &script[range])
            .collect();
        assert_eq!(found, ["SELECT ';' AS x", trigger, "SELECT 2 AS trigger"]);
        let at = statement_at(Some(LibSql), &script, 70).map(|range| &script[range]);
        assert_eq!(at, Some(trigger));
    }
}
