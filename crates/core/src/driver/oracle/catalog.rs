//! What Oracle's data dictionary says about tables and views.
//!
//! The large dictionary views are slow to join, so their rows meet here.

use std::collections::{HashMap, HashSet};

use oracledb::{Connection, ToDbValue};

use crate::activity::Running;
use crate::config::DriverKind;
use crate::error::DbError;
use crate::schema::{Builder, Schema};
use crate::structure::{self, Item, Structure};
use crate::types::{ColumnInfo, TableInfo, TableKind, TableRef};

const KIND: DriverKind = DriverKind::Oracle;

/// The user's own schema and those that Oracle did not install.
const VISIBLE: &str = "(owner = USER OR owner IN \
    (SELECT username FROM all_users WHERE oracle_maintained = 'N'))";

/// Leaves out the storage of nested tables, indexes and other objects.
const TABLES: &str = "nested = 'NO' AND secondary = 'N' AND dropped = 'NO' \
    AND (iot_type IS NULL OR iot_type = 'IOT')";

const COLUMNS: &str = "column_name, data_type, data_length, char_length, char_used, \
    data_precision, data_scale, data_type_owner, nullable";

type Cells = Vec<Option<String>>;

pub(super) fn rows(conn: &Connection, sql: &str, params: &[(&str, &str)]) -> Result<Vec<Cells>, DbError> {
    let params: Vec<(&str, &dyn ToDbValue)> = params
        .iter()
        .map(|(name, value)| (*name, value as &dyn ToDbValue))
        .collect();
    let statement = conn
        .statement(sql)?
        .fetch_array_size(1000)
        .prefetch_rows(1000)
        .build()?;
    statement
        .query_named(&params)?
        .map(|row| {
            let row = row?;
            Ok((0..row.columns().len())
                .map(|index| row.get(index))
                .collect::<Result<_, _>>()?)
        })
        .collect()
}

/// A cell that is only NULL for a name that Oracle does not have.
fn text(row: &Cells, index: usize) -> String {
    row.get(index).cloned().flatten().unwrap_or_default()
}

fn texts(rows: &[Cells], index: usize) -> Vec<String> {
    rows.iter().map(|row| text(row, index)).collect()
}

/// Groups rows that start with the name of their key, index or trigger.
fn by_name(rows: Vec<Cells>) -> Vec<(String, Vec<Cells>)> {
    structure::group(rows.into_iter().map(|row| (text(&row, 0), row)).collect())
}

fn table_ref(owner: String, name: String) -> TableRef {
    TableRef {
        schema: Some(owner),
        name,
    }
}

/// Tables without an owner are the user's own.
fn owner(conn: &Connection, table: &TableRef) -> Result<String, DbError> {
    match &table.schema {
        Some(schema) => Ok(schema.clone()),
        None => Ok(rows(conn, "SELECT USER FROM dual", &[])?
            .first()
            .map(|row| text(row, 0))
            .unwrap_or_default()),
    }
}

pub(super) fn running(conn: &Connection) -> Result<Vec<Running>, DbError> {
    // V$SQLSTATS keeps the first 1,000 characters of each statement in SQL_TEXT.
    let sql = "SELECT s.sid || ',' || s.serial#, s.username, s.service_name, \
           s.program || CASE WHEN s.machine IS NOT NULL THEN ' · ' || s.machine END, \
           TO_CHAR(ROUND(COALESCE((SYSDATE - s.sql_exec_start) * 86400, s.last_call_et))), \
           CASE WHEN s.blocking_session IS NOT NULL THEN 'Blocked by ' || s.blocking_session \
             WHEN s.state = 'WAITING' THEN s.event END, \
           (SELECT MAX(q.sql_text) FROM v$sqlstats q WHERE q.sql_id = s.sql_id) \
         FROM v$session s \
         WHERE s.type = 'USER' AND s.status = 'ACTIVE' AND s.sid <> SYS_CONTEXT('USERENV', 'SID') \
         ORDER BY COALESCE((SYSDATE - s.sql_exec_start) * 86400, s.last_call_et) DESC";
    Ok(rows(conn, sql, &[])?
        .iter()
        .map(|row| Running {
            id: text(row, 0),
            user: text(row, 1),
            database: text(row, 2),
            client: text(row, 3),
            seconds: text(row, 4).parse().unwrap_or_default(),
            state: text(row, 5),
            sql: text(row, 6),
        })
        .collect())
}

