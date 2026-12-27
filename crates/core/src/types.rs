use std::borrow::Cow;
use std::fmt::Write as _;
use std::sync::Arc;

/// A single cell value, normalised across engines.
///
/// The set is intentionally small: anything without a lossless native mapping
/// (numeric, dates, json, uuid, arrays...) is carried as its textual form.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Text(String),
    Bytes(Vec<u8>),
}

impl Value {
    pub fn is_null(&self) -> bool {
        matches!(self, Self::Null)
    }

    /// Short, single-line representation for grid cells. Long text is cut at
    /// `max_chars` so rendering cost does not depend on the cell size.
    pub fn preview(&self, max_chars: usize) -> Cow<'_, str> {
        match self {
            Self::Null => Cow::Borrowed("NULL"),
            Self::Bool(b) => Cow::Borrowed(if *b { "true" } else { "false" }),
            Self::Int(i) => Cow::Owned(i.to_string()),
            Self::Float(f) => Cow::Owned(f.to_string()),
            Self::Text(s) => single_line(s, max_chars),
            Self::Bytes(b) => Cow::Owned(format!("<BLOB {} bytes>", b.len())),
        }
    }

    /// Full textual representation used for the clipboard and CSV export.
    /// NULL becomes an empty string and binary data is hex-encoded.
    pub fn to_text(&self) -> Cow<'_, str> {
        match self {
            Self::Null => Cow::Borrowed(""),
            Self::Text(s) => Cow::Borrowed(s),
            Self::Bytes(b) => Cow::Owned(hex(b)),
            other => other.preview(usize::MAX),
        }
    }
}

fn single_line(s: &str, max_chars: usize) -> Cow<'_, str> {
    let cut_at = s.char_indices().nth(max_chars).map(|(i, _)| i);
    let has_newline = s.contains(['\n', '\r']);
    if cut_at.is_none() && !has_newline {
        return Cow::Borrowed(s);
    }
    let head = &s[..cut_at.unwrap_or(s.len())];
    let mut out: String = head
        .chars()
        .map(|c| if c == '\n' || c == '\r' { ' ' } else { c })
        .collect();
    if cut_at.is_some() {
        out.push('…');
    }
    Cow::Owned(out)
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(2 + bytes.len() * 2);
    out.push_str("0x");
    for byte in bytes {
        // Writing to a String cannot fail.
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// One result row. Columns are shared at page level, not repeated per row.
pub type Row = Vec<Value>;

/// Column of a result set (name + engine type name as reported by the driver).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnMeta {
    pub name: String,
    pub type_name: String,
}

/// A block of rows produced by a [`crate::QueryCursor`].
#[derive(Debug, Clone, Default)]
pub struct Page {
    pub columns: Arc<[ColumnMeta]>,
    pub rows: Vec<Row>,
    /// Which result of the script it belongs to, from 0.
    pub result: usize,
    /// This result has no more rows. Unless the page is also `done`, the script
    /// is still running: read on.
    pub complete: bool,
    /// The result had more rows than the ones kept.
    pub cut: bool,
    /// `true` on the last page of the script; no further pages will follow.
    pub done: bool,
    /// Total rows affected by DML statements; only set on the last page.
    pub rows_affected: Option<u64>,
}

/// Fully qualified reference to a table or view.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TableRef {
    /// `None` for engines without schemas (SQLite main database).
    pub schema: Option<String>,
    pub name: String,
}

/// The type inside ClickHouse's `Nullable(...)` and `LowCardinality(...)`.
pub(crate) fn base_type(mut name: &str) -> &str {
    while let Some(inner) = name
        .strip_prefix("Nullable(")
        .or_else(|| name.strip_prefix("LowCardinality("))
        .and_then(|rest| rest.strip_suffix(')'))
    {
        name = inner;
    }
    name
}

impl crate::DriverKind {
    pub fn quote(self, name: &str) -> String {
        match self {
            Self::MySql => format!("`{}`", name.replace('`', "``")),
            Self::SqlServer => format!("[{}]", name.replace(']', "]]")),
            // Backslashes escape inside every kind of quote.
            Self::ClickHouse => quote_identifier(&name.replace('\\', "\\\\")),
            Self::Sqlite | Self::LibSql | Self::DuckDb | Self::Postgres | Self::Oracle => {
                quote_identifier(name)
            }
        }
    }
}

impl TableRef {
    pub fn sql_name_for(&self, kind: crate::DriverKind) -> String {
        match &self.schema {
            Some(schema) => format!("{}.{}", kind.quote(schema), kind.quote(&self.name)),
            None => kind.quote(&self.name),
        }
    }

    /// Keep a single streaming cursor for scrolling and complete CSV export.
    pub fn preview_sql_for(&self, kind: crate::DriverKind) -> String {
        let mut sql = format!("SELECT * FROM {}", self.sql_name_for(kind));
        Self::append_window(&mut sql, kind);
        sql
    }

    pub(crate) fn append_window(sql: &mut String, kind: crate::DriverKind) {
        if kind == crate::DriverKind::MySql {
            sql.push_str("\nLIMIT 18446744073709551615 OFFSET 0");
        }
    }

    pub fn display_name(&self) -> String {
        match &self.schema {
            Some(schema) => format!("{schema}.{}", self.name),
            None => self.name.clone(),
        }
    }

    /// The table name as it must appear in SQL, quoted so that mixed case,
    /// spaces or reserved words work: `"schema"."name"` or `"name"`.
    pub fn sql_name(&self) -> String {
        match &self.schema {
            Some(schema) => format!("{}.{}", quote_identifier(schema), quote_identifier(&self.name)),
            None => quote_identifier(&self.name),
        }
    }

    /// A query that previews every row of the table. Results are streamed
    /// page by page, so no LIMIT is needed even for huge tables.
    pub fn preview_sql(&self) -> String {
        format!("SELECT * FROM {}", self.sql_name())
    }
}

/// Double-quotes an identifier (valid in both SQLite and PostgreSQL),
/// doubling any embedded quote.
pub fn quote_identifier(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TableKind {
    Table,
    View,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableInfo {
    pub table: TableRef,
    pub kind: TableKind,
}

/// Column of a table as declared in the schema.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnInfo {
    pub name: String,
    pub data_type: String,
    pub nullable: bool,
    pub primary_key: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_truncates_and_flattens() {
        let v = Value::Text("line one\nline two".into());
        assert_eq!(v.preview(8), "line one…");
        assert_eq!(v.preview(100), "line one line two");
        assert_eq!(Value::Text("short".into()).preview(10), "short");
    }

    #[test]
    fn table_names_are_quoted_for_sql() {
        let plain = TableRef {
            schema: None,
            name: "order items".into(),
        };
        assert_eq!(plain.preview_sql(), r#"SELECT * FROM "order items""#);
        let tricky = TableRef {
            schema: Some("Sales".into()),
            name: r#"we"ird"#.into(),
        };
        assert_eq!(tricky.sql_name(), r#""Sales"."we""ird""#);
    }

    #[test]
    fn to_text_is_lossless_for_clipboard() {
        assert_eq!(Value::Null.to_text(), "");
        assert_eq!(Value::Bytes(vec![0xde, 0xad]).to_text(), "0xdead");
        assert_eq!(Value::Text("a\nb".into()).to_text(), "a\nb");
        assert_eq!(Value::Int(-3).to_text(), "-3");
    }
}
