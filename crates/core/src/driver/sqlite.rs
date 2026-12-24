use std::path::Path;
use std::time::Duration;

use async_trait::async_trait;
use sqlx::sqlite::{
    SqliteConnectOptions, SqliteConnection, SqlitePool, SqlitePoolOptions, SqliteQueryResult, SqliteRow,
};
use sqlx::{AssertSqlSafe, Row as _, SqlSafeStr, Sqlite, TypeInfo, ValueRef};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::DatabaseDriver;
use crate::config::DriverKind;
use crate::error::DbError;
use crate::import::{self, ImportBatch, Next};
use crate::query::{self, QueryCursor, QueryOptions, RowCodec};
use crate::structure::{self, Item, Structure};
use crate::types::{quote_identifier, ColumnInfo, Row, TableInfo, TableKind, TableRef, Value};

/// One per open query tab plus headroom for introspection.
const MAX_CONNECTIONS: u32 = 8;
const ACQUIRE_TIMEOUT: Duration = Duration::from_secs(10);

const CODEC: RowCodec<Sqlite> = RowCodec {
    decode_row,
    rows_affected,
};

/// Driver for local SQLite files.
pub struct SqliteDriver {
    pool: SqlitePool,
    label: String,
    read_only: bool,
}

impl SqliteDriver {
    /// Opens an existing SQLite file. The journal mode is left untouched so
    /// that opening a database never changes it on disk.
    pub async fn open(path: &Path) -> Result<Self, DbError> {
        Self::open_with_access(path, false).await
    }

    pub(super) async fn open_with_access(path: &Path, read_only: bool) -> Result<Self, DbError> {
        if !tokio::fs::try_exists(path).await? {
            return Err(DbError::FileNotFound(path.to_path_buf()));
        }
        let mut options = SqliteConnectOptions::new()
            .filename(path)
            .read_only(read_only)
            .create_if_missing(false);
        if read_only {
            options = options.pragma("query_only", "ON");
        }
        let pool = SqlitePoolOptions::new()
            .max_connections(MAX_CONNECTIONS)
            .acquire_timeout(ACQUIRE_TIMEOUT)
            .connect_with(options)
            .await?;
        let label = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string());
        Ok(Self {
            pool,
            label,
            read_only,
        })
    }
}

#[async_trait]
impl DatabaseDriver for SqliteDriver {
    async fn explain(&self, sql: &str) -> Result<Vec<crate::plan::Step>, DbError> {
        let command = crate::plan::command(self.kind(), sql)?;
        let rows = sqlx::query(AssertSqlSafe(command))
            .persistent(false)
            .fetch_all(&self.pool)
            .await?;
        let mut steps = Vec::with_capacity(rows.len());
        for row in rows {
            steps.push((row.try_get(0)?, row.try_get(1)?, row.try_get(3)?));
        }
        Ok(crate::plan::sqlite(steps))
    }

    fn kind(&self) -> DriverKind {
        DriverKind::Sqlite
    }

    fn is_read_only(&self) -> bool {
        self.read_only
    }

    fn label(&self) -> &str {
        &self.label
    }

    async fn list_tables(&self) -> Result<Vec<TableInfo>, DbError> {
        let rows = sqlx::query(
            "SELECT name, type FROM sqlite_master \
             WHERE type IN ('table', 'view') AND name NOT LIKE 'sqlite_%' \
             ORDER BY name COLLATE NOCASE",
        )
        .fetch_all(&self.pool)
        .await?;

        rows.iter()
            .map(|row| {
                let name: String = row.try_get_unchecked(0)?;
                let kind: String = row.try_get_unchecked(1)?;
                Ok(TableInfo {
                    table: TableRef { schema: None, name },
                    kind: if kind == "view" {
                        TableKind::View
                    } else {
                        TableKind::Table
                    },
                })
            })
            .collect()
    }

