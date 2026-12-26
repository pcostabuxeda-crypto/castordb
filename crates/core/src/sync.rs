//! Writes the SQL that makes the second of two compared tables have the same
//! rows as the first. It only writes the script: nothing runs here.

use std::sync::atomic::AtomicU64;

use tokio::sync::mpsc;

use crate::convert::{fitting, Type};
use crate::diff::{self, Difference, Side};
use crate::engine::{EngineHandle, Request};
use crate::insert::{encode, Writer};
use crate::structure::Structure;
use crate::{edits, ColumnInfo, ColumnMeta, DbError, DriverKind, InsertInto, Row, TableRef, Value};

/// Most rows that one script changes.
pub const MAX_ROWS: usize = 10_000;
/// The editor stays quick below this.
const MAX_BYTES: usize = 4 * 1024 * 1024;

/// Which rows of the second table the script changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Changes {
    /// Adds the rows that only the first table has.
    pub insert: bool,
    /// Gives the changed rows the values of the first table.
    pub update: bool,
    /// Removes the rows that only the second table has.
    pub delete: bool,
}

/// Compares the tables again and writes the script. `key` and `read` are those
/// of [`diff::compare`].
pub async fn script(
    sides: &[Side; 2],
    key: &[usize],
    changes: Changes,
    read: &AtomicU64,
) -> Result<String, DbError> {
    let target = &sides[1];
    if target.kind == DriverKind::ClickHouse && (changes.update || changes.delete) {
        return Err(DbError::Edit(edits::NO_CLICKHOUSE_EDITS));
    }
    let structure = structure(&target.engine, &target.table).await?;
    let mut report = diff::compare_all(sides, key, read, |report| {
        let rows = [
            (changes.insert, report.only[0]),
            (changes.update, report.changed),
            (changes.delete, report.only[1]),
        ];
        let rows: u64 = rows
            .iter()
            .filter(|(wanted, _)| *wanted)
            .map(|(_, rows)| rows)
            .sum();
        if rows > MAX_ROWS as u64 {
            return Err(DbError::InvalidConfig(format!(
                "{rows} rows are different, and a script changes {MAX_ROWS} at most. Choose only one kind \
                 of change, or empty the table and use Copy tables."
            )));
        }
        Ok(MAX_ROWS)
    })
    .await?;
    report
        .differences
        .retain(|difference| match (&difference.before, &difference.after) {
            (Some(_), Some(_)) => changes.update,
            (Some(_), None) => changes.insert,
            _ => changes.delete,
        });
    let script = write(sides, key, &report.differences, &structure)?;
    if script.len() > MAX_BYTES {
        return Err(DbError::InvalidConfig(format!(
            "The script would have {} MB, too much for the editor. Choose only one kind of change, or empty the \
             table and use Copy tables.",
            script.len() / (1024 * 1024)
        )));
    }
    Ok(script)
}

pub(crate) async fn structure(engine: &EngineHandle, table: &TableRef) -> Result<Structure, DbError> {
    let (reply, mut structure) = mpsc::channel(1);
    let table = table.clone();
    let request = Request::ReadStructure { table, reply };
    engine.send(request).map_err(|_| DbError::NotConnected)?;
    structure.recv().await.ok_or(DbError::NotConnected)?
}

