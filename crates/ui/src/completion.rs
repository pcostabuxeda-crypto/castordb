//! SQL completions use the explorer's column cache. No editor SQL is executed.

mod context;
mod cte;
mod popup;
#[cfg(test)]
mod tests;
pub use popup::{overlay, shortcut};

use std::sync::Arc;

use castordb_core::sql::{KEYWORDS, TYPES};
use castordb_core::types::quote_identifier;
use castordb_core::{DriverKind, TableRef};
use iced::widget::text_editor::{self, Content, Cursor, Position};

use crate::editor;
use crate::sidebar::{ColumnsState, TableNode};

const COMMON: &[&str] = &[
    "ABS", "AVG", "COALESCE", "COUNT", "LENGTH", "LOWER", "MAX", "MIN", "NULLIF", "ROUND", "SUBSTR", "SUM",
    "TRIM", "UPPER",
];
const DUCKDB: &[&str] = &[
    "READ_PARQUET",
    "READ_CSV",
    "READ_CSV_AUTO",
    "READ_JSON",
    "READ_JSON_AUTO",
    "PARQUET_SCAN",
    "UNNEST",
    "LIST",
    "LIST_TRANSFORM",
    "STRUCT_PACK",
    "MAP",
    "GENERATE_SERIES",
    "RANGE",
    "DATE_TRUNC",
    "STRING_AGG",
    "QUANTILE_CONT",
    "APPROX_COUNT_DISTINCT",
];
const SQLITE: &[&str] = &[
    "DATE",
    "DATETIME",
    "GROUP_CONCAT",
    "IFNULL",
    "JSON_ARRAY",
    "JSON_EXTRACT",
    "JSON_OBJECT",
    "PRINTF",
    "STRFTIME",
];
const POSTGRES: &[&str] = &[
    "ARRAY_AGG",
    "DATE_TRUNC",
    "GENERATE_SERIES",
    "JSONB_BUILD_OBJECT",
    "NOW",
    "STRING_AGG",
    "TO_CHAR",
];

// Unlike in the other engines, most function names are case-sensitive.
const CLICKHOUSE: &[&str] = &[
    "arrayJoin",
    "countIf",
    "formatReadableSize",
    "groupArray",
    "numbers",
    "quantile",
    "toDate",
    "toDateTime",
    "toStartOfHour",
    "toStartOfInterval",
    "toString",
    "uniq",
];
const ORACLE: &[&str] = &[
    "ADD_MONTHS",
    "DECODE",
    "LISTAGG",
    "MONTHS_BETWEEN",
    "NVL",
    "REGEXP_LIKE",
    "ROWNUM",
    "SYSDATE",
    "TO_CHAR",
    "TO_DATE",
    "TO_NUMBER",
    "TRUNC",
];
const SQL_SERVER: &[&str] = &[
    "CHARINDEX",
    "CONVERT",
    "DATEADD",
    "DATEDIFF",
    "FORMAT",
    "GETDATE",
    "ISNULL",
    "IIF",
    "LEN",
    "NEWID",
    "STRING_AGG",
    "SYSDATETIME",
    "TRY_CAST",
];

const MYSQL: &[&str] = &[
    "CONCAT",
    "CONCAT_WS",
    "CURDATE",
    "DATE_FORMAT",
    "GROUP_CONCAT",
    "IFNULL",
    "JSON_EXTRACT",
    "JSON_OBJECT",
    "NOW",
    "STR_TO_DATE",
];