    async fn list_columns(&self, table: &TableRef) -> Result<Vec<ColumnInfo>, DbError> {
        let rows =
            sqlx::query(r#"SELECT name, type, "notnull", pk FROM pragma_table_xinfo(?1) WHERE hidden != 1"#)
                .bind(&table.name)
                .fetch_all(&self.pool)
                .await?;

        rows.iter()
            .map(|row| {
                let not_null: i64 = row.try_get_unchecked(2)?;
                let pk_position: i64 = row.try_get_unchecked(3)?;
                Ok(ColumnInfo {
                    name: row.try_get_unchecked(0)?,
                    data_type: row.try_get_unchecked(1)?,
                    nullable: not_null == 0,
                    primary_key: pk_position > 0,
                })
            })
            .collect()
    }

    async fn schema(&self) -> Result<crate::schema::Schema, DbError> {
        let mut builder = crate::schema::Builder::new(self.kind());
        let table = |name| TableRef { schema: None, name };
        let mut tx = self.pool.begin().await?;
        let columns = sqlx::query(
            r#"
            SELECT t.name, c.name, c.type, c."notnull", c.pk
            FROM main.sqlite_master t CROSS JOIN pragma_table_xinfo(t.name, 'main') c
            WHERE t.type = 'table' AND t.name NOT GLOB 'sqlite_*' AND c.hidden != 1
            ORDER BY t.name COLLATE NOCASE, c.cid"#,
        )
        .fetch_all(&mut *tx)
        .await?;
        for row in columns {
            builder.column(
                table(row.try_get_unchecked(0)?),
                ColumnInfo {
                    name: row.try_get_unchecked(1)?,
                    data_type: row.try_get_unchecked(2)?,
                    nullable: row.try_get_unchecked::<i64, _>(3)? == 0,
                    primary_key: row.try_get_unchecked::<i64, _>(4)? > 0,
                },
            );
        }
        // REFERENCES parent without a column list uses the parent's PK order.
        let links = sqlx::query(
            r#"
            SELECT t.name, f."from", f."table", COALESCE(f."to", (
                SELECT p.name FROM pragma_table_info(f."table", 'main') p
                WHERE p.pk = f.seq + 1)), f.id
            FROM main.sqlite_master t CROSS JOIN pragma_foreign_key_list(t.name, 'main') f
            WHERE t.type = 'table' AND t.name NOT GLOB 'sqlite_*'
            ORDER BY t.name, f.id, f.seq"#,
        )
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        for row in links {
            builder.link(
                row.try_get_unchecked::<i64, _>(4)?.to_string(),
                table(row.try_get_unchecked(0)?),
                row.try_get_unchecked(1)?,
                table(row.try_get_unchecked(2)?),
                // Without a matching key column the pair, and so its key, is dropped.
                row.try_get_unchecked::<Option<String>, _>(3)?.unwrap_or_default(),
            );
        }
        Ok(builder.finish())
    }

    async fn structure(&self, table: &TableRef) -> Result<Structure, DbError> {
        let mut out = Structure::default();
        let mut tx = self.pool.begin().await?;
        let objects = sqlx::query(
            "SELECT type, name, COALESCE(sql, '') FROM main.sqlite_master
             WHERE tbl_name = ?1 COLLATE NOCASE
             ORDER BY type NOT IN ('table', 'view'), type, name",
        )
        .bind(&table.name)
        .fetch_all(&mut *tx)
        .await?;
        if objects.is_empty() {
            return Err(structure::missing(table));
        }
        for row in &objects {
            let kind: String = row.try_get_unchecked(0)?;
            let sql: String = row.try_get_unchecked(2)?;
            out.push_sql(&sql);
            if kind == "trigger" {
                let name: String = row.try_get_unchecked(1)?;
                out.triggers.push(Item {
                    detail: structure::trigger_event(&sql, &name),
                    name,
                });
            }
        }
        let primary: Vec<String> =
            sqlx::query_scalar("SELECT name FROM pragma_table_xinfo(?1, 'main') WHERE pk > 0 ORDER BY pk")
                .bind(&table.name)
                .fetch_all(&mut *tx)
                .await?;
        if !primary.is_empty() {
            out.keys.push(Item {
                name: String::new(),
                detail: format!("PRIMARY KEY {}", structure::list(&primary)),
            });
        }
        let indexes = sqlx::query(
            r#"SELECT l.name, l."unique", l.origin, l.partial,
                      COALESCE(x.name, 'expression') || CASE x."desc" WHEN 1 THEN ' DESC' ELSE '' END
               FROM pragma_index_list(?1, 'main') l CROSS JOIN pragma_index_xinfo(l.name, 'main') x
               WHERE x.key = 1 AND l.origin != 'pk' ORDER BY l.name, x.seqno"#,
        )
        .bind(&table.name)
        .fetch_all(&mut *tx)
        .await?;
        let indexes = indexes
            .iter()
            .map(|row| Ok((row.try_get_unchecked::<String, _>(0)?, row)))
            .collect::<Result<Vec<_>, sqlx::Error>>()?;
        for (name, rows) in structure::group(indexes) {
            let columns = rows
                .iter()
                .map(|row| row.try_get_unchecked(4))
                .collect::<Result<Vec<String>, _>>()?;
            let unique = rows[0].try_get_unchecked::<i64, _>(1)? != 0;
            let mut detail = structure::list(&columns);
            if unique {
                detail = format!("UNIQUE {detail}");
            }
            if rows[0].try_get_unchecked::<i64, _>(3)? != 0 {
                detail.push_str(" partial");
            }
            // SQLite names the index of a UNIQUE constraint itself.
            if rows[0].try_get_unchecked::<String, _>(2)? == "u" {
                out.keys.push(Item {
                    name: String::new(),
                    detail,
                });
            } else {
                out.indexes.push(Item { name, detail });
            }
        }
        let links = sqlx::query(
            r#"SELECT CAST(id AS TEXT), "from", "table", "to", on_update, on_delete
               FROM pragma_foreign_key_list(?1, 'main') ORDER BY id DESC, seq"#,
        )
        .bind(&table.name)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        let links = links
            .iter()
            .map(|row| Ok((row.try_get_unchecked::<String, _>(0)?, row)))
            .collect::<Result<Vec<_>, sqlx::Error>>()?;
        for (_, rows) in structure::group(links) {
            let columns = rows
                .iter()
                .map(|row| row.try_get_unchecked(1))
                .collect::<Result<Vec<String>, _>>()?;
            let references = rows
                .iter()
                .filter_map(|row| row.try_get_unchecked::<Option<String>, _>(3).transpose())
                .collect::<Result<Vec<_>, _>>()?;
            out.keys.push(Item {
                name: String::new(),
                detail: structure::foreign_key(
                    &columns,
                    &rows[0].try_get_unchecked::<String, _>(2)?,
                    &references,
                    &rows[0].try_get_unchecked::<String, _>(4)?,
                    &rows[0].try_get_unchecked::<String, _>(5)?,
                ),
            });
        }
        Ok(out)
    }

    async fn apply_edits(&self, plan: &crate::edits::EditPlan) -> Result<(), DbError> {
        if self.read_only {
            return Err(DbError::ReadOnly);
        }
        plan.validate(self).await?;
        let mut tx = self.pool.begin().await?;
        for statement in plan.statements() {
            // Only EditPlan can construct these quoted, single-statement queries.
            let result = sqlx::query(sqlx::AssertSqlSafe(statement.clone()))
                .persistent(false)
                .execute(&mut *tx)
                .await?;
            crate::edits::check_count(result.rows_affected())?;
        }
        tx.commit().await?;
        Ok(())
    }

    fn execute(&self, sql: String, options: QueryOptions) -> QueryCursor {
        let (tx, cursor) = QueryCursor::channel(options.cancel.clone());
        let pool = self.pool.clone();
        let read_only = self.read_only;
        tokio::spawn(async move {
            let QueryOptions { page_size, cancel } = options;
            let result = async {
                let sql = if read_only {
                    crate::sql::read_only_statement(DriverKind::Sqlite, &sql)?
                } else {
                    &sql
                };
                let mut conn = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => return Err(DbError::Cancelled),
                    conn = pool.acquire() => conn.map_err(DbError::from)?,
                };
                // Dropping the row stream stops SQLite between two rows. A single
                // long `step` (e.g. a huge sort) runs to completion in the worker
                // thread, but its rows are discarded.
                query::run_query::<Sqlite>(&mut conn, sql, page_size, &tx, &cancel, &CODEC).await
            }
            .await;
            query::report_failure(&tx, result).await;
        });
        cursor
    }