pub(super) fn tables(conn: &Connection) -> Result<Vec<TableInfo>, DbError> {
    let sql = format!(
        "SELECT owner, table_name, 'TABLE' FROM all_tables WHERE {VISIBLE} AND {TABLES} \
         UNION ALL SELECT owner, view_name, 'VIEW' FROM all_views WHERE {VISIBLE} \
         ORDER BY 1, 2"
    );
    Ok(rows(conn, &sql, &[])?
        .iter()
        .map(|row| TableInfo {
            table: table_ref(text(row, 0), text(row, 1)),
            kind: if text(row, 2) == "VIEW" {
                TableKind::View
            } else {
                TableKind::Table
            },
        })
        .collect())
}

pub(super) fn columns(conn: &Connection, table: &TableRef) -> Result<Vec<ColumnInfo>, DbError> {
    let owner = owner(conn, table)?;
    let params = [("o", owner.as_str()), ("t", table.name.as_str())];
    let key: HashSet<String> = rows(
        conn,
        "SELECT k.column_name FROM all_constraints c \
         JOIN all_cons_columns k ON k.owner = c.owner AND k.constraint_name = c.constraint_name \
         WHERE c.constraint_type = 'P' AND c.owner = :o AND c.table_name = :t",
        &params,
    )?
    .iter()
    .map(|row| text(row, 0))
    .collect();
    let sql = format!(
        "SELECT {COLUMNS} FROM all_tab_cols \
         WHERE owner = :o AND table_name = :t AND hidden_column = 'NO' ORDER BY column_id"
    );
    Ok(rows(conn, &sql, &params)?
        .iter()
        .map(|row| column(row, |name| key.contains(name)))
        .collect())
}

/// Reads [`COLUMNS`], which start the row.
fn column(row: &Cells, primary_key: impl Fn(&str) -> bool) -> ColumnInfo {
    let name = text(row, 0);
    ColumnInfo {
        primary_key: primary_key(&name),
        name,
        data_type: data_type(row),
        nullable: text(row, 8) == "Y",
    }
}

/// The type as CREATE TABLE takes it.
fn data_type(row: &Cells) -> String {
    let name = text(row, 1);
    let cell = |index: usize| row.get(index).and_then(Option::as_deref);
    match name.as_str() {
        "VARCHAR2" | "CHAR" if cell(4) == Some("C") => format!("{name}({} CHAR)", text(row, 3)),
        "VARCHAR2" | "CHAR" | "NVARCHAR2" | "NCHAR" => format!("{name}({})", text(row, 3)),
        "RAW" => format!("RAW({})", text(row, 2)),
        "FLOAT" => format!("FLOAT({})", text(row, 5)),
        "NUMBER" => match (cell(5), cell(6)) {
            (None, None) => name,
            (Some(precision), None | Some("0")) => format!("NUMBER({precision})"),
            (precision, scale) => format!("NUMBER({},{})", precision.unwrap_or("*"), scale.unwrap_or("0")),
        },
        _ => match cell(7) {
            None | Some("SYS" | "PUBLIC") => name,
            Some(owner) => format!("{}.{}", KIND.quote(owner), KIND.quote(&name)),
        },
    }
}

