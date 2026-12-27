//! Rows as `INSERT` statements, to copy or export them to another database.

use std::io::Write;

use crate::export::unique_names;
use crate::{edits, ColumnMeta, DbError, DriverKind, Row, TableRef, Value};

/// Rows per statement. SQL Server accepts at most 1,000.
const MAX_ROWS: usize = 500;
/// A longer statement ends early, so big values stay below MySQL's packet limit.
const MAX_BYTES: usize = 256 * 1024;

/// The table that receives the rows, and the SQL dialect of its database.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InsertInto {
    pub kind: DriverKind,
    pub table: TableRef,
}

impl InsertInto {
    /// Every row, in as few statements as the limits allow.
    pub fn statements(&self, columns: &[ColumnMeta], rows: &[Row]) -> Result<String, DbError> {
        let mut writer = Writer::new(self, columns, Vec::new());
        writer.rows(rows)?;
        String::from_utf8(writer.finish()?).map_err(|error| DbError::Internal(error.to_string()))
    }
}

pub(crate) struct Writer<W> {
    out: W,
    kind: DriverKind,
    head: String,
    /// The table and its quoted column names, for [`Writer::identity`].
    target: (String, Vec<String>),
    started: bool,
    /// Rows and bytes in the open statement.
    open: (usize, usize),
    max_rows: usize,
}

impl<W: Write> Writer<W> {
    pub fn new(into: &InsertInto, columns: &[ColumnMeta], out: W) -> Self {
        let table = into.table.sql_name_for(into.kind);
        let names = unique_names(columns);
        let quoted: Vec<_> = names.iter().map(|name| into.kind.quote(name)).collect();
        Self {
            out,
            kind: into.kind,
            head: format!("INSERT INTO {table} ({}) VALUES\n", quoted.join(", ")),
            target: (table, names),
            started: false,
            open: (0, 0),
            // Before version 23, Oracle takes one row per statement.
            max_rows: if into.kind == DriverKind::Oracle {
                1
            } else {
                MAX_ROWS
            },
        }
    }

    /// PostgreSQL refuses values for some automatic columns unless asked.
    pub fn with_identity(mut self) -> Self {
        if self.kind == DriverKind::Postgres {
            self.head = self
                .head
                .replacen(") VALUES\n", ") OVERRIDING SYSTEM VALUE VALUES\n", 1);
        }
        self
    }

    pub fn rows(&mut self, rows: &[Row]) -> Result<(), DbError> {
        for row in rows {
            if !self.started {
                self.started = true;
                self.identity("ON")?;
                if self.kind == DriverKind::Oracle {
                    // Other tools read dates and decimals the way their computer writes them.
                    writeln!(self.out, "{};", crate::driver::oracle::SESSION)?;
                }
            }
            let values = row
                .iter()
                .map(|value| encode(self.kind, value))
                .collect::<Result<Vec<_>, _>>()?
                .join(", ");
            let (count, bytes) = self.open;
            let separator = if count == 0 {
                self.head.as_str()
            } else if count == self.max_rows || bytes + values.len() > MAX_BYTES {
                self.open = (0, 0);
                self.out.write_all(b";\n")?;
                self.head.as_str()
            } else {
                ",\n"
            };
            write!(self.out, "{separator}  ({values})")?;
            self.open.0 += 1;
            self.open.1 += values.len();
        }
        Ok(())
    }

    pub fn finish(mut self) -> Result<W, DbError> {
        if self.started {
            self.out.write_all(b";\n")?;
            self.identity("OFF")?;
        }
        self.out.flush()?;
        Ok(self.out)
    }

    /// SQL Server refuses values for an `IDENTITY` column unless asked. Only
    /// the target database knows whether one of these columns is such a column.
    fn identity(&mut self, state: &str) -> Result<(), DbError> {
        if self.kind == DriverKind::SqlServer {
            let (table, names) = &self.target;
            let text = |name: &str| format!("N'{}'", name.replace('\'', "''"));
            let names: Vec<_> = names.iter().map(|name| text(name)).collect();
            writeln!(
                self.out,
                "IF EXISTS (SELECT 1 FROM sys.identity_columns WHERE object_id = OBJECT_ID({}) AND name IN ({}))\n  \
                 SET IDENTITY_INSERT {table} {state};",
                text(table),
                names.join(", ")
            )?;
        }
        Ok(())
    }
}

impl Writer<Vec<u8>> {
    /// What is written so far, to store it elsewhere.
    pub fn take(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.out)
    }
}