    async fn import(
        &self,
        setup: Option<String>,
        table: &TableRef,
        columns: &[String],
        mut rows: mpsc::Receiver<ImportBatch>,
        cancel: &CancellationToken,
    ) -> Result<u64, DbError> {
        if self.read_only {
            return Err(DbError::ReadOnly);
        }
        let mut tx = self.pool.begin().await?;
        match insert_all(&mut tx, setup, table, columns, &mut rows, cancel).await {
            Ok(written) => {
                tx.commit().await?;
                Ok(written)
            }
            Err(error) => {
                // The import error matters more than a failed rollback.
                let _ = tx.rollback().await;
                Err(error)
            }
        }
    }

    async fn close(&self) {
        self.pool.close().await;
    }
}

/// One prepared `INSERT` per row: SQLite is fast inside a transaction and
/// the values keep their parsed types.
async fn insert_all(
    conn: &mut SqliteConnection,
    setup: Option<String>,
    table: &TableRef,
    columns: &[String],
    rows: &mut mpsc::Receiver<ImportBatch>,
    cancel: &CancellationToken,
) -> Result<u64, DbError> {
    if let Some(setup) = setup {
        // Names in `setup` are quoted with `quote_identifier`.
        sqlx::query(AssertSqlSafe(setup)).execute(&mut *conn).await?;
    }
    let names: Vec<String> = columns.iter().map(|name| quote_identifier(name)).collect();
    let placeholders: Vec<String> = (1..=columns.len()).map(|n| format!("?{n}")).collect();
    let sql = format!(
        "INSERT INTO {} ({}) VALUES ({})",
        table.sql_name(),
        names.join(", "),
        placeholders.join(", ")
    );
    // Table and column names are quoted; values are bound.
    let sql = AssertSqlSafe(sql).into_sql_str();
    let mut written = 0;
    loop {
        match import::recv_batch(rows, cancel).await? {
            Next::Rows(batch) => {
                for row in batch {
                    let query = row
                        .into_iter()
                        .fold(sqlx::query(sql.clone()), |query, value| match value {
                            Value::Null => query.bind(None::<String>),
                            Value::Bool(b) => query.bind(b),
                            Value::Int(i) => query.bind(i),
                            Value::Float(f) => query.bind(f),
                            Value::Text(text) => query.bind(text),
                            Value::Bytes(bytes) => query.bind(bytes),
                        });
                    query.execute(&mut *conn).await?;
                    written += 1;
                }
            }
            Next::Commit => return Ok(written),
        }
    }
}