pub(super) fn schema(conn: &Connection) -> Result<Schema, DbError> {
    // Every key column of every table, by constraint and in order.
    let sql = format!(
        "SELECT owner, constraint_name, table_name, column_name FROM all_cons_columns \
         WHERE {VISIBLE} AND position IS NOT NULL ORDER BY owner, constraint_name, position"
    );
    let mut members: HashMap<(String, String), Vec<(String, String)>> = HashMap::new();
    for row in rows(conn, &sql, &[])? {
        members
            .entry((text(&row, 0), text(&row, 1)))
            .or_default()
            .push((text(&row, 2), text(&row, 3)));
    }
    let sql = format!(
        "SELECT owner, constraint_name, r_owner, r_constraint_name FROM all_constraints \
         WHERE {VISIBLE} AND constraint_type IN ('P', 'R') ORDER BY owner, constraint_name"
    );
    let (links, primary): (Vec<Cells>, Vec<Cells>) = rows(conn, &sql, &[])?
        .into_iter()
        .partition(|row| row.get(3).is_some_and(Option::is_some));
    let none = Vec::new();
    let key = |row: &Cells, first: usize| (text(row, first), text(row, first + 1));
    let primary: HashSet<(String, &str, &str)> = primary
        .iter()
        .flat_map(|row| {
            let members = members.get(&key(row, 0)).unwrap_or(&none);
            members
                .iter()
                .map(|(table, column)| (text(row, 0), table.as_str(), column.as_str()))
        })
        .collect();

    let mut builder = Builder::new(KIND);
    let sql = format!(
        "SELECT {COLUMNS}, owner, table_name FROM all_tab_cols \
         WHERE {VISIBLE} AND hidden_column = 'NO' AND (owner, table_name) IN \
           (SELECT owner, table_name FROM all_tables WHERE {VISIBLE} AND {TABLES}) \
         ORDER BY owner, table_name, column_id"
    );
    for row in rows(conn, &sql, &[])? {
        let (owner, table) = (text(&row, 9), text(&row, 10));
        let info = column(&row, |name| {
            primary.contains(&(owner.clone(), table.as_str(), name))
        });
        builder.column(table_ref(owner, table), info);
    }
    for row in &links {
        let from = members.get(&key(row, 0)).unwrap_or(&none);
        let to = members.get(&key(row, 2)).unwrap_or(&none);
        for ((table, column), (target, reference)) in from.iter().zip(to) {
            builder.link(
                format!("{}.{}", text(row, 0), text(row, 1)),
                table_ref(text(row, 0), table.clone()),
                column.clone(),
                table_ref(text(row, 2), target.clone()),
                reference.clone(),
            );
        }
    }
    Ok(builder.finish())
}

