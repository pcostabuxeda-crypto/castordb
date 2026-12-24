//! Build a frozen SQL preview from a table snapshot. The driver executes those
//! same statements, never SQL supplied by the editor or the review widget.

use std::{collections::BTreeMap, fmt};

use crate::browse::literal;
use crate::{ColumnInfo, DatabaseDriver, DbError, DriverKind, Row, TableKind, TableRef, Value};

pub(crate) const NO_CLICKHOUSE_EDITS: &str =
    "CastorDB does not edit ClickHouse rows: it has no transactions, and several rows can share a primary key.";

/// Missing fields keep their old value on updates and their default on inserts.
pub type Fields = BTreeMap<usize, Value>;

pub enum Change<'a> {
    Insert(&'a Fields),
    Update(&'a Row, &'a Fields),
    Delete(&'a Row),
}

pub struct EditPlan {
    kind: DriverKind,
    table: TableRef,
    columns: Vec<ColumnInfo>,
    statements: Vec<String>,
}

impl fmt::Debug for EditPlan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EditPlan")
            .field("count", &self.statements.len())
            .finish_non_exhaustive()
    }
}

impl EditPlan {
    pub fn new<'a>(
        kind: DriverKind,
        table: &TableRef,
        columns: &[ColumnInfo],
        changes: impl IntoIterator<Item = Change<'a>>,
    ) -> Result<Self, DbError> {
        if !columns.iter().any(|c| c.primary_key) {
            return Err(DbError::Edit("A primary key is required to edit this table."));
        }
        let target = match (kind, &table.schema) {
            (DriverKind::Sqlite, None) => format!("main.{}", table.sql_name()),
            (DriverKind::DuckDb | DriverKind::Postgres | DriverKind::SqlServer, Some(_))
            | (DriverKind::MySql, _) => table.sql_name_for(kind),
            (DriverKind::ClickHouse, _) => return Err(DbError::Edit(NO_CLICKHOUSE_EDITS)),
            _ => return Err(DbError::Edit("Invalid table schema.")),
        };
        if target.contains('\0') || columns.iter().any(|c| c.name.contains('\0')) {
            return Err(DbError::Edit("Invalid identifier."));
        }
        let mut statements = Vec::new();
        for change in changes {
            let statement = match change {
                Change::Insert(fields) if fields.is_empty() && kind == DriverKind::MySql => {
                    format!("INSERT INTO {target} () VALUES ()")
                }
                Change::Insert(fields) if fields.is_empty() => format!("INSERT INTO {target} DEFAULT VALUES"),
                Change::Insert(fields) => {
                    let (names, values): (Vec<_>, Vec<_>) =
                        assignments(kind, columns, fields, true)?.into_iter().unzip();
                    format!(
                        "INSERT INTO {target} ({}) VALUES ({})",
                        names.join(", "),
                        values.join(", ")
                    )
                }
                Change::Update(original, fields) => {
                    if fields.is_empty() {
                        return Err(DbError::Edit("Nothing to update."));
                    }
                    let sets = assignments(kind, columns, fields, false)?
                        .into_iter()
                        .map(|(name, value)| format!("{name} = {value}"))
                        .collect::<Vec<_>>();
                    let predicate = guard(kind, columns, original)?;
                    format!("UPDATE {target} SET {}\nWHERE {predicate}", sets.join(", "))
                }
                Change::Delete(original) => {
                    let predicate = guard(kind, columns, original)?;
                    format!("DELETE FROM {target}\nWHERE {predicate}")
                }
            };
            statements.push(statement);
        }
        if statements.is_empty() {
            return Err(DbError::Edit("No pending changes."));
        }
        Ok(Self {
            kind,
            table: table.clone(),
            columns: columns.to_vec(),
            statements,
        })
    }

    pub fn statements(&self) -> &[String] {
        &self.statements
    }

    pub(crate) async fn validate(&self, driver: &dyn DatabaseDriver) -> Result<(), DbError> {
        if driver.kind() != self.kind
            || !driver
                .list_tables()
                .await?
                .iter()
                .any(|t| t.table == self.table && t.kind == TableKind::Table)
            || driver.list_columns(&self.table).await? != self.columns
        {
            return Err(DbError::Edit(
                "The table definition changed. Reopen the table and review your changes.",
            ));
        }
        Ok(())
    }
}

pub(crate) fn check_count(affected: u64) -> Result<(), DbError> {
    if affected != 1 {
        return Err(DbError::Edit(
            "Expected one affected row. Data may have changed. Reload the table and try again.",
        ));
    }
    Ok(())
}

fn assignments(
    kind: DriverKind,
    columns: &[ColumnInfo],
    fields: &Fields,
    inserting: bool,
) -> Result<Vec<(String, String)>, DbError> {
    fields
        .iter()
        .map(|(&index, value)| {
            let column = columns.get(index).ok_or(DbError::Edit("Unknown column."))?;
            if !inserting && column.primary_key {
                return Err(DbError::Edit("Existing primary keys are read-only."));
            }
            Ok((kind.quote(&column.name), encode(kind, value)?))
        })
        .collect()
}

