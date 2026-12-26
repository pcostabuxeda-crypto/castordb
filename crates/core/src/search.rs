//! Looks for a text in every column of a table.

use tokio::sync::mpsc;

use crate::browse::{contains, literal};
use crate::engine::{EngineHandle, Request};
use crate::{ColumnInfo, DbError, DriverKind, TableRef, Value};

/// Counts the rows of `table` that contain `text`, ignoring case, in each of
/// its `columns`. Returns the position and count of the columns that have it.
/// Dropping the future stops the query.
pub async fn count(
    engine: EngineHandle,
    kind: DriverKind,
    table: TableRef,
    columns: Vec<ColumnInfo>,
    text: String,
) -> Result<Vec<(usize, u64)>, DbError> {
    let positions: Vec<usize> = (0..columns.len())
        .filter(|&i| searchable(kind, &columns[i].data_type))
        .collect();
    if positions.is_empty() {
        return Ok(Vec::new());
    }
    let names: Vec<&str> = positions.iter().map(|&i| columns[i].name.as_str()).collect();
    let sql = sql(kind, &table, &names, &text).map_err(|error| DbError::InvalidConfig(error.into()))?;
    let (pages, mut rows) = mpsc::channel(1);
    engine
        .send(Request::Stream { sql, pages })
        .map_err(|_| DbError::NotConnected)?;
    let mut counts = Vec::new();
    while let Some(page) = rows.recv().await {
        counts.extend(page?.into_iter().flatten());
    }
    if counts.len() != positions.len() {
        return Err(DbError::Internal("the search returned no counts".into()));
    }
    let count = |value: &Value| match value {
        Value::Int(count) => u64::try_from(*count).ok(),
        other => other.preview(40).parse().ok(),
    };
    let mut found = Vec::new();
    for (position, value) in positions.into_iter().zip(&counts) {
        match count(value) {
            Some(0) => {}
            Some(count) => found.push((position, count)),
            None => return Err(DbError::Internal("the search returned an unknown count".into())),
        }
    }
    Ok(found)
}

/// One query per table, so that the server reads it only once.
fn sql(kind: DriverKind, table: &TableRef, columns: &[&str], text: &str) -> Result<String, &'static str> {
    let text = literal(kind, text)?;
    let count = match kind {
        DriverKind::SqlServer => "COUNT_BIG",
        _ => "COUNT",
    };
    let counts: Vec<String> = columns
        .iter()
        .map(|column| {
            let found = contains(kind, &kind.quote(column), &text);
            format!("{count}(CASE WHEN {found} THEN 1 END)")
        })
        .collect();
    Ok(format!(
        "SELECT {}\nFROM {}",
        counts.join(",\n  "),
        table.sql_name_for(kind)
    ))
}

/// Whether a column of this type has text to look into. One that the engine
/// cannot turn into text would make the whole table fail.
fn searchable(kind: DriverKind, data_type: &str) -> bool {
    let name = data_type.to_lowercase();
    let has = |parts: &[&str]| parts.iter().any(|part| name.contains(part));
    match kind {
        // A column holds any type of value there, whatever it declares.
        DriverKind::Sqlite | DriverKind::LibSql => true,
        DriverKind::DuckDb => !has(&["blob"]),
        DriverKind::Postgres => name != "bytea",
        DriverKind::MySql => !has(&[
            "blob",
            "binary",
            "geometry",
            "point",
            "linestring",
            "polygon",
            "vector",
        ]),
        DriverKind::SqlServer => !has(&[
            "binary",
            "image",
            "timestamp",
            "rowversion",
            "sql_variant",
            "geometry",
            "geography",
        ]),
        DriverKind::ClickHouse => !has(&["aggregatefunction"]),
        DriverKind::Oracle => !has(&[
            "blob", "bfile", "raw", "long", "xmltype", "json", "vector", "sdo_", "anydata",
        ]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_table_is_read_once_and_its_binary_columns_are_skipped() {
        let table = TableRef {
            schema: Some("crm".into()),
            name: "people".into(),
        };
        assert_eq!(
            sql(DriverKind::Postgres, &table, &["name", "e\"mail"], "O'Neil").unwrap(),
            "SELECT COUNT(CASE WHEN strpos(lower(CAST(\"name\" AS TEXT)), lower(E'O''Neil')) > 0 THEN 1 END),\n  \
             COUNT(CASE WHEN strpos(lower(CAST(\"e\"\"mail\" AS TEXT)), lower(E'O''Neil')) > 0 THEN 1 END)\n\
             FROM \"crm\".\"people\""
        );
        assert!(sql(DriverKind::SqlServer, &table, &["name"], "x")
            .unwrap()
            .contains("COUNT_BIG("));
        assert!(sql(DriverKind::Sqlite, &table, &["name"], "\0").is_err());
        for (kind, data_type, expected) in [
            (DriverKind::Sqlite, "BLOB", true),
            (DriverKind::Postgres, "bytea", false),
            (DriverKind::MySql, "varbinary(16)", false),
            (DriverKind::SqlServer, "timestamp", false),
            (DriverKind::SqlServer, "datetime2", true),
            (DriverKind::Oracle, "BINARY_DOUBLE", true),
            (DriverKind::Oracle, "LONG RAW", false),
            (DriverKind::Oracle, "TIMESTAMP(6)", true),
        ] {
            assert_eq!(searchable(kind, data_type), expected, "{kind:?} {data_type}");
        }
    }
}
