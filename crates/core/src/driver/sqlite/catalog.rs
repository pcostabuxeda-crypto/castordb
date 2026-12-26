//! What SQLite says about its tables, for local files and libSQL servers.
//!
//! Each driver runs these queries its own way and reads the rows here.

use crate::config::DriverKind;
use crate::error::DbError;
use crate::schema::{Builder, Schema};
use crate::structure::{self, Item, Structure};
use crate::types::{ColumnInfo, Row, TableInfo, TableKind, TableRef, Value};

pub(crate) const TABLES: &str = "SELECT name, type FROM sqlite_master
    WHERE type IN ('table', 'view') AND name NOT LIKE 'sqlite_%'
    ORDER BY name COLLATE NOCASE";

pub(crate) const COLUMNS: &str =
    r#"SELECT name, type, "notnull", pk FROM pragma_table_xinfo(?1) WHERE hidden != 1"#;

pub(crate) const ALL_COLUMNS: &str = r#"SELECT t.name, c.name, c.type, c."notnull", c.pk
    FROM main.sqlite_master t CROSS JOIN pragma_table_xinfo(t.name, 'main') c
    WHERE t.type = 'table' AND t.name NOT GLOB 'sqlite_*' AND c.hidden != 1
    ORDER BY t.name COLLATE NOCASE, c.cid"#;

/// REFERENCES parent without a column list uses the parent's PK order.
pub(crate) const LINKS: &str = r#"SELECT t.name, f."from", f."table", COALESCE(f."to", (
        SELECT p.name FROM pragma_table_info(f."table", 'main') p
        WHERE p.pk = f.seq + 1)), CAST(f.id AS TEXT)
    FROM main.sqlite_master t CROSS JOIN pragma_foreign_key_list(t.name, 'main') f
    WHERE t.type = 'table' AND t.name NOT GLOB 'sqlite_*'
    ORDER BY t.name, f.id, f.seq"#;

/// Objects, primary key, indexes and foreign keys, in the order [`structure`] wants them.
pub(crate) const STRUCTURE: [&str; 5] = [
    "SELECT type, name, COALESCE(sql, '') FROM main.sqlite_master
     WHERE tbl_name = ?1 COLLATE NOCASE
     ORDER BY type NOT IN ('table', 'view'), type, name",
    "SELECT name FROM pragma_table_xinfo(?1, 'main') WHERE pk > 0 ORDER BY pk",
    r#"SELECT l.name, l."unique", l.origin, l.partial,
              COALESCE(x.name, 'expression') || CASE x."desc" WHEN 1 THEN ' DESC' ELSE '' END
       FROM pragma_index_list(?1, 'main') l CROSS JOIN pragma_index_xinfo(l.name, 'main') x
       WHERE x.key = 1 AND l.origin != 'pk' ORDER BY l.name, x.seqno"#,
    r#"SELECT CAST(id AS TEXT), "from", "table", "to", on_update, on_delete
       FROM pragma_foreign_key_list(?1, 'main') ORDER BY id DESC, seq"#,
    // Generated columns, then a row without a name if a virtual table owns this one.
    "SELECT name FROM pragma_table_xinfo(?1, 'main') WHERE hidden IN (2, 3)
     UNION ALL SELECT NULL FROM pragma_table_list
     WHERE schema = 'main' AND name = ?1 COLLATE NOCASE AND type = 'shadow'",
];

fn text(row: &Row, index: usize) -> String {
    match row.get(index) {
        Some(value) => value.to_text().into_owned(),
        None => String::new(),
    }
}

/// Neighbouring rows with the same first column.
fn by_first(rows: &[Row]) -> Vec<(String, Vec<&Row>)> {
    structure::group(rows.iter().map(|row| (text(row, 0), row)).collect())
}

fn flag(row: &Row, index: usize) -> bool {
    matches!(row.get(index), Some(Value::Int(number)) if *number != 0)
}

fn table_ref(name: String) -> TableRef {
    TableRef { schema: None, name }
}

pub(crate) fn tables(rows: &[Row]) -> Vec<TableInfo> {
    rows.iter()
        .map(|row| TableInfo {
            table: table_ref(text(row, 0)),
            kind: if text(row, 1) == "view" {
                TableKind::View
            } else {
                TableKind::Table
            },
        })
        .collect()
}

/// Reads name, type, "not null" and place in the key, from column `at` on.
pub(crate) fn column(row: &Row, at: usize) -> ColumnInfo {
    ColumnInfo {
        name: text(row, at),
        data_type: text(row, at + 1),
        nullable: !flag(row, at + 2),
        primary_key: flag(row, at + 3),
    }
}

pub(crate) fn schema(kind: DriverKind, columns: &[Row], links: &[Row]) -> Schema {
    let mut builder = Builder::new(kind);
    for row in columns {
        builder.column(table_ref(text(row, 0)), column(row, 1));
    }
    for row in links {
        builder.link(
            text(row, 4),
            table_ref(text(row, 0)),
            text(row, 1),
            table_ref(text(row, 2)),
            // Without a matching key column the pair, and so its key, is dropped.
            text(row, 3),
        );
    }
    builder.finish()
}

/// `found` holds the rows of each query in [`STRUCTURE`].
pub(crate) fn structure(table: &TableRef, found: &[Vec<Row>]) -> Result<Structure, DbError> {
    let [objects, primary, indexes, links, computed] = found else {
        return Err(DbError::Internal("incomplete table structure".into()));
    };
    if objects.is_empty() {
        return Err(structure::missing(table));
    }
    let mut out = Structure::default();
    for row in objects {
        let sql = text(row, 2);
        match text(row, 0).as_str() {
            "trigger" => {
                out.push_trigger(&sql);
                let name = text(row, 1);
                out.triggers.push(Item {
                    detail: structure::trigger_event(&sql, &name),
                    name,
                });
            }
            // Indexes that belong to a key have no SQL.
            "index" if sql.is_empty() => {}
            "index" => out.push_index(&sql),
            _ => out.push_table(&sql),
        }
    }
    for row in computed {
        match row.first() {
            Some(Value::Null) | None => out.parts.create.clear(),
            Some(name) => out.parts.computed.push(name.to_text().into_owned()),
        }
    }
    let texts = |rows: &[&Row], index| rows.iter().map(|row| text(row, index)).collect::<Vec<_>>();
    if !primary.is_empty() {
        let columns = texts(&primary.iter().collect::<Vec<_>>(), 0);
        out.keys.push(Item {
            name: String::new(),
            detail: format!("PRIMARY KEY {}", structure::list(&columns)),
        });
    }
    for (name, rows) in by_first(indexes) {
        let mut detail = structure::list(&texts(&rows, 4));
        if flag(rows[0], 1) {
            detail = format!("UNIQUE {detail}");
        }
        if flag(rows[0], 3) {
            detail.push_str(" partial");
        }
        // SQLite names the index of a UNIQUE constraint itself.
        if text(rows[0], 2) == "u" {
            out.keys.push(Item {
                name: String::new(),
                detail,
            });
        } else {
            out.indexes.push(Item { name, detail });
        }
    }
    for (_, rows) in by_first(links) {
        let mut references = texts(&rows, 3);
        // NULL when the key names no columns.
        references.retain(|name| !name.is_empty());
        out.keys.push(Item {
            name: String::new(),
            detail: structure::foreign_key(
                &texts(&rows, 1),
                &text(rows[0], 2),
                &references,
                &text(rows[0], 4),
                &text(rows[0], 5),
            ),
        });
    }
    Ok(out)
}