// Include every original field to detect concurrent changes, not just missing keys.
fn guard(kind: DriverKind, columns: &[ColumnInfo], row: &Row) -> Result<String, DbError> {
    if row.len() != columns.len() {
        return Err(DbError::Edit("The row does not match the table."));
    }
    let mut clauses = Vec::new();
    for (column, value) in columns.iter().zip(row) {
        let name = kind.quote(&column.name);
        // These SQL Server types have no equality operator; the key still matches.
        let incomparable = ["text", "ntext", "image", "xml", "geography", "geometry"];
        if kind == DriverKind::SqlServer
            && incomparable.contains(&column.data_type.to_ascii_lowercase().as_str())
        {
            continue;
        }
        if value.is_null() {
            if column.primary_key {
                return Err(DbError::Edit("Rows with NULL primary keys are read-only."));
            }
            clauses.push(format!("{name} IS NULL"));
            continue;
        }
        let old = encode(kind, value)?;
        clauses.push(match (kind, value) {
            (DriverKind::MySql, Value::Text(_) | Value::Bytes(_)) => {
                format!("CAST({name} AS BINARY) = CAST({old} AS BINARY)")
            }
            (DriverKind::MySql, _) => format!("{name} = {old}"),
            (DriverKind::Sqlite, _) => format!("{name} COLLATE BINARY IS {old}"),
            // Types such as json lack an equality operator. The simple query
            // protocol returned their server-side text representation.
            (DriverKind::Postgres, Value::Text(_)) => format!(r#"{name}::text COLLATE "C" = {old}"#),
            (DriverKind::Postgres, _) => format!("{name} = {old}"),
            // The literal converts to the column's type, so dates and decimals compare as values.
            (DriverKind::DuckDb | DriverKind::SqlServer | DriverKind::ClickHouse, _) => {
                format!("{name} = {old}")
            }
        });
    }
    Ok(clauses.join("\n  AND "))
}

pub(crate) fn encode(kind: DriverKind, value: &Value) -> Result<String, DbError> {
    Ok(match value {
        Value::Null => "NULL".into(),
        Value::Text(s) => literal(kind, s).map_err(|_| DbError::Edit("Cell values cannot contain NUL."))?,
        Value::Bool(v) if kind == DriverKind::SqlServer => u8::from(*v).to_string(),
        Value::Bool(v) => v.to_string(),
        Value::Int(v) => v.to_string(),
        Value::Float(v) if v.is_finite() => format!("{v:?}"),
        Value::Float(_) => return Err(DbError::Edit("Non-finite numbers are unsupported.")),
        Value::Bytes(_) => {
            let hex = value.to_text();
            let digits = &hex[2..];
            match kind {
                DriverKind::Sqlite | DriverKind::MySql => format!("X'{digits}'"),
                DriverKind::DuckDb => format!("from_hex('{digits}')"),
                DriverKind::Postgres => format!("decode('{digits}', 'hex')"),
                DriverKind::SqlServer => format!("0x{digits}"),
                DriverKind::ClickHouse => format!("unhex('{digits}')"),
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn composite_keys_identifiers_and_invalid_inputs() {
        let table = TableRef {
            name: "order\"items".into(),
            schema: None,
        };
        let mut columns = ["key", "partition", "item\"name"].map(|name| ColumnInfo {
            name: name.into(),
            data_type: "TEXT".into(),
            nullable: false,
            primary_key: name != "item\"name",
        });
        let row = vec![Value::Int(1), Value::Text("A".into()), Value::Null];
        let fields = Fields::from([(2, Value::Text("one's".into()))]);
        let build = |columns: &[ColumnInfo], row: &Row, fields: &Fields| {
            EditPlan::new(DriverKind::Sqlite, &table, columns, [Change::Update(row, fields)])
        };
        let plan = build(&columns, &row, &fields).unwrap();
        assert_eq!(plan.statements()[0], "UPDATE main.\"order\"\"items\" SET \"item\"\"name\" = 'one''s'\nWHERE \"key\" COLLATE BINARY IS 1\n  AND \"partition\" COLLATE BINARY IS 'A'\n  AND \"item\"\"name\" IS NULL");
        assert!(build(&columns, &row, &Fields::from([(0, Value::Int(3))])).is_err());
        assert!(build(&columns, &row, &Fields::from([(2, Value::Text("a\0b".into()))])).is_err());
        assert!(build(&columns, &vec![Value::Int(1), Value::Null, Value::Null], &fields).is_err());
        assert!(build(&columns, &vec![], &fields).is_err());
        columns.iter_mut().for_each(|c| c.primary_key = false);
        assert!(build(&columns, &row, &fields).is_err());
    }
}