fn write(
    sides: &[Side; 2],
    key: &[usize],
    differences: &[Difference],
    structure: &Structure,
) -> Result<String, DbError> {
    let [source, target] = sides;
    let kind = target.kind;
    let table = target.table.sql_name_for(kind);
    let computed = |at: usize| structure.parts.computed.contains(&target.columns[at].name);
    let columns: Vec<_> = (0..target.columns.len()).filter(|&at| !computed(at)).collect();
    // The value of the first table as the second one takes it.
    let value = |row: &Row, at: usize| {
        let (from, to) = (&source.columns[at], &target.columns[at]);
        match fitting((source.kind, &from.data_type), (kind, &to.data_type)) {
            None => Ok(row[at].clone()),
            Some(fit) => fit
                .value(kind, row[at].clone())
                .map_err(|why| DbError::InvalidConfig(format!("Column {}: {why}.", to.name))),
        }
    };
    let matching = |row: &Row| -> Result<String, DbError> {
        let parts = key.iter().map(|&at| matches(kind, &target.columns[at], &row[at]));
        Ok(parts.collect::<Result<Vec<_>, _>>()?.join(" AND "))
    };

    let (mut deletes, mut updates, mut inserts) = (Vec::new(), Vec::new(), Vec::new());
    for difference in differences {
        match (&difference.before, &difference.after) {
            (None, Some(after)) => {
                deletes.push(format!("DELETE FROM {table} WHERE {};\n", matching(after)?));
            }
            (Some(before), Some(after)) => {
                let changed = difference.changed.iter().filter(|&&at| !computed(at));
                let sets = changed.map(|&at| {
                    let new = encode(kind, &value(before, at)?)?;
                    Ok(format!("{} = {new}", kind.quote(&target.columns[at].name)))
                });
                let sets = sets.collect::<Result<Vec<_>, DbError>>()?.join(", ");
                if !sets.is_empty() {
                    updates.push(format!("UPDATE {table} SET {sets} WHERE {};\n", matching(after)?));
                }
            }
            (Some(before), None) => {
                let row = columns.iter().map(|&at| value(before, at));
                inserts.push(row.collect::<Result<Row, _>>()?);
            }
            (None, None) => {}
        }
    }

    let one_line = |name: String| name.replace(['\n', '\r'], " ");
    let mut out = format!(
        "-- Gives {} the rows of {}: {} to remove, {} to change, {} to add.\n",
        one_line(target.table.display_name()),
        one_line(source.table.display_name()),
        deletes.len(),
        updates.len(),
        inserts.len()
    );
    if deletes.len() + updates.len() + inserts.len() == 0 {
        return Ok(out);
    }
    out.push_str(start(kind));
    for (title, statements) in [("Remove", &deletes), ("Change", &updates)] {
        if !statements.is_empty() {
            out.push_str(&format!("\n-- {title}\n{}", statements.concat()));
        }
    }
    if !inserts.is_empty() {
        let names = columns.iter().map(|&at| ColumnMeta {
            name: target.columns[at].name.clone(),
            type_name: String::new(),
        });
        let into = InsertInto {
            kind,
            table: target.table.clone(),
        };
        let mut writer = Writer::new(&into, &names.collect::<Vec<_>>(), Vec::new()).with_identity();
        writer.rows(&inserts)?;
        let text =
            String::from_utf8(writer.finish()?).map_err(|error| DbError::Internal(error.to_string()))?;
        out.push_str(&format!("\n-- Add\n{text}"));
        // The next automatic number of PostgreSQL must follow the new rows.
        let counters = structure.parts.after.iter();
        for counter in counters.filter(|statement| statement.starts_with("SELECT setval(")) {
            out.push_str(&format!("{counter}\n"));
        }
    }
    out.push_str(end(kind));
    Ok(out)
}

/// The condition that finds a row by one column, able to use its index.
fn matches(kind: DriverKind, column: &ColumnInfo, value: &Value) -> Result<String, DbError> {
    let name = kind.quote(&column.name);
    if value.is_null() {
        return Ok(format!("{name} IS NULL"));
    }
    let data_type = Type::of(kind, &column.data_type);
    if data_type == Type::Real || !edits::comparable(kind, &column.data_type) {
        return Err(DbError::InvalidConfig(format!(
            "A script cannot find rows by {}, because of its type, {}. Match the rows by other columns.",
            column.name, column.data_type
        )));
    }
    let old = encode(kind, value)?;
    let is_text = matches!(data_type, Type::Text(_)) && matches!(value, Value::Text(_));
    Ok(match kind {
        DriverKind::Sqlite | DriverKind::LibSql => format!("{name} COLLATE BINARY IS {old}"),
        // These can take `a` and `A` for the same text.
        DriverKind::MySql if is_text => {
            format!("{name} = {old} AND CONVERT({name} USING utf8mb4) COLLATE utf8mb4_bin = {old}")
        }
        DriverKind::SqlServer if is_text => {
            format!("{name} = {old} AND {name} COLLATE Latin1_General_100_BIN2 = {old}")
        }
        DriverKind::Postgres if column.data_type.eq_ignore_ascii_case("citext") => {
            format!("{name} = {old} AND {name}::text = {old}")
        }
        _ => format!("{name} = {old}"),
    })
}

/// All or nothing, where the engine can.
pub(crate) fn start(kind: DriverKind) -> &'static str {
    match kind {
        DriverKind::Sqlite | DriverKind::LibSql => "BEGIN;\nPRAGMA defer_foreign_keys = ON;\n",
        DriverKind::Postgres => "BEGIN;\n",
        DriverKind::DuckDb => "BEGIN TRANSACTION;\n",
        DriverKind::MySql => "START TRANSACTION;\n",
        DriverKind::SqlServer => "SET XACT_ABORT ON;\nBEGIN TRANSACTION;\n",
        // It opens a transaction by itself.
        DriverKind::Oracle | DriverKind::ClickHouse => "",
    }
}