/// Written from the dictionary: `DBMS_METADATA` needs a role to read other
/// schemas and cannot run in a read-only session.
pub(super) fn structure(conn: &Connection, table: &TableRef) -> Result<Structure, DbError> {
    let owner = owner(conn, table)?;
    let params = [("o", owner.as_str()), ("t", table.name.as_str())];
    let target = table_ref(owner.clone(), table.name.clone()).sql_name_for(KIND);
    let quoted = |columns: &[String]| columns.iter().map(|c| KIND.quote(c)).collect::<Vec<_>>();
    let mut out = Structure::default();

    let sql = format!(
        "SELECT {COLUMNS}, virtual_column, data_default FROM all_tab_cols \
         WHERE owner = :o AND table_name = :t AND hidden_column = 'NO' ORDER BY column_id"
    );
    let columns = rows(conn, &sql, &params)?;
    if columns.is_empty() {
        return Err(structure::missing(table));
    }
    let view = rows(
        conn,
        "SELECT text FROM all_views WHERE owner = :o AND view_name = :t",
        &params,
    )?;
    let identities: HashMap<String, String> = rows(
        conn,
        "SELECT column_name, generation_type, identity_options FROM all_tab_identity_cols \
         WHERE owner = :o AND table_name = :t",
        &params,
    )?
    .iter()
    .map(|row| {
        // `START WITH: 1, INCREMENT BY: 1, MAX_VALUE: ...`
        let options = text(row, 2);
        let options: Vec<_> = options.split(", ").take(2).collect();
        let options = options.join(" ").replace(": ", " ");
        (
            text(row, 0),
            format!("GENERATED {} AS IDENTITY ({options})", text(row, 1)),
        )
    })
    .collect();
    let mut parts: Vec<String> = columns
        .iter()
        .map(|row| {
            let name = text(row, 0);
            let default = text(row, 10);
            let default = default.trim();
            let mut part = format!("{} {}", KIND.quote(&name), data_type(row));
            if let Some(identity) = identities.get(&name) {
                part = format!("{part} {identity}");
                // The rows keep their numbers, so the next one must follow the last.
                let kind = identity.split(" (").next().unwrap_or(identity);
                out.parts.after.push(format!(
                    "ALTER TABLE {target} MODIFY {} {kind} (START WITH LIMIT VALUE);",
                    KIND.quote(&name)
                ));
            } else if text(row, 9) == "YES" {
                out.parts.computed.push(name);
                part = format!("{part} GENERATED ALWAYS AS ({default}) VIRTUAL");
            } else if !default.is_empty() {
                part = format!("{part} DEFAULT {default}");
            }
            if text(row, 8) == "N" {
                part.push_str(" NOT NULL");
            }
            part
        })
        .collect();

    // Keys first, then links and checks. Names that Oracle made up stay out of the SQL.
    let constraint = |name: &str, generated: &str, body: &str| match generated {
        "GENERATED NAME" => body.to_owned(),
        _ => format!("CONSTRAINT {} {body}", KIND.quote(name)),
    };
    let keys = rows(
        conn,
        "SELECT c.constraint_name, c.constraint_type, c.generated, k.column_name \
         FROM all_constraints c \
         JOIN all_cons_columns k ON k.owner = c.owner AND k.constraint_name = c.constraint_name \
         WHERE c.owner = :o AND c.table_name = :t AND c.constraint_type IN ('P', 'U') \
         ORDER BY c.constraint_type, c.constraint_name, k.position",
        &params,
    )?;
    for (name, rows) in by_name(keys) {
        let key = match text(&rows[0], 1).as_str() {
            "P" => "PRIMARY KEY",
            _ => "UNIQUE",
        };
        let columns = texts(&rows, 3);
        let body = format!("{key} {}", structure::list(&quoted(&columns)));
        parts.push(constraint(&name, &text(&rows[0], 2), &body));
        out.keys.push(Item {
            name,
            detail: format!("{key} {}", structure::list(&columns)),
        });
    }
    let found = rows(
        conn,
        "SELECT c.constraint_name, c.generated, c.delete_rule, k.column_name, \
                r.owner, r.table_name, r.column_name \
         FROM all_constraints c \
         JOIN all_cons_columns k ON k.owner = c.owner AND k.constraint_name = c.constraint_name \
         JOIN all_cons_columns r ON r.owner = c.r_owner \
           AND r.constraint_name = c.r_constraint_name AND r.position = k.position \
         WHERE c.owner = :o AND c.table_name = :t AND c.constraint_type = 'R' \
         ORDER BY c.constraint_name, k.position",
        &params,
    )?;
    let mut links = Vec::new();
    for (name, rows) in by_name(found) {
        let (columns, references) = (texts(&rows, 3), texts(&rows, 6));
        let to = table_ref(text(&rows[0], 4), text(&rows[0], 5));
        let delete = text(&rows[0], 2);
        let link = |columns: &[String], to: &str, references: &[String]| {
            // Oracle has no ON UPDATE.
            structure::foreign_key(columns, to, references, "NO ACTION", &delete)
        };
        let body = link(&quoted(&columns), &to.sql_name_for(KIND), &quoted(&references));
        links.push(constraint(&name, &text(&rows[0], 1), &body));
        out.keys.push(Item {
            name,
            detail: link(&columns, &to.display_name(), &references),
        });
    }
    let checks = rows(
        conn,
        "SELECT constraint_name, generated, search_condition FROM all_constraints \
         WHERE owner = :o AND table_name = :t AND constraint_type = 'C' ORDER BY constraint_name",
        &params,
    )?;
    for row in &checks {
        let (generated, condition) = (text(row, 1), text(row, 2));
        // NOT NULL is already in its column.
        if generated == "GENERATED NAME" && condition.ends_with(" IS NOT NULL") {
            continue;
        }
        let body = format!("CHECK ({condition})");
        parts.push(constraint(&text(row, 0), &generated, &body));
    }

    match view.first() {
        Some(row) => {
            let columns = quoted(&texts(&columns, 0));
            out.push_table(&format!(
                "CREATE OR REPLACE VIEW {target} {} AS\n{}",
                structure::list(&columns),
                text(row, 0)
            ));
        }
        None => {
            let head = format!("CREATE TABLE {target}");
            let free: Vec<_> = parts
                .iter()
                .map(|part| {
                    part.replacen(
                        "GENERATED ALWAYS AS IDENTITY",
                        "GENERATED BY DEFAULT AS IDENTITY",
                        1,
                    )
                })
                .collect();
            out.parts.create = format!("{};", structure::create_table(&head, &free));
            out.parts.links = links
                .iter()
                .map(|link| format!("ALTER TABLE {target} ADD {link};"))
                .collect();
            parts.append(&mut links);
            out.push_sql(&structure::create_table(&head, &parts));
            out.rebuilt = true;
        }
    }
    indexes(conn, &params, &target, &mut out)?;
    triggers(conn, &params, &mut out)?;
    Ok(out)
}

