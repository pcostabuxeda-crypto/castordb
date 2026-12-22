//! Discover local names from a WITH clause without running or describing SQL.
//! Keep the original spelling (including quotes) for insertion.

use super::context::name;

pub(super) fn label(raw: &str) -> String {
    if let Some(inner) = raw.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        return inner.replace("]]", "]");
    }
    if let Some(quote @ ('"' | '`')) = raw.chars().next() {
        if let Some(inner) = raw[1..].strip_suffix(quote) {
            return inner.replace(&format!("{quote}{quote}"), &quote.to_string());
        }
    }
    raw.to_owned()
}

pub(super) struct Cte<'a> {
    pub name: &'a str,
    pub columns: Vec<&'a str>,
}

fn starts(words: &[&str], keyword: &str) -> bool {
    words.first().is_some_and(|s| s.eq_ignore_ascii_case(keyword))
}

/// Split a parenthesized group. While typing, the closing parenthesis may
/// still be missing. Strings and quoted identifiers are already single tokens.
fn group<'s, 'a>(words: &'s [&'a str]) -> (&'s [&'a str], &'s [&'a str]) {
    let mut depth = 0;
    for (i, &word) in words.iter().enumerate() {
        match word {
            "(" => depth += 1,
            ")" if depth == 1 => return (&words[1..i], &words[i + 1..]),
            ")" => depth -= 1,
            _ => {}
        }
    }
    (&words[1..], &[])
}

/// An alias in a nested SELECT can have the same name as an outer one.
/// Ordinary parentheses (e.g. a function call) do not open a new scope.
pub(super) fn query_at_caret<'s, 'a>(words: &'s [&'a str]) -> &'s [&'a str] {
    let mut open = Vec::new();
    for (i, &word) in words.iter().enumerate() {
        match word {
            "" => break,
            "(" => open.push(i),
            ")" => {
                open.pop();
            }
            _ => {}
        }
    }
    for i in open.into_iter().rev() {
        if starts(&words[i + 1..], "SELECT") {
            return group(&words[i..]).0;
        }
    }
    words
}

/// An explicit column list takes precedence. Otherwise use the first SELECT
/// in a union and only suggest output names we can identify unambiguously.
fn projection<'a>(words: &[&'a str]) -> Vec<&'a str> {
    if !starts(words, "SELECT") {
        return Vec::new();
    }
    let mut columns = Vec::new();
    let first = if starts(&words[1..], "DISTINCT") || starts(&words[1..], "ALL") {
        2
    } else {
        1
    };
    let mut start = first;
    let mut depth = 0;
    for i in first..=words.len() {
        let word = words.get(i).copied().unwrap_or("");
        match word {
            "(" => depth += 1,
            ")" => depth -= 1,
            _ => {}
        }
        if depth != 0 {
            continue;
        }
        let end = i == words.len()
            || [
                "FROM",
                "WHERE",
                "GROUP",
                "ORDER",
                "HAVING",
                "LIMIT",
                "UNION",
                "INTERSECT",
                "EXCEPT",
            ]
            .iter()
            .any(|k| word.eq_ignore_ascii_case(k));
        if word == "," || end {
            let column = match &words[start..i] {
                [id] if !["NULL", "TRUE", "FALSE"]
                    .iter()
                    .any(|k| id.eq_ignore_ascii_case(k)) =>
                {
                    Some(*id)
                }
                [_, ".", id] | [_, ".", _, ".", id] => Some(*id),
                [.., keyword, alias] if keyword.eq_ignore_ascii_case("AS") => Some(*alias),
                _ => None,
            };
            if let Some(column) = column.filter(|s| name(s)) {
                columns.push(column);
            }
            if end {
                break;
            }
            start = i + 1;
        }
    }
    columns
}

/// Return only the query at the caret and the CTEs visible there. An empty
/// token marks the caret, including when it sits inside a later CTE body.
pub(super) fn scope<'s, 'a>(mut words: &'s [&'a str]) -> (&'s [&'a str], Vec<Cte<'a>>) {
    let mut visible = Vec::new();
    if !starts(words, "WITH") {
        return (words, visible);
    }
    words = &words[1..];
    let recursive = starts(words, "RECURSIVE");
    if recursive {
        words = &words[1..];
    }
    while let Some((&table, mut rest)) = words.split_first() {
        if !name(table) {
            break;
        }
        let mut declared = None;
        if rest.first() == Some(&"(") {
            let (names, tail) = group(rest);
            declared = Some(names.iter().copied().filter(|n| name(n)).collect());
            rest = tail;
        }
        if !starts(rest, "AS") {
            break;
        }
        rest = &rest[1..];
        if starts(rest, "NOT") {
            rest = &rest[1..];
        }
        if starts(rest, "MATERIALIZED") {
            rest = &rest[1..];
        }
        if rest.first() != Some(&"(") {
            break;
        }
        let (body, tail) = group(rest);
        let inside = body.contains(&"");
        if !inside || recursive {
            visible.push(Cte {
                name: table,
                columns: declared.unwrap_or_else(|| projection(body)),
            });
        }
        if inside {
            return (body, visible);
        }
        words = tail;
        if words.first() != Some(&",") {
            break;
        }
        words = &words[1..];
    }
    (words, visible)
}