pub(crate) fn end(kind: DriverKind) -> &'static str {
    match kind {
        DriverKind::ClickHouse => "",
        _ => "\nCOMMIT;\n",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{engine, ConnectionConfig};

    #[test]
    fn rows_are_found_exactly_or_not_at_all() {
        let find = |kind, data_type: &str, value: Value| {
            let column = ColumnInfo {
                name: "k".into(),
                data_type: data_type.into(),
                nullable: true,
                primary_key: false,
            };
            matches(kind, &column, &value)
        };
        let text = || Value::Text("O'Neil".into());
        for (kind, data_type, value, expected) in [
            (DriverKind::Postgres, "text", text(), "\"k\" = 'O''Neil'"),
            (
                DriverKind::Postgres,
                "citext",
                text(),
                "\"k\" = 'O''Neil' AND \"k\"::text = 'O''Neil'",
            ),
            (
                DriverKind::MySql,
                "varchar(9)",
                text(),
                "`k` = 'O''Neil' AND CONVERT(`k` USING utf8mb4) COLLATE utf8mb4_bin = 'O''Neil'",
            ),
            (DriverKind::MySql, "int", Value::Int(7), "`k` = 7"),
            (DriverKind::MySql, "int", Value::Null, "`k` IS NULL"),
        ] {
            assert_eq!(find(kind, data_type, value).unwrap(), expected);
        }
        assert!(find(DriverKind::MySql, "float", Value::Float(0.1)).is_err());
        assert!(find(DriverKind::Oracle, "CLOB", text()).is_err());
        assert!(find(DriverKind::SqlServer, "xml", text()).is_err());
    }

    #[tokio::test]
    async fn leaves_out_generated_columns_and_refuses_too_many_rows() {
        let dir = tempfile::tempdir().unwrap();
        let mut sides = Vec::new();
        for (name, rows) in [
            ("a.db", "INSERT INTO t(id, n) VALUES (1, 1), (2, 5), (3, NULL)"),
            ("b.db", "INSERT INTO t(id, n) VALUES (1, 1), (2, 2), (4, 4)"),
        ] {
            let path = dir.path().join(name);
            std::fs::File::create(&path).unwrap();
            let (engine, mut events) = engine::spawn(100);
            engine
                .send(Request::Connect(ConnectionConfig::Sqlite { path }))
                .unwrap();
            while !matches!(events.recv().await.unwrap(), engine::Event::Connected { .. }) {}
            let (pages, mut done) = mpsc::channel(1);
            let sql = format!("CREATE TABLE t(id INTEGER PRIMARY KEY, n INT, twice INT AS (n * 2)); {rows}");
            engine.send(Request::Stream { sql, pages }).unwrap();
            while let Some(page) = done.recv().await {
                page.unwrap();
            }
            let columns = ["id", "n", "twice"].map(|name| ColumnInfo {
                name: name.into(),
                data_type: "INT".into(),
                nullable: true,
                primary_key: name == "id",
            });
            sides.push(Side {
                engine,
                kind: DriverKind::Sqlite,
                table: TableRef {
                    schema: None,
                    name: "t".into(),
                },
                columns: columns.into(),
            });
        }
        let sides = <[Side; 2]>::try_from(sides).unwrap();
        let all = Changes {
            insert: true,
            update: true,
            delete: true,
        };
        let read = AtomicU64::new(0);
        assert_eq!(
            script(&sides, &[0], all, &read).await.unwrap(),
            "-- Gives t the rows of t: 1 to remove, 1 to change, 1 to add.\n\
             BEGIN;\nPRAGMA defer_foreign_keys = ON;\n\
             \n-- Remove\nDELETE FROM \"t\" WHERE \"id\" COLLATE BINARY IS 4;\n\
             \n-- Change\nUPDATE \"t\" SET \"n\" = 5 WHERE \"id\" COLLATE BINARY IS 2;\n\
             \n-- Add\nINSERT INTO \"t\" (\"id\", \"n\") VALUES\n  (3, NULL);\n\
             \nCOMMIT;\n"
        );
        let (pages, mut done) = mpsc::channel(1);
        let sql = "INSERT INTO t(id) WITH RECURSIVE r(i) AS (SELECT 5 UNION ALL SELECT i + 1 FROM r WHERE i < 10010) \
                   SELECT i FROM r";
        let request = Request::Stream {
            sql: sql.into(),
            pages,
        };
        sides[1].engine.send(request).unwrap();
        while let Some(page) = done.recv().await {
            page.unwrap();
        }
        let error = script(&sides, &[0], all, &read).await.unwrap_err();
        assert!(error.to_string().contains("10009 rows are different"), "{error}");
        let no_deletes = Changes { delete: false, ..all };
        assert!(script(&sides, &[0], no_deletes, &read).await.is_ok());
    }
}