fn indexes(
    conn: &Connection,
    params: &[(&str, &str)],
    target: &str,
    out: &mut Structure,
) -> Result<(), DbError> {
    let found = rows(
        conn,
        "SELECT i.index_name, i.owner, i.uniqueness, i.index_type, k.column_name, k.descend, \
                e.column_expression \
         FROM all_indexes i \
         JOIN all_ind_columns k ON k.index_owner = i.owner AND k.index_name = i.index_name \
         LEFT JOIN all_ind_expressions e ON e.index_owner = i.owner \
           AND e.index_name = i.index_name AND e.column_position = k.column_position \
         WHERE i.table_owner = :o AND i.table_name = :t AND NOT EXISTS ( \
           SELECT 1 FROM all_constraints c \
           WHERE c.owner = i.table_owner AND c.table_name = i.table_name \
             AND c.constraint_type IN ('P', 'U') AND c.index_name = i.index_name) \
         ORDER BY i.index_name, k.column_position",
        params,
    )?;
    for (name, rows) in by_name(found) {
        let body = |quote: bool| {
            let columns: Vec<String> = rows
                .iter()
                .map(|row| {
                    let descending = if text(row, 5) == "DESC" { " DESC" } else { "" };
                    let expression = text(row, 6);
                    // A descending column counts as an expression: its quoted name.
                    let column = if expression.is_empty() {
                        text(row, 4)
                    } else {
                        match expression.trim_matches('"') {
                            plain if !plain.contains('"') && expression.starts_with('"') => plain.to_owned(),
                            _ => return format!("{expression}{descending}"),
                        }
                    };
                    let column = if quote { KIND.quote(&column) } else { column };
                    format!("{column}{descending}")
                })
                .collect();
            structure::list(&columns)
        };
        let index = table_ref(text(&rows[0], 1), name.clone()).sql_name_for(KIND);
        let kind = text(&rows[0], 3);
        let kind = kind.trim_start_matches("FUNCTION-BASED ");
        let prefix = match kind {
            "NORMAL" if text(&rows[0], 2) == "UNIQUE" => "UNIQUE ",
            "NORMAL" => "",
            "BITMAP" => "BITMAP ",
            // Text and spatial indexes have a syntax of their own.
            _ => {
                out.push_note(&format!("{kind} index {index} is not included."));
                out.indexes.push(Item {
                    name,
                    detail: format!("{kind} {}", body(false)),
                });
                continue;
            }
        };
        out.push_index(&format!(
            "CREATE {prefix}INDEX {index} ON {target} {}",
            body(true)
        ));
        out.indexes.push(Item {
            name,
            detail: format!("{prefix}{}", body(false)),
        });
    }
    Ok(())
}

fn triggers(conn: &Connection, params: &[(&str, &str)], out: &mut Structure) -> Result<(), DbError> {
    let found = rows(
        conn,
        "SELECT t.trigger_name, t.trigger_type, t.triggering_event, s.text \
         FROM all_triggers t \
         LEFT JOIN all_source s ON s.owner = t.owner AND s.name = t.trigger_name AND s.type = 'TRIGGER' \
         WHERE t.table_owner = :o AND t.table_name = :t ORDER BY t.trigger_name, s.line",
        params,
    )?;
    for (name, rows) in by_name(found) {
        let source = texts(&rows, 3).concat();
        if source.is_empty() {
            out.push_note(&format!(
                "You have no access to the code of trigger {}.",
                KIND.quote(&name)
            ));
        } else {
            out.push_trigger(&format!("CREATE OR REPLACE {source}"));
            // PL/SQL ends with a line of its own.
            for sql in [Some(&mut out.sql), out.parts.triggers.last_mut()] {
                sql.into_iter().for_each(|sql| sql.push_str("\n/"));
            }
        }
        out.triggers.push(Item {
            name,
            detail: format!("{} {}", text(&rows[0], 1), text(&rows[0], 2)),
        });
    }
    Ok(())
}
