//! MySQL and MariaDB driver.
//!
//! One database per session: the explorer, previews and schema tools only see
//! the database named in the connection, so its tables carry no schema.
//! Read-only pools mark every session `TRANSACTION READ ONLY`, and protected
//! queries are also prepared on the server first, which rejects batches.
//! Cancellation stops reading and runs `KILL QUERY` from another connection.

use std::time::Duration;

use async_trait::async_trait;
use sqlx::mysql::{
    MySql, MySqlConnectOptions, MySqlConnection, MySqlDatabaseError, MySqlPool, MySqlPoolOptions,
    MySqlQueryResult, MySqlRow, MySqlSslMode,
};
use sqlx::{AssertSqlSafe, Connection as _, Row as _, TypeInfo, ValueRef};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::{tls, DatabaseDriver};
use crate::activity::{Running, MAX_SQL};
use crate::config::{DriverKind, MySqlConfig, SslMode};
use crate::error::DbError;
use crate::import::{self, ImportBatch, Next};
use crate::params::without_delimiters;
use crate::query::{self, PageSender, QueryCursor, QueryOptions, RowCodec};
use crate::structure::{self, Item, Structure};
use crate::transaction::{self, Session, State, SAVEPOINT};
use crate::types::{ColumnInfo, Row, TableInfo, TableKind, TableRef, Value};

/// One per open query tab plus headroom for introspection.
const MAX_CONNECTIONS: u32 = 8;
const ACQUIRE_TIMEOUT: Duration = Duration::from_secs(10);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

const CODEC: RowCodec<MySql> = RowCodec {
    kind: DriverKind::MySql,
    decode_row,
    rows_affected,
    describe: true,
};

/// Driver for MySQL 8 and MariaDB 10.6+ servers.
pub struct MySqlDriver {
    pool: MySqlPool,
    label: String,
    read_only: bool,
}

impl MySqlDriver {
    pub async fn connect(config: &MySqlConfig) -> Result<Self, DbError> {
        Self::connect_with_access(config, false, None).await
    }

    pub(super) async fn connect_with_access(
        config: &MySqlConfig,
        read_only: bool,
        tunnel: Option<u16>,
    ) -> Result<Self, DbError> {
        let mut options = MySqlConnectOptions::new()
            .host(&config.host)
            .port(config.port)
            .username(&config.user)
            .database(&config.database)
            .charset("utf8mb4")
            .ssl_mode(match config.ssl_mode {
                SslMode::Disable => MySqlSslMode::Disabled,
                SslMode::Prefer => MySqlSslMode::Preferred,
                SslMode::Require => MySqlSslMode::Required,
                SslMode::VerifyFull => MySqlSslMode::VerifyIdentity,
            });
        if let Some(port) = tunnel {
            options = options
                .host("127.0.0.1")
                .port(port)
                .tls_sni_servername(&config.host);
        }
        if let Some(pem) = tls::ca_bundle(config.ssl_mode, config.ca_file.as_deref()).await? {
            options = options.ssl_ca_from_pem(pem);
        }
        if let Some(password) = &config.password {
            options = options.password(password);
        }

        // Open one connection up front: a pool would hide "access denied" or
        // "unknown database" behind a generic timeout.
        let probe = tokio::time::timeout(CONNECT_TIMEOUT, MySqlConnection::connect_with(&options))
            .await
            .map_err(|_| DbError::ConnectTimeout(CONNECT_TIMEOUT.as_secs()))??;
        let _ = probe.close().await;

        let mut pool = MySqlPoolOptions::new()
            .max_connections(MAX_CONNECTIONS)
            .acquire_timeout(ACQUIRE_TIMEOUT);
        if read_only {
            // Every statement on these sessions, autocommitted or not, is read-only.
            pool = pool.after_connect(|conn, _| {
                Box::pin(async move {
                    sqlx::query("SET SESSION TRANSACTION READ ONLY")
                        .execute(conn)
                        .await?;
                    Ok(())
                })
            });
        }
        Ok(Self {
            pool: pool.connect_lazy_with(options),
            label: config.label(),
            read_only,
        })
    }
}