#[derive(Debug, Clone, Copy)]
pub enum Action {
    Open,
    Next,
    Previous,
    Accept(Option<usize>),
    Dismiss,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Kind {
    Column,
    Table,
    Function,
    Keyword,
    Type,
}

struct Item {
    label: String,
    detail: String,
    insert: String,
    kind: Kind,
}

pub struct Menu {
    items: Vec<Item>,
    selected: usize,
    replace: Cursor,
    x: usize,
    pub pending: Vec<TableRef>,
    pub explicit: bool,
}

fn matches_name(name: &str, reference: &str) -> bool {
    if reference.starts_with('"') {
        quote_identifier(name) == reference
    } else if reference.starts_with('`') {
        DriverKind::MySql.quote(name) == reference
    } else if reference.starts_with('[') {
        DriverKind::SqlServer.quote(name) == reference
    } else {
        name.eq_ignore_ascii_case(reference)
    }
}

fn identifier(name: &str, driver: Option<DriverKind>) -> String {
    // Oracle folds bare names to uppercase, the others to lowercase or not at all.
    let folded = |c: char| match driver {
        Some(DriverKind::Oracle) => c.is_ascii_uppercase(),
        _ => c.is_ascii_lowercase() || c == '_',
    };
    if name.starts_with(folded)
        && name.chars().all(|c| folded(c) || c.is_ascii_digit() || c == '_')
        && !KEYWORDS.iter().any(|k| k.eq_ignore_ascii_case(name))
    {
        name.to_owned()
    } else {
        driver.unwrap_or(DriverKind::Sqlite).quote(name)
    }
}

impl Menu {
    pub fn build(
        editor: &Content,
        tables: &[TableNode],
        driver: Option<DriverKind>,
        explicit: bool,
    ) -> Option<Self> {
        let cursor = editor.cursor();
        if cursor.selection.is_some() {
            return None;
        }
        let sql = editor.text();
        let offset = editor::cursor_offset(editor);
        let ctx = context::context(&sql, offset, driver)?;
        if !explicit && ctx.prefix.is_empty() && ctx.qualifier.is_none() && !ctx.relation {
            return None;
        }
        let prefix = ctx.prefix.to_lowercase();
        let mut items = Vec::new();
        let mut pending = Vec::new();
        let matches = |s: &str| s.to_lowercase().starts_with(&prefix);
        let schema_context = ctx.relation && ctx.qualifier.is_some();
        if ctx.relation && !schema_context {
            for cte in &ctx.ctes {
                let label = cte::label(cte.name);
                if matches(&label) {
                    items.push(Item {
                        label,
                        detail: "CTE".into(),
                        insert: cte.name.into(),
                        kind: Kind::Table,
                    });
                }
            }
        }
        let mut local = Vec::new();
        if !ctx.relation {
            for source in &ctx.sources {
                let alias = source.alias.unwrap_or(source.table);
                if let Some(i) = source.cte {
                    if ctx.qualifier.is_none_or(|q| q.eq_ignore_ascii_case(alias)) {
                        local.push((&ctx.ctes[i], alias));
                    }
                }
            }
        }
        let mut targets = Vec::new();
        for node in tables {
            let table = &node.info.table;
            if (ctx.qualifier.is_none()
                || schema_context
                    && table
                        .schema
                        .as_deref()
                        .zip(ctx.qualifier)
                        .is_some_and(|(schema, q)| matches_name(schema, q)))
                && matches(&table.name)
                && (schema_context
                    || table.schema.is_some()
                    || !ctx.ctes.iter().any(|cte| matches_name(&table.name, cte.name)))
            {
                let mut insert = identifier(&table.name, driver);
                if let Some(schema) = table.schema.as_deref().filter(|_| !schema_context) {
                    insert = format!("{}.{insert}", identifier(schema, driver));
                }
                items.push(Item {
                    label: table.name.clone(),
                    detail: table.schema.clone().unwrap_or_else(|| "table".into()),
                    insert,
                    kind: Kind::Table,
                });
            }
            if ctx.relation {
                continue;
            }
            for source in &ctx.sources {
                if source.cte.is_some()
                    || !matches_name(&table.name, source.table)
                    || source
                        .schema
                        .is_some_and(|s| !table.schema.as_deref().is_some_and(|n| matches_name(n, s)))
                {
                    continue;
                }
                let alias = source.alias.unwrap_or(source.table);
                if ctx.qualifier.is_none_or(|q| q.eq_ignore_ascii_case(alias)) {
                    targets.push((node, alias));
                }
            }
        }
        if targets.is_empty() && local.is_empty() && !ctx.relation {
            if let Some(q) = ctx.qualifier {
                targets.extend(
                    tables
                        .iter()
                        .filter(|node| matches_name(&node.info.table.name, q))
                        .map(|node| (node, q)),
                );
            }
        }
        let qualify = ctx.qualifier.is_none() && targets.len() + local.len() > 1;
        for (cte, alias) in local {
            for &column in &cte.columns {
                let label = cte::label(column);
                if matches(&label) {
                    items.push(Item {
                        label,
                        detail: format!("{alias} · CTE"),
                        insert: if qualify {
                            format!("{alias}.{column}")
                        } else {
                            column.into()
                        },
                        kind: Kind::Column,
                    });
                }
            }
        }
        for (node, alias) in &targets {
            match &node.columns {
                ColumnsState::Loaded(columns) => {
                    for column in columns.iter().filter(|col| matches(&col.name)) {
                        let name = identifier(&column.name, driver);
                        let insert = if qualify { format!("{alias}.{name}") } else { name };
                        items.push(Item {
                            label: column.name.clone(),
                            detail: format!("{alias} · {}", column.data_type.to_lowercase()),
                            insert,
                            kind: Kind::Column,
                        });
                    }
                }
                ColumnsState::NotLoaded | ColumnsState::Loading => {
                    if !pending.contains(&node.info.table) && pending.len() < 12 {
                        pending.push(node.info.table.clone());
                    }
                }
                ColumnsState::Failed(_) => {}
            }
        }
        if ctx.relation && ctx.qualifier.is_none() && driver == Some(DriverKind::DuckDb) {
            for &word in [
                "READ_PARQUET",
                "READ_JSON_AUTO",
                "READ_CSV_AUTO",
                "RANGE",
                "UNNEST",
                "GENERATE_SERIES",
            ]
            .iter()
            .filter(|name| matches(name))
            {
                items.push(Item {
                    label: word.into(),
                    detail: "table function".into(),
                    insert: word.into(),
                    kind: Kind::Function,
                });
            }
        }
        if !ctx.relation && ctx.qualifier.is_none() {
            let dialect = match driver {
                Some(DriverKind::Postgres) => POSTGRES,
                Some(DriverKind::MySql) => MYSQL,
                Some(DriverKind::SqlServer) => SQL_SERVER,
                Some(DriverKind::ClickHouse) => CLICKHOUSE,
                Some(DriverKind::Oracle) => ORACLE,
                Some(DriverKind::Sqlite | DriverKind::LibSql) => SQLITE,
                Some(DriverKind::DuckDb) => DUCKDB,
                None => &[],
            };
            for (list, kind, detail) in [
                (
                    if driver == Some(DriverKind::DuckDb) {
                        &["HUGEINT", "UHUGEINT", "UUID", "INTERVAL", "STRUCT", "MAP", "LIST"][..]
                    } else {
                        &[]
                    },
                    Kind::Type,
                    "type",
                ),
                (
                    if driver == Some(DriverKind::DuckDb) {
                        &["QUALIFY", "PIVOT", "UNPIVOT", "EXCLUDE", "REPLACE", "SUMMARIZE"][..]
                    } else {
                        &[]
                    },
                    Kind::Keyword,
                    "keyword",
                ),
                (COMMON, Kind::Function, "function"),
                (dialect, Kind::Function, "function"),
                (KEYWORDS, Kind::Keyword, "keyword"),
                (TYPES, Kind::Type, "type"),
            ] {
                for &word in list.iter().filter(|word| matches(word)) {
                    items.push(Item {
                        label: word.into(),
                        detail: detail.into(),
                        insert: word.into(),
                        kind,
                    });
                }
            }
        }
        items.sort_by_key(|item| (item.kind, item.label.len()));
        items.dedup_by(|a, b| a.insert == b.insert && a.kind == b.kind);
        items.truncate(100);
        if !explicit
            && pending.is_empty()
            && (items.is_empty()
                || items.len() == 1
                    && (items[0].insert == ctx.prefix
                        || matches!(items[0].kind, Kind::Keyword | Kind::Type)
                            && items[0].insert.eq_ignore_ascii_case(ctx.prefix))
                    && items[0].kind != Kind::Function
                    && ctx.suffix == 0)
        {
            return None;
        }
        let mut start = cursor.position;
        start.column = start.column.checked_sub(ctx.prefix.len())?;
        let mut end = cursor.position;
        end.column += ctx.suffix;
        let x = editor.line(start.line)?.text.get(..start.column)?.chars().count();
        let replace = Cursor {
            position: end,
            selection: (start != end).then_some(start),
        };
        Some(Self {
            items,
            selected: 0,
            replace,
            x,
            pending,
            explicit,
        })
    }

    pub fn navigate(&mut self, next: bool) {
        let count = self.items.len().max(1);
        self.selected = (self.selected + if next { 1 } else { count - 1 }) % count;
    }

    pub fn has_items(&self) -> bool {
        !self.items.is_empty()
    }

    /// Use one ordinary editor edit for the replacement, preserving surrounding
    /// SQL, the editor's undo history and the normal file-change handling.
    pub fn accept(self, editor: &mut Content, index: Option<usize>) -> Option<(text_editor::Action, bool)> {
        let item = self.items.get(index.unwrap_or(self.selected))?;
        let mut insert = item.insert.clone();
        let Position { line, column } = self.replace.position;
        let current = editor.line(line)?;
        let tail = current.text.get(column..)?;
        let function = item.kind == Kind::Function && !tail.trim_start().starts_with('(');
        if function {
            insert.push_str("()");
        } else if self.replace.selection.is_none()
            && tail.starts_with(|c: char| c.is_alphabetic() || c == '_')
        {
            insert.push(' ');
        }
        editor.move_to(self.replace);
        Some((
            text_editor::Action::Edit(text_editor::Edit::Paste(Arc::new(insert))),
            function,
        ))
    }
}
