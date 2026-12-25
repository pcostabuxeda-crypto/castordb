//! Read the current statement on both sides of the caret. In a SELECT
//! list, the FROM clause that defines an alias often comes after the caret.

use super::cte::{self, Cte};
use castordb_core::sql::{tokenize, LexState, Token, TokenKind};
use castordb_core::DriverKind;

#[derive(Debug)]
pub struct Source<'a> {
    pub schema: Option<&'a str>,
    pub table: &'a str,
    pub alias: Option<&'a str>,
    pub cte: Option<usize>,
}

pub struct Context<'a> {
    pub prefix: &'a str,
    pub suffix: usize,
    pub qualifier: Option<&'a str>,
    pub relation: bool,
    pub ctes: Vec<Cte<'a>>,
    pub sources: Vec<Source<'a>>,
}

fn relation_keyword(word: &str) -> bool {
    ["FROM", "JOIN", "UPDATE", "INTO"]
        .iter()
        .any(|k| word.eq_ignore_ascii_case(k))
}

pub(super) fn name(word: &str) -> bool {
    word.starts_with(|c: char| c.is_alphabetic() || matches!(c, '_' | '"' | '`'))
        || (word.starts_with('[') && word.ends_with(']'))
}

fn word_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '$')
}

// The shared lexer leaves brackets separate for dialects with array subscripts.
// In SQL Server and SQLite keep the entire quoted name, even across spaces.
fn tokens_for(text: &str, state: &mut LexState, driver: Option<DriverKind>) -> Vec<Token> {
    let mut tokens = tokenize(text, state);
    if matches!(
        driver,
        Some(DriverKind::SqlServer | DriverKind::Sqlite | DriverKind::LibSql)
    ) && text.contains('[')
    {
        let mut end = 0;
        tokens.retain_mut(|token| {
            if token.range.start < end {
                return false;
            }
            if &text[token.range.clone()] == "[" {
                let mut tail = &text[token.range.end..];
                while let Some((_, rest)) = tail.split_once(']') {
                    if let Some(after) = rest.strip_prefix(']') {
                        tail = after;
                    } else {
                        end = text.len() - rest.len();
                        token.range.end = end;
                        token.kind = TokenKind::QuotedIdentifier;
                        break;
                    }
                }
            }
            true
        });
    }
    tokens
}

pub fn context(sql: &str, offset: usize, driver: Option<DriverKind>) -> Option<Context<'_>> {
    let before = sql.get(..offset)?;
    let mut state = LexState::Normal;
    let mut tokens = tokens_for(before, &mut state, driver);
    if state != LexState::Normal {
        return None;
    }
    let mut prefix = "";
    if let Some(last) = tokens.last().filter(|t| t.range.end == offset) {
        match last.kind {
            TokenKind::Comment if before[last.range.clone()].starts_with("--") => return None,
            TokenKind::Number | TokenKind::Parameter => return None,
            TokenKind::Identifier | TokenKind::Keyword | TokenKind::Type => {
                prefix = &before[last.range.clone()];
                tokens.pop();
            }
            _ => {}
        }
    }
    // At a whitespace boundary the next word may be an unrelated clause.
    // Only replace an existing identifier when editing it or after a dot.
    let suffix = if prefix.is_empty() && !before.ends_with('.') {
        0
    } else {
        sql[offset..]
            .find(|c| !word_char(c))
            .unwrap_or(sql.len() - offset)
    };
    let start = tokens
        .iter()
        .rposition(|t| t.kind == TokenKind::Semicolon)
        .map_or(0, |i| i + 1);
    let mut words: Vec<_> = tokens[start..]
        .iter()
        .filter(|t| t.kind != TokenKind::Comment)
        .map(|t| &before[t.range.clone()])
        .collect();
    let qualifier = match words.as_slice() {
        [.., ident, "."] if name(ident) => Some(*ident),
        _ => None,
    };
    let prior = words.len().checked_sub(if qualifier.is_some() { 3 } else { 1 });
    let relation = prior.is_some_and(|i| relation_keyword(words[i]));
    let after = &sql[offset + suffix..];
    let remaining = tokens_for(after, &mut LexState::Normal, driver);
    // Keep an incomplete word separate from a clause or alias on either side.
    words.push("");
    words.extend(
        remaining
            .into_iter()
            .take_while(|t| t.kind != TokenKind::Semicolon)
            .filter(|t| t.kind != TokenKind::Comment)
            .map(|t| &after[t.range]),
    );

    let (words, ctes) = cte::scope(&words);
    let words = if ctes.is_empty() {
        words
    } else {
        cte::query_at_caret(words)
    };
    let mut sources = Vec::new();
    let mut depth = 0;
    for (i, word) in words.iter().enumerate() {
        match *word {
            "(" => depth += 1,
            ")" if depth > 0 => depth -= 1,
            _ => {}
        }
        if (depth != 0 && !ctes.is_empty()) || !relation_keyword(word) {
            continue;
        }
        let Some(&first) = words.get(i + 1).filter(|s| name(s)) else {
            continue;
        };
        let (schema, table, mut j) = match &words[i + 2..] {
            [".", second, ..] if name(second) => (Some(first), *second, i + 4),
            _ => (None, first, i + 2),
        };
        let explicit = words.get(j).is_some_and(|w| w.eq_ignore_ascii_case("AS"));
        if explicit {
            j += 1;
        }
        let alias = words.get(j).copied().filter(|s| {
            name(s)
                && (explicit
                    || !castordb_core::sql::KEYWORDS
                        .iter()
                        .any(|k| k.eq_ignore_ascii_case(s)))
        });
        let cte = if schema.is_none() {
            ctes.iter().position(|c| c.name.eq_ignore_ascii_case(table))
        } else {
            None
        };
        sources.push(Source {
            schema,
            table,
            alias,
            cte,
        });
    }
    Some(Context {
        prefix,
        suffix,
        qualifier,
        relation,
        ctes,
        sources,
    })
}