/// A trigger keeps the SQL mode it was created with, which can change its meaning.
fn own_mode(mode: &str, body: &str) -> String {
    let body = body.trim().trim_end_matches(';');
    let body = if body.contains(';') {
        // MySQL's own client would end the trigger at its first `;`.
        format!("DELIMITER $$\n{body} $$\nDELIMITER ;")
    } else {
        format!("{body};")
    };
    format!("SET SESSION sql_mode = '{mode}';\n{body}")
}

/// Takes the foreign keys out of the result of `SHOW CREATE TABLE`, which
/// writes each one in a line of its own, after the columns and the other keys.
fn without_links(create: &str, table: &str) -> (String, Vec<String>) {
    let (mut lines, mut links) = (Vec::new(), Vec::new());
    for line in create.lines() {
        let part = line.trim_start().trim_end_matches(',');
        if line.starts_with("  CONSTRAINT `") && part.contains("` FOREIGN KEY (`") {
            links.push(format!("ALTER TABLE {table} ADD {part};"));
        } else {
            lines.push(line);
        }
    }
    let mut create = lines.join("\n");
    if !links.is_empty() {
        create = create.replacen(",\n)", "\n)", 1);
    }
    (create, links)
}

#[async_trait]
impl DatabaseDriver for MySqlDriver {
    fn kind(&self) -> DriverKind {
        DriverKind::MySql
    }

    fn is_read_only(&self) -> bool {
        self.read_only
    }

    fn label(&self) -> &str {
        &self.label
    }

    async fn running_queries(&self) -> Result<Vec<Running>, DbError> {
        let rows = sqlx::query(AssertSqlSafe(format!(
            "SELECT CAST(ID AS CHAR), CAST(COALESCE(USER, '') AS CHAR), CAST(COALESCE(DB, '') AS CHAR), \
               CAST(COALESCE(HOST, '') AS CHAR), CAST(TIME AS CHAR), CAST(COALESCE(STATE, '') AS CHAR), \
               CAST(LEFT(INFO, {MAX_SQL}) AS CHAR) \
             FROM information_schema.PROCESSLIST \
             WHERE INFO IS NOT NULL AND COMMAND <> 'Sleep' AND ID <> CONNECTION_ID() \
             ORDER BY TIME DESC, ID"
        )))
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(|row| {
                Ok(Running {
                    id: row.try_get(0)?,
                    user: row.try_get(1)?,
                    database: row.try_get(2)?,
                    client: row.try_get(3)?,
                    seconds: row.try_get::<String, _>(4)?.parse().unwrap_or_default(),
                    state: row.try_get(5)?,
                    sql: row.try_get(6)?,
                })
            })
            .collect()
    }

