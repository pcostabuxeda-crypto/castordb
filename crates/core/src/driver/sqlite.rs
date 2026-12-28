pub(super) mod catalog;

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
use crate::query::{self, PageSender, QueryCursor, QueryOptions, RowCodec};
use crate::structure::Structure;
use crate::transaction::{Session, State, SAVEPOINT};
use crate::types::{quote_identifier, ColumnInfo, Row, TableInfo, TableRef, Value};

/// One per open query tab plus headroom for introspection.
const MAX_CONNECTIONS: u32 = 8;
const ACQUIRE_TIMEOUT: Duration = Duration::from_secs(10);

const CODEC: RowCodec<Sqlite> = RowCodec {
    kind: DriverKind::Sqlite,
    decode_row,
    rows_affected,
    describe: true,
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
        let mut conn = self.pool.acquire().await?;
        Ok(catalog::tables(&rows(&mut conn, catalog::TABLES, None).await?))
    }

    async fn list_columns(&self, table: &TableRef) -> Result<Vec<ColumnInfo>, DbError> {
        let mut conn = self.pool.acquire().await?;
        let found = rows(&mut conn, catalog::COLUMNS, Some(&table.name)).await?;
        Ok(found.iter().map(|row| catalog::column(row, 0)).collect())
    }

    async fn schema(&self) -> Result<crate::schema::Schema, DbError> {
        let mut tx = self.pool.begin().await?;
        let columns = rows(&mut tx, catalog::ALL_COLUMNS, None).await?;
        let links = rows(&mut tx, catalog::LINKS, None).await?;
        tx.commit().await?;
        Ok(catalog::schema(self.kind(), &columns, &links))
    }

    async fn structure(&self, table: &TableRef) -> Result<Structure, DbError> {
        let mut tx = self.pool.begin().await?;
        let mut found = Vec::new();
        for sql in catalog::STRUCTURE {
            found.push(rows(&mut tx, sql, Some(&table.name)).await?);
        }
        tx.commit().await?;
        catalog::structure(table, &found)
    }

    async fn begin(&self) -> Result<Box<dyn Session>, DbError> {
        if self.read_only {
            return Err(DbError::ReadOnly);
        }
        let mut conn = self.pool.acquire().await?.detach();
        sqlx::raw_sql("BEGIN").execute(&mut conn).await?;
        Ok(Box::new(Open(conn)))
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
                let result =
                    query::run_query::<Sqlite>(&mut conn, sql, page_size, &tx, &cancel, &CODEC).await;
                query::end_failed(&mut conn, &result).await;
                result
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

/// Runs one of the queries of [`catalog`], with the name of a table as `?1`.
/// The connection of an open transaction.
struct Open(SqliteConnection);

impl Open {
    async fn command(&mut self, sql: String) -> Result<(), DbError> {
        // Only fixed commands reach this.
        sqlx::raw_sql(AssertSqlSafe(sql)).execute(&mut self.0).await?;
        Ok(())
    }
}

#[async_trait]
impl Session for Open {
    async fn run(
        &mut self,
        sql: &str,
        page_size: usize,
        pages: &PageSender,
        cancel: &CancellationToken,
    ) -> Result<(), DbError> {
        self.command(format!("SAVEPOINT {SAVEPOINT}")).await?;
        query::run_query::<Sqlite>(&mut self.0, sql, page_size, pages, cancel, &CODEC).await
    }

    async fn settle(&mut self, keep: bool) -> State {
        let undo = if keep {
            String::new()
        } else {
            format!("ROLLBACK TO {SAVEPOINT}; ")
        };
        // Without a transaction there is no savepoint either.
        match self.command(format!("{undo}RELEASE {SAVEPOINT}")).await {
            Ok(()) => State::Open,
            Err(_) => State::Over,
        }
    }

    async fn end(&mut self, commit: bool) -> Result<(), DbError> {
        self.command(if commit { "COMMIT" } else { "ROLLBACK" }.into())
            .await
    }

    /// A commit fails while others read the file, or on a broken foreign key.
    async fn is_open(&mut self) -> bool {
        // Transactions do not nest.
        self.command("BEGIN".into()).await.is_err()
    }
}

async fn rows(
    conn: &mut SqliteConnection,
    sql: &'static str,
    table: Option<&str>,
) -> Result<Vec<Row>, DbError> {
    let mut query = sqlx::query(sql);
    if let Some(table) = table {
        query = query.bind(table);
    }
    query.fetch_all(conn).await?.iter().map(decode_row).collect()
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