pub(crate) fn encode(kind: DriverKind, value: &Value) -> Result<String, DbError> {
    match value {
        // Easier to read than the escaped forms, and safe in every dialect and mode.
        Value::Text(text)
            if !matches!(kind, DriverKind::SqlServer | DriverKind::Oracle)
                && !text.contains(['\\', '\0']) =>
        {
            Ok(format!("'{}'", text.replace('\'', "''")))
        }
        Value::Float(number) if !number.is_finite() => non_finite(kind, *number),
        value => edits::encode(kind, value),
    }
}

fn non_finite(kind: DriverKind, number: f64) -> Result<String, DbError> {
    let text = match (number.is_nan(), number > 0.0) {
        (true, _) => "NaN",
        (_, true) => "Infinity",
        _ => "-Infinity",
    };
    Ok(match kind {
        DriverKind::Postgres | DriverKind::DuckDb => format!("'{text}'"),
        DriverKind::ClickHouse => text.replace("Infinity", "inf").replace("NaN", "nan"),
        kind if kind.is_sqlite() && !number.is_nan() => text.replace("Infinity", "9e999"),
        // SQLite itself stores NaN as NULL.
        DriverKind::Sqlite | DriverKind::LibSql => "NULL".into(),
        DriverKind::Oracle => format!(
            "{}BINARY_DOUBLE_{}",
            if number < 0.0 { "-" } else { "" },
            if number.is_nan() { "NAN" } else { "INFINITY" }
        ),
        DriverKind::MySql | DriverKind::SqlServer => {
            return Err(DbError::Edit(
                "MySQL and SQL Server cannot store NaN or infinite numbers.",
            ))
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn into(kind: DriverKind) -> InsertInto {
        InsertInto {
            kind,
            table: TableRef {
                schema: None,
                name: "or\"der".into(),
            },
        }
    }

    fn columns(names: &[&str]) -> Vec<ColumnMeta> {
        names
            .iter()
            .map(|name| ColumnMeta {
                name: (*name).into(),
                type_name: String::new(),
            })
            .collect()
    }

    #[test]
    fn values_are_written_in_each_dialect() {
        let row = [
            Value::Null,
            Value::Bool(true),
            Value::Float(0.5),
            Value::Text("O'Neil".into()),
            Value::Text("a\\b".into()),
            Value::Bytes(vec![0xca, 0xfe]),
        ];
        for (kind, expected) in [
            (DriverKind::Sqlite, r"NULL, true, 0.5, 'O''Neil', 'a\b', X'cafe'"),
            (
                DriverKind::Postgres,
                r"NULL, true, 0.5, 'O''Neil', E'a\\b', decode('cafe', 'hex')",
            ),
            (
                DriverKind::MySql,
                "NULL, true, 0.5, 'O''Neil', CONVERT(X'615c62' USING utf8mb4), X'cafe'",
            ),
            (DriverKind::SqlServer, r"NULL, 1, 0.5, N'O''Neil', N'a\b', 0xcafe"),
            (
                DriverKind::ClickHouse,
                r"NULL, true, 0.5, 'O''Neil', 'a\\b', unhex('cafe')",
            ),
            (
                DriverKind::Oracle,
                r"NULL, 1, 0.5d, 'O''Neil', 'a\b', HEXTORAW('cafe')",
            ),
        ] {
            let values: Vec<_> = row.iter().map(|value| encode(kind, value).unwrap()).collect();
            assert_eq!(values.join(", "), expected, "{kind}");
        }
        assert_eq!(
            encode(DriverKind::Postgres, &Value::Float(f64::NAN)).unwrap(),
            "'NaN'"
        );
        assert!(encode(DriverKind::MySql, &Value::Float(f64::INFINITY)).is_err());
    }

    #[test]
    fn long_results_are_split_into_statements() {
        let columns = columns(&["id", "id"]);
        let rows: Vec<Row> = (0..MAX_ROWS as i64 + 1)
            .map(|id| vec![Value::Int(id), Value::Null])
            .collect();
        let sql = into(DriverKind::Postgres).statements(&columns, &rows).unwrap();
        let head = r#"INSERT INTO "or""der" ("id", "id_2") VALUES"#;
        assert!(sql.starts_with(&format!("{head}\n  (0, NULL),\n  (1, NULL),\n")));
        assert!(sql.ends_with(&format!("  (499, NULL);\n{head}\n  (500, NULL);\n")));

        let wide = vec![vec![Value::Text("x".repeat(MAX_BYTES / 2 + 1)), Value::Null]; 3];
        let sql = into(DriverKind::Postgres).statements(&columns, &wide).unwrap();
        assert_eq!(sql.matches(head).count(), 3);
        assert_eq!(into(DriverKind::SqlServer).statements(&columns, &[]).unwrap(), "");
    }
}