    async fn stop_query(&self, id: &str) -> Result<(), DbError> {
        let id: u64 = id.parse().map_err(|_| DbError::Finished)?;
        sqlx::query(AssertSqlSafe(format!("KILL QUERY {id}")))
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn list_tables(&self) -> Result<Vec<TableInfo>, DbError> {
        let rows = sqlx::query(
            "SELECT CAST(TABLE_NAME AS CHAR), CAST(TABLE_TYPE AS CHAR) \
             FROM information_schema.TABLES WHERE TABLE_SCHEMA = DATABASE() \
             ORDER BY TABLE_NAME",
        )
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(|row| {
                let table_type: String = row.try_get(1)?;
                Ok(TableInfo {
                    table: TableRef {
                        schema: None,
                        name: row.try_get(0)?,
                    },
                    kind: if table_type.ends_with("VIEW") {
                        TableKind::View
                    } else {
                        TableKind::Table
                    },
                })
            })
            .collect()
    }

    async fn list_columns(&self, table: &TableRef) -> Result<Vec<ColumnInfo>, DbError> {
        let rows = sqlx::query(
            "SELECT CAST(COLUMN_NAME AS CHAR), CAST(COLUMN_TYPE AS CHAR), \
                    IS_NULLABLE = 'YES', COLUMN_KEY = 'PRI' \
             FROM information_schema.COLUMNS \
             WHERE TABLE_SCHEMA = DATABASE() AND TABLE_NAME = ? \
             ORDER BY ORDINAL_POSITION",
        )
        .bind(&table.name)
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(column_info).collect()
    }

    async fn explain(&self, sql: &str) -> Result<Vec<crate::plan::Step>, DbError> {
        let command = crate::plan::command(self.kind(), sql)?;
        let mut conn = self.pool.acquire().await?;
        // EXPLAIN never runs the statement. Queries also get a read-only
        // transaction, in case the optimizer evaluates a function early;
        // MySQL refuses to explain INSERT, UPDATE or DELETE inside one.
        let guard = needs_read_only_guard(sql);
        if guard {
            // Transaction control is not available through prepared statements.
            sqlx::raw_sql("START TRANSACTION READ ONLY")
                .execute(&mut *conn)
                .await?;
        }
        let row = sqlx::query(AssertSqlSafe(command))
            .persistent(false)
            .fetch_one(&mut *conn)
            .await;
        if guard {
            sqlx::raw_sql("ROLLBACK").execute(&mut *conn).await?;
        }
        let json: String = row?.try_get_unchecked(0)?;
        crate::plan::mysql(&json)
    }

    async fn schema(&self) -> Result<crate::schema::Schema, DbError> {
        let mut builder = crate::schema::Builder::new(self.kind());
        let table = |name| TableRef { schema: None, name };
        let mut conn = self.pool.acquire().await?;
        sqlx::raw_sql("START TRANSACTION WITH CONSISTENT SNAPSHOT, READ ONLY")
            .execute(&mut *conn)
            .await?;
        let columns = sqlx::query(
            "SELECT CAST(c.TABLE_NAME AS CHAR), CAST(c.COLUMN_NAME AS CHAR), CAST(c.COLUMN_TYPE AS CHAR), \
                    c.IS_NULLABLE = 'YES', c.COLUMN_KEY = 'PRI' \
             FROM information_schema.COLUMNS c \
             JOIN information_schema.TABLES t \
               ON t.TABLE_SCHEMA = c.TABLE_SCHEMA AND t.TABLE_NAME = c.TABLE_NAME \
             WHERE c.TABLE_SCHEMA = DATABASE() AND t.TABLE_TYPE = 'BASE TABLE' \
             ORDER BY c.TABLE_NAME, c.ORDINAL_POSITION",
        )
        .fetch_all(&mut *conn)
        .await;
        // Only keys inside this database: the session cannot browse the others.
        let links = sqlx::query(
            "SELECT CAST(TABLE_NAME AS CHAR), CAST(COLUMN_NAME AS CHAR), \
                    CAST(REFERENCED_TABLE_NAME AS CHAR), CAST(REFERENCED_COLUMN_NAME AS CHAR), \
                    CAST(CONSTRAINT_NAME AS CHAR) \
             FROM information_schema.KEY_COLUMN_USAGE \
             WHERE TABLE_SCHEMA = DATABASE() AND REFERENCED_TABLE_SCHEMA = DATABASE() \
             ORDER BY TABLE_NAME, CONSTRAINT_NAME, ORDINAL_POSITION",
        )
        .fetch_all(&mut *conn)
        .await;
        sqlx::raw_sql("ROLLBACK").execute(&mut *conn).await?;
        for row in columns? {
            let name: String = row.try_get(0)?;
            builder.column(
                table(name),
                ColumnInfo {
                    name: row.try_get(1)?,
                    data_type: row.try_get(2)?,
                    nullable: row.try_get::<i64, _>(3)? != 0,
                    primary_key: row.try_get::<i64, _>(4)? != 0,
                },
            );
        }
        for row in links? {
            builder.link(
                row.try_get(4)?,
                table(row.try_get(0)?),
                row.try_get(1)?,
                table(row.try_get(2)?),
                row.try_get(3)?,
            );
        }
        Ok(builder.finish())
    }

    async fn structure(&self, table: &TableRef) -> Result<Structure, DbError> {
        let mut out = Structure::default();
        let mut conn = self.pool.acquire().await?;
        let show = format!("SHOW CREATE TABLE {}", table.sql_name_for(self.kind()));
        let row = sqlx::query(AssertSqlSafe(show))
            .persistent(false)
            .fetch_one(&mut *conn)
            .await?;
        let create: String = row.try_get_unchecked(1)?;
        out.push_table(&create);
        let (create, links) = without_links(&out.parts.create, &table.sql_name_for(self.kind()));
        (out.parts.create, out.parts.links) = (create, links);
        out.parts.computed = sqlx::query_scalar(
            "SELECT CAST(COLUMN_NAME AS CHAR) FROM information_schema.COLUMNS \
             WHERE TABLE_SCHEMA = DATABASE() AND TABLE_NAME = ? AND GENERATION_EXPRESSION <> ''",
        )
        .bind(&table.name)
        .fetch_all(&mut *conn)
        .await?;
        let keys = sqlx::query(
            "SELECT CAST(k.CONSTRAINT_NAME AS CHAR), CAST(t.CONSTRAINT_TYPE AS CHAR), \
                    CAST(k.COLUMN_NAME AS CHAR), \
                    CAST(NULLIF(k.REFERENCED_TABLE_SCHEMA, DATABASE()) AS CHAR), \
                    CAST(k.REFERENCED_TABLE_NAME AS CHAR), CAST(k.REFERENCED_COLUMN_NAME AS CHAR), \
                    CAST(r.UPDATE_RULE AS CHAR), CAST(r.DELETE_RULE AS CHAR) \
             FROM information_schema.KEY_COLUMN_USAGE k \
             JOIN information_schema.TABLE_CONSTRAINTS t \
               ON t.CONSTRAINT_SCHEMA = k.CONSTRAINT_SCHEMA AND t.TABLE_NAME = k.TABLE_NAME \
              AND t.CONSTRAINT_NAME = k.CONSTRAINT_NAME \
              AND (t.CONSTRAINT_TYPE = 'FOREIGN KEY') = (k.REFERENCED_TABLE_NAME IS NOT NULL) \
             LEFT JOIN information_schema.REFERENTIAL_CONSTRAINTS r \
               ON r.CONSTRAINT_SCHEMA = k.CONSTRAINT_SCHEMA AND r.TABLE_NAME = k.TABLE_NAME \
              AND r.CONSTRAINT_NAME = k.CONSTRAINT_NAME AND k.REFERENCED_TABLE_NAME IS NOT NULL \
             WHERE k.TABLE_SCHEMA = DATABASE() AND k.TABLE_NAME = ? \
             ORDER BY FIELD(t.CONSTRAINT_TYPE, 'PRIMARY KEY', 'UNIQUE', 'FOREIGN KEY'), \
                      k.CONSTRAINT_NAME, k.ORDINAL_POSITION",
        )
        .bind(&table.name)
        .fetch_all(&mut *conn)
        .await?;
        let keys = keys
            .iter()
            .map(|row| Ok((row.try_get::<String, _>(0)?, row)))
            .collect::<Result<Vec<_>, sqlx::Error>>()?;
        for (name, rows) in structure::group(keys) {
            let text = |index| {
                rows.iter()
                    .map(|row| row.try_get::<String, _>(index))
                    .collect::<Result<Vec<_>, _>>()
            };
            let kind = &text(1)?[0];
            let detail = if kind == "FOREIGN KEY" {
                let target = &text(4)?[0];
                let target = match rows[0].try_get::<Option<String>, _>(3)? {
                    Some(database) => format!("{database}.{target}"),
                    None => target.clone(),
                };
                // Both rules mean the same here, and MariaDB reports the default as RESTRICT.
                let rule = |rule: &str| rule.replace("RESTRICT", "NO ACTION");
                structure::foreign_key(
                    &text(2)?,
                    &target,
                    &text(5)?,
                    &rule(&text(6)?[0]),
                    &rule(&text(7)?[0]),
                )
            } else {
                format!("{kind} {}", structure::list(&text(2)?))
            };
            out.keys.push(Item { name, detail });
        }
        let indexes = sqlx::query(
            "SELECT CAST(INDEX_NAME AS CHAR), \
                    CAST(CONCAT(COALESCE(COLUMN_NAME, 'expression'), \
                                COALESCE(CONCAT('(', SUB_PART, ')'), ''), \
                                IF(COLLATION = 'D', ' DESC', '')) AS CHAR), \
                    CAST(IF(INDEX_TYPE = 'BTREE', IF(NON_UNIQUE, '', 'UNIQUE '), \
                            CONCAT(INDEX_TYPE, ' ')) AS CHAR) \
             FROM information_schema.STATISTICS \
             WHERE TABLE_SCHEMA = DATABASE() AND TABLE_NAME = ? ORDER BY INDEX_NAME, SEQ_IN_INDEX",
        )
        .bind(&table.name)
        .fetch_all(&mut *conn)
        .await?;
        let indexes = indexes
            .iter()
            .map(|row| Ok((row.try_get(0)?, (row.try_get(1)?, row.try_get(2)?))))
            .collect::<Result<Vec<(String, (String, String))>, sqlx::Error>>()?;
        for (name, parts) in structure::group(indexes) {
            // A foreign key can share its name with the index MySQL creates for it.
            if out
                .keys
                .iter()
                .any(|key| key.name == name && !key.detail.starts_with("FOREIGN"))
            {
                continue;
            }
            let (columns, kinds): (Vec<_>, Vec<_>) = parts.into_iter().unzip();
            out.indexes.push(Item {
                name,
                detail: format!("{}{}", kinds[0], structure::list(&columns)),
            });
        }
        let triggers = sqlx::query(
            "SELECT CAST(TRIGGER_NAME AS CHAR), \
                    CAST(CONCAT(ACTION_TIMING, ' ', EVENT_MANIPULATION) AS CHAR) \
             FROM information_schema.TRIGGERS \
             WHERE EVENT_OBJECT_SCHEMA = DATABASE() AND EVENT_OBJECT_TABLE = ? \
             ORDER BY TRIGGER_NAME",
        )
        .bind(&table.name)
        .fetch_all(&mut *conn)
        .await?;
        for row in triggers {
            let name: String = row.try_get(0)?;
            let show = format!("SHOW CREATE TRIGGER {}", self.kind().quote(&name));
            // Not every version can prepare this statement.
            let source = sqlx::raw_sql(AssertSqlSafe(show)).fetch_one(&mut *conn).await?;
            let (mode, body): (String, String) = (source.try_get_unchecked(1)?, source.try_get_unchecked(2)?);
            out.push_sql(&body);
            out.parts.triggers.push(own_mode(&mode, &body));
            out.triggers.push(Item {
                name,
                detail: row.try_get(1)?,
            });
        }
        Ok(out)
    }

    async fn begin(&self) -> Result<Box<dyn Session>, DbError> {
        if self.read_only {
            return Err(DbError::ReadOnly);
        }
        let mut conn = self.pool.acquire().await?.detach();
        let connection_id = sqlx::query_scalar("SELECT CONNECTION_ID()")
            .fetch_one(&mut conn)
            .await?;
        // Each run turns autocommit off, which is what opens the transaction.
        Ok(Box::new(Open {
            conn,
            connection_id,
            pool: self.pool.clone(),
        }))
    }

    async fn apply_edits(&self, plan: &crate::edits::EditPlan) -> Result<(), DbError> {
        if self.read_only {
            return Err(DbError::ReadOnly);
        }
        plan.validate(self).await?;
        let mut tx = self.pool.begin().await?;
        for statement in plan.statements() {
            // Only EditPlan can construct these quoted, single-statement queries.
            let result = sqlx::query(AssertSqlSafe(statement.clone()))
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
            let result = run(&pool, &sql, read_only, page_size, &tx, &cancel).await;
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
        // DDL commits implicitly in MySQL, so a new table is created before
        // the transaction and dropped again if the import fails.
        let created = setup.is_some();
        if let Some(setup) = setup {
            // Names in `setup` are quoted with `DriverKind::quote`.
            sqlx::query(AssertSqlSafe(setup)).execute(&self.pool).await?;
        }
        run_import_with_cleanup(
            created,
            async {
                let mut tx = self.pool.begin().await?;
                match insert_all(&mut tx, table, columns, &mut rows, cancel).await {
                    Ok(written) => {
                        tx.commit().await?;
                        Ok(written)
                    }
                    Err(error) => {
                        // The import error matters more than a failed cleanup.
                        let _ = tx.rollback().await;
                        Err(error)
                    }
                }
            },
            || async {
                let drop = format!("DROP TABLE {}", table.sql_name_for(DriverKind::MySql));
                let _ = sqlx::query(AssertSqlSafe(drop)).execute(&self.pool).await;
            },
        )
        .await
    }

    async fn close(&self) {
        self.pool.close().await;
    }
}

/// MySQL refuses to explain DML inside a read-only transaction. Inspect the
/// first real SQL token so leading `--` or `/* */` comments do not hide DML.
fn needs_read_only_guard(sql: &str) -> bool {
    let statement = crate::sql::split_statements(sql)
        .into_iter()
        .next()
        .map_or_else(|| sql.trim_start(), |range| &sql[range]);
    let first = statement.split(|c: char| !c.is_ascii_alphabetic()).next();
    !first.is_some_and(|word| {
        ["INSERT", "UPDATE", "DELETE"]
            .iter()
            .any(|dml| word.eq_ignore_ascii_case(dml))
    })
}

/// Runs the transactional import body and drops a newly created table whenever
/// any step fails (`begin`, `insert_all`, or `commit`).
async fn run_import_with_cleanup<T, E, W, C, CFut>(created: bool, work: W, cleanup: C) -> Result<T, E>
where
    W: std::future::Future<Output = Result<T, E>>,
    C: FnOnce() -> CFut,
    CFut: std::future::Future<Output = ()>,
{
    let result = work.await;
    if result.is_err() && created {
        cleanup().await;
    }
    result
}

fn column_info(row: &MySqlRow) -> Result<ColumnInfo, DbError> {
    Ok(ColumnInfo {
        name: row.try_get(0)?,
        data_type: row.try_get(1)?,
        nullable: row.try_get::<i64, _>(2)? != 0,
        primary_key: row.try_get::<i64, _>(3)? != 0,
    })
}

/// One prepared `INSERT` per row inside the transaction; values keep their parsed types.
/// Rows in one `INSERT`, and the values and bytes that a server takes in one.
const INSERT_ROWS: usize = 500;
const MAX_PARAMETERS: usize = 65_535;
const MAX_INSERT_BYTES: usize = 1 << 20;

async fn insert_all(
    conn: &mut MySqlConnection,
    table: &TableRef,
    columns: &[String],
    rows: &mut mpsc::Receiver<ImportBatch>,
    cancel: &CancellationToken,
) -> Result<u64, DbError> {
    let names: Vec<String> = columns.iter().map(|name| DriverKind::MySql.quote(name)).collect();
    let row = format!("({})", vec!["?"; columns.len()].join(", "));
    let head = format!(
        "INSERT INTO {} ({}) VALUES ",
        table.sql_name_for(DriverKind::MySql),
        names.join(", ")
    );
    let mut written = 0;
    loop {
        match import::recv_batch(rows, cancel).await? {
            Next::Rows(batch) => {
                // Many rows in each trip to the server, unless a packet might get too big.
                let size: usize = batch.iter().flatten().map(value_size).sum();
                let many = if size > MAX_INSERT_BYTES {
                    1
                } else {
                    (MAX_PARAMETERS / columns.len().max(1)).clamp(1, INSERT_ROWS)
                };
                for rows in batch.chunks(many) {
                    // Table and column names are quoted; values are bound.
                    let sql = format!("{head}{}", vec![row.as_str(); rows.len()].join(", "));
                    let query = rows.iter().flatten().fold(
                        sqlx::query(AssertSqlSafe(sql)),
                        |query, value| match value {
                            Value::Null => query.bind(None::<String>),
                            Value::Bool(b) => query.bind(b),
                            Value::Int(i) => query.bind(i),
                            Value::Float(f) => query.bind(f),
                            Value::Text(text) => query.bind(text),
                            Value::Bytes(bytes) => query.bind(bytes),
                        },
                    );
                    query.execute(&mut *conn).await?;
                    written += rows.len() as u64;
                }
            }
            Next::Commit => return Ok(written),
        }
    }
}

fn value_size(value: &Value) -> usize {
    match value {
        Value::Text(text) => text.len(),
        Value::Bytes(bytes) => bytes.len(),
        _ => 8,
    }
}

/// The connection of an open transaction.
struct Open {
    conn: MySqlConnection,
    connection_id: u64,
    /// To cancel from another connection.
    pool: MySqlPool,
}

impl Open {
    async fn command(&mut self, sql: String) -> Result<(), sqlx::Error> {
        // Only fixed commands reach this.
        sqlx::raw_sql(AssertSqlSafe(sql)).execute(&mut self.conn).await?;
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
        // Without autocommit, a new transaction follows the implicit commit of
        // `CREATE`, `ALTER` or `DROP`; after `BEGIN`, nothing would.
        self.command(format!("SET autocommit = 0; SAVEPOINT {SAVEPOINT}"))
            .await?;
        let never = CancellationToken::new();
        transaction::interruptible(
            query::run_query::<MySql>(
                &mut self.conn,
                &without_delimiters(sql),
                page_size,
                pages,
                &never,
                &CODEC,
            ),
            cancel,
            kill_query(&self.pool, self.connection_id),
        )
        .await
    }

    async fn settle(&mut self, keep: bool) -> State {
        let action = if keep { "RELEASE" } else { "ROLLBACK TO" };
        match self.command(format!("{action} SAVEPOINT {SAVEPOINT}")).await {
            Ok(()) => State::Open,
            // ER_SP_DOES_NOT_EXIST: it went with the transaction it was in.
            Err(sqlx::Error::Database(error))
                if error
                    .try_downcast_ref::<MySqlDatabaseError>()
                    .is_some_and(|error| error.number() == 1305) =>
            {
                State::Restarted
            }
            Err(_) => State::Over,
        }
    }

    async fn end(&mut self, commit: bool) -> Result<(), DbError> {
        Ok(self
            .command(if commit { "COMMIT" } else { "ROLLBACK" }.into())
            .await?)
    }
}

/// Asks the server to abort the statement, from another pooled connection.
/// Best effort: if this fails the statement simply runs to completion.
async fn kill_query(pool: &MySqlPool, connection_id: u64) {
    let kill = format!("KILL QUERY {connection_id}");
    let _ = sqlx::query(AssertSqlSafe(kill)).execute(pool).await;
}

async fn run(
    pool: &MySqlPool,
    sql: &str,
    read_only: bool,
    page_size: usize,
    tx: &PageSender,
    cancel: &CancellationToken,
) -> Result<(), DbError> {
    let mut conn = tokio::select! {
        biased;
        _ = cancel.cancelled() => return Err(DbError::Cancelled),
        conn = pool.acquire() => conn?,
    };
    let connection_id: u64 = sqlx::query_scalar("SELECT CONNECTION_ID()")
        .fetch_one(&mut *conn)
        .await?;

    let result = async {
        let sql = if read_only {
            let sql = crate::sql::read_only_statement(DriverKind::MySql, sql)?;
            // The server only prepares a single statement: hidden batches fail here.
            let statement = sqlx::SqlSafeStr::into_sql_str(AssertSqlSafe(sql.to_owned()));
            sqlx::Executor::prepare(&mut *conn, statement).await?;
            sql
        } else {
            sql
        };
        let sql = &without_delimiters(sql);
        query::run_query::<MySql>(&mut conn, sql, page_size, tx, cancel, &CODEC).await
    };
    let result = tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(DbError::Cancelled),
        result = result => result,
    };

    if result.as_ref().is_err_and(DbError::is_cancelled) {
        // Dropping the stream only stops reading on our side.
        kill_query(pool, connection_id).await;
        // The connection may still be draining the killed result: never reuse it.
        let _ = conn.detach().close().await;
    } else {
        query::end_failed(&mut conn, &result).await;
    }
    result
}

/// Raw SQL uses the text protocol, so every value arrives as text: numbers
/// are parsed, binary types are kept as bytes and the rest stays text.
fn decode_row(row: &MySqlRow) -> Result<Row, DbError> {
    (0..row.len()).map(|index| decode_value(row, index)).collect()
}

fn decode_value(row: &MySqlRow, index: usize) -> Result<Value, DbError> {
    let raw = row.try_get_raw(index)?;
    if raw.is_null() {
        return Ok(Value::Null);
    }
    let kind = MyKind::of(raw.type_info().name());
    let bytes: Vec<u8> = row.try_get_unchecked(index)?;
    Ok(kind.value(bytes))
}

fn rows_affected(result: &MySqlQueryResult) -> u64 {
    result.rows_affected()
}

#[derive(Debug, PartialEq)]
enum MyKind {
    Bool,
    Int,
    Float,
    Bytes,
    Text,
}

impl MyKind {
    fn of(type_name: &str) -> Self {
        match type_name.trim_end_matches(" UNSIGNED") {
            "BOOLEAN" => Self::Bool,
            "TINYINT" | "SMALLINT" | "MEDIUMINT" | "INT" | "BIGINT" | "YEAR" => Self::Int,
            "FLOAT" | "DOUBLE" => Self::Float,
            "BIT" | "BINARY" | "VARBINARY" | "TINYBLOB" | "BLOB" | "MEDIUMBLOB" | "LONGBLOB" | "GEOMETRY" => {
                Self::Bytes
            }
            // DECIMAL stays text to keep its exact digits.
            _ => Self::Text,
        }
    }