/// SQLite is dynamically typed: decode each value by its *storage class*,
/// not by the declared column type.
fn decode_row(row: &SqliteRow) -> Result<Row, DbError> {
    (0..row.len()).map(|index| decode_value(row, index)).collect()
}

fn decode_value(row: &SqliteRow, index: usize) -> Result<Value, DbError> {
    let raw = row.try_get_raw(index)?;
    if raw.is_null() {
        return Ok(Value::Null);
    }
    let storage = StorageClass::of(raw.type_info().name());
    let value = match storage {
        StorageClass::Integer => Value::Int(row.try_get_unchecked(index)?),
        StorageClass::Real => Value::Float(row.try_get_unchecked(index)?),
        StorageClass::Blob => Value::Bytes(row.try_get_unchecked(index)?),
        StorageClass::Text => Value::Text(row.try_get_unchecked(index)?),
    };
    Ok(value)
}

fn rows_affected(result: &SqliteQueryResult) -> u64 {
    result.rows_affected()
}

enum StorageClass {
    Integer,
    Real,
    Text,
    Blob,
}

impl StorageClass {
    fn of(type_name: &str) -> Self {
        match type_name {
            "INTEGER" | "BOOLEAN" => Self::Integer,
            "REAL" | "NUMERIC" => Self::Real,
            "BLOB" => Self::Blob,
            _ => Self::Text,
        }
    }
}