    fn value(&self, bytes: Vec<u8>) -> Value {
        if *self == Self::Bytes {
            return Value::Bytes(bytes);
        }
        let text = match String::from_utf8(bytes) {
            Ok(text) => text,
            Err(error) => return Value::Bytes(error.into_bytes()),
        };
        // Values that do not fit (BIGINT UNSIGNED above i64) stay text.
        match self {
            Self::Bool => match text.as_str() {
                "0" => Value::Bool(false),
                "1" => Value::Bool(true),
                _ => Value::Text(text),
            },
            Self::Int => text.parse().map_or(Value::Text(text), Value::Int),
            Self::Float => text.parse().map_or(Value::Text(text), Value::Float),
            Self::Bytes | Self::Text => Value::Text(text),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_protocol_values_keep_their_types() {
        let value = |name: &str, text: &[u8]| MyKind::of(name).value(text.to_vec());
        assert_eq!(value("BIGINT", b"-42"), Value::Int(-42));
        assert_eq!(
            value("BIGINT UNSIGNED", b"18446744073709551615"),
            Value::Text("18446744073709551615".into())
        );
        assert_eq!(value("BOOLEAN", b"1"), Value::Bool(true));
        assert_eq!(value("DOUBLE", b"2.5"), Value::Float(2.5));
        assert_eq!(value("DECIMAL", b"10.10"), Value::Text("10.10".into()));
        assert_eq!(value("VARBINARY", b"\x00\xff"), Value::Bytes(vec![0, 0xff]));
        assert_eq!(value("VARCHAR", b"caf\xc3\xa9"), Value::Text("café".into()));
        assert_eq!(value("VARCHAR", b"\xff"), Value::Bytes(vec![0xff]));
    }

    #[test]
    fn explain_guard_skips_leading_sql_comments() {
        assert!(needs_read_only_guard("SELECT * FROM items"));
        assert!(needs_read_only_guard("-- report\nSELECT * FROM items"));
        assert!(!needs_read_only_guard("UPDATE items SET name = 'a'"));
        assert!(!needs_read_only_guard("-- bulk fix\nUPDATE items SET name = 'a'"));
        assert!(!needs_read_only_guard(
            "/* cleanup */ DELETE FROM items WHERE id = 1"
        ));
        assert!(!needs_read_only_guard(
            "/* a */ -- b\nINSERT INTO items VALUES (1)"
        ));
    }

    #[tokio::test]
    async fn import_cleanup_runs_on_begin_and_commit_errors() {
        use std::sync::atomic::{AtomicBool, Ordering};

        // Failure (e.g. pool.begin() or tx.commit()) with a newly created table drops it.
        let dropped = AtomicBool::new(false);
        let err = run_import_with_cleanup(true, async { Err::<u64, _>("commit failed") }, || async {
            dropped.store(true, Ordering::SeqCst);
        })
        .await;
        assert_eq!(err, Err("commit failed"));
        assert!(dropped.load(Ordering::SeqCst));

        // Failure when importing into an existing table never drops it.
        let dropped_existing = AtomicBool::new(false);
        let err = run_import_with_cleanup(false, async { Err::<u64, _>("begin failed") }, || async {
            dropped_existing.store(true, Ordering::SeqCst);
        })
        .await;
        assert_eq!(err, Err("begin failed"));
        assert!(!dropped_existing.load(Ordering::SeqCst));

        // Success never drops the newly created table.
        let dropped_ok = AtomicBool::new(false);
        let ok = run_import_with_cleanup(true, async { Ok::<u64, &str>(42) }, || async {
            dropped_ok.store(true, Ordering::SeqCst);
        })
        .await;
        assert_eq!(ok, Ok(42));
        assert!(!dropped_ok.load(Ordering::SeqCst));
    }
}
