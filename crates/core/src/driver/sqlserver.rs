//! SQL Server driver (SQL Server 2008 and later, Azure SQL Database).
//!
//! Tables carry their schema (`dbo` by default), like PostgreSQL. sqlx has no
//! SQL Server driver, so this one speaks TDS through `tiberius` and keeps its
//! own small pool. SQL Server has no read-only session mode: protected pools
//! check with `SHOWPLAN_ALL` that the server sees exactly one SELECT, then run
//! it in a transaction that is always rolled back. Cancelling sends a TDS
//! attention, which stops the statement on the server.

use std::borrow::Cow;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures_util::TryStreamExt;
use tiberius::numeric::Numeric;
use tiberius::time::{Date, DateTime2, Time};
use tiberius::SqlBrowser;
use tiberius::{AuthMethod, Client, ColumnData, ColumnType, Config, EncryptionLevel, QueryItem, ToSql};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, OwnedSemaphorePermit, Semaphore};
use tokio_util::compat::{Compat, TokioAsyncWriteCompatExt};
use tokio_util::sync::CancellationToken;

use super::{tls, DatabaseDriver};
use crate::activity::{Running, MAX_SQL};
use crate::config::{DriverKind, SqlServerConfig, SslMode};
use crate::error::DbError;
use crate::import::{self, ImportBatch, Next};
use crate::plan::ShowplanRow;
use crate::query::{self, PageSender, QueryCursor, QueryOptions, Results};
use crate::structure::{self, Item, Structure};
use crate::transaction::{Session, State, SAVEPOINT};
use crate::types::{ColumnInfo, ColumnMeta, TableInfo, TableKind, TableRef, Value};

/// One per open query tab plus headroom for introspection.
const MAX_CONNECTIONS: usize = 8;
const ACQUIRE_TIMEOUT: Duration = Duration::from_secs(10);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// Idle connections older than this are replaced: firewalls drop quiet TCP sessions.
const MAX_IDLE: Duration = Duration::from_secs(600);
/// Column name of the row count appended to editor scripts.
const ROW_COUNT: &str = "__castordb_row_count";

type Connection = Client<Compat<TcpStream>>;

/// Driver for SQL Server and Azure SQL Database.
pub struct SqlServerDriver {
    pool: Arc<Pool>,
    label: String,
    read_only: bool,
}

impl SqlServerDriver {
    pub async fn connect(config: &SqlServerConfig) -> Result<Self, DbError> {
        Self::connect_with_access(config, false, None).await
    }

    pub(super) async fn connect_with_access(
        config: &SqlServerConfig,
        read_only: bool,
        tunnel: Option<u16>,
    ) -> Result<Self, DbError> {
        let mut options = Config::new();
        let (host, instance) =
            SqlServerConfig::server_parts(&config.host, tunnel.is_some() || config.ssh.is_some())?;
        options.host(host);
        if let Some(name) = instance {
            // Setting a port here would override SQL Browser's UDP port.
            options.instance_name(name);
        } else {
            options.port(config.port);
        }
        options.database(&config.database);
        options.application_name("CastorDB");
        options.authentication(authentication(config)?);
        // Like libpq, prefer and require encrypt, but do not verify the
        // certificate, which is self-signed on most installations.
        match config.ssl_mode {
            SslMode::Disable => options.encryption(EncryptionLevel::NotSupported),
            SslMode::Prefer => {
                options.encryption(EncryptionLevel::On);
                options.trust_cert();
            }
            SslMode::Require => {
                options.encryption(EncryptionLevel::Required);
                options.trust_cert();
            }
            SslMode::VerifyFull => {
                options.encryption(EncryptionLevel::Required);
                if let Some(pem) = tls::ca_bundle(config.ssl_mode, config.ca_file.as_deref()).await? {
                    options.trust_cert_ca_bundle(pem);
                }
            }
        }
        let pool = Pool {
            address: match (instance, tunnel) {
                (Some(_), _) => None,
                (_, Some(port)) => Some(format!("127.0.0.1:{port}")),
                _ => Some(options.get_addr()),
            },
            config: options,
            idle: Mutex::new(Vec::new()),
            permits: Arc::new(Semaphore::new(MAX_CONNECTIONS)),
        };
        // Report "login failed" or "unknown database" now, not on first use.
        let probe = pool.get().await?;
        pool.put(probe);
        Ok(Self {
            pool: Arc::new(pool),
            label: config.label(),
            read_only,
        })
    }
}

/// A handful of logged-in connections. A connection goes back only after a
/// clean finish; on any error or cancellation it is dropped, closing the socket.
struct Pool {
    config: Config,
    /// None means SQL Browser must discover the instance on each new socket.
    address: Option<String>,
    idle: Mutex<Vec<(Connection, Instant)>>,
    permits: Arc<Semaphore>,
}

struct Pooled {
    client: Connection,
    _permit: OwnedSemaphorePermit,
}

impl Pool {
    async fn get(&self) -> Result<Pooled, DbError> {
        let permit = tokio::time::timeout(ACQUIRE_TIMEOUT, Arc::clone(&self.permits).acquire_owned())
            .await
            .map_err(|_| DbError::Internal("all SQL Server connections are busy".into()))?
            .map_err(|_| DbError::NotConnected)?;
        let reusable = match self.idle.lock() {
            Ok(mut idle) => {
                idle.retain(|(_, since)| since.elapsed() < MAX_IDLE);
                idle.pop().map(|(client, _)| client)
            }
            Err(_) => None,
        };
        let client = match reusable {
            Some(client) => client,
            None => tokio::time::timeout(
                CONNECT_TIMEOUT,
                open(self.config.clone(), self.address.as_deref()),
            )
            .await
            .map_err(|_| DbError::ConnectTimeout(CONNECT_TIMEOUT.as_secs()))??,
        };
        Ok(Pooled {
            client,
            _permit: permit,
        })
    }

    fn put(&self, conn: Pooled) {
        if let Ok(mut idle) = self.idle.lock() {
            idle.push((conn.client, Instant::now()));
        }
    }
}

fn authentication(config: &SqlServerConfig) -> Result<AuthMethod, DbError> {
    if config.windows_auth {
        #[cfg(windows)]
        return Ok(AuthMethod::Integrated);
        #[cfg(not(windows))]
        return Err(DbError::InvalidConfig(
            "Windows authentication requires Windows. Choose a SQL Server login.".into(),
        ));
    }
    Ok(AuthMethod::sql_server(
        &config.user,
        config.password.as_deref().unwrap_or_default(),
    ))
}

async fn instance_socket(config: &Config) -> Result<TcpStream, DbError> {
    match tokio::time::timeout(Duration::from_secs(8), TcpStream::connect_named(config)).await {
        Ok(Ok(stream)) => Ok(stream),
        _ => Err(DbError::SqlServer(
            "Could not reach the named instance via SQL Browser (UDP 1434). Check the instance name or remove it and enter its TCP port.".into(),
        )),
    }
}

async fn open(mut config: Config, address: Option<&str>) -> Result<Connection, DbError> {
    let tcp = match address {
        Some(address) => TcpStream::connect(address).await?,
        None => {
            let stream = instance_socket(&config).await?;
            // Use the resolved TCP port, not the discovery port, for login.
            config.port(stream.peer_addr()?.port());
            stream
        }
    };
    tcp.set_nodelay(true)?;
    Ok(Client::connect(config, tcp.compat_write()).await?)
}

#[async_trait]
impl DatabaseDriver for SqlServerDriver {
    fn kind(&self) -> DriverKind {
        DriverKind::SqlServer
    }

    fn is_read_only(&self) -> bool {
        self.read_only
    }

    fn label(&self) -> &str {
        &self.label
    }

    async fn running_queries(&self) -> Result<Vec<Running>, DbError> {
        let sql = format!(
            "SELECT CAST(r.session_id AS nvarchar(20)), s.login_name, COALESCE(DB_NAME(r.database_id), N''), \
               CONCAT(s.program_name, N' · ' + s.host_name), \
               CAST(r.total_elapsed_time / 1000.0 AS nvarchar(40)), \
               CASE WHEN r.blocking_session_id <> 0 \
                 THEN CONCAT(N'Blocked by ', r.blocking_session_id) ELSE COALESCE(r.wait_type, N'') END, \
               COALESCE(LEFT(t.text, {MAX_SQL}), N'') \
             FROM sys.dm_exec_requests r \
             JOIN sys.dm_exec_sessions s ON s.session_id = r.session_id \
             OUTER APPLY sys.dm_exec_sql_text(r.sql_handle) t \
             WHERE s.is_user_process = 1 AND r.session_id <> @@SPID \
             ORDER BY r.total_elapsed_time DESC"
        );
        let rows = self.rows(&sql, &[]).await?;
        rows.iter()
            .map(|row| {
                Ok(Running {
                    id: text(row, 0)?,
                    user: text(row, 1)?,
                    database: text(row, 2)?,
                    client: text(row, 3)?,
                    seconds: text(row, 4)?.parse().unwrap_or_default(),
                    state: text(row, 5)?,
                    sql: text(row, 6)?,
                })
            })
            .collect()
    }

    /// T-SQL can only end a whole session, which rolls its transaction back.
    async fn stop_query(&self, id: &str) -> Result<(), DbError> {
        let id: u16 = id.parse().map_err(|_| DbError::Finished)?;
        self.rows(&format!("KILL {id}"), &[]).await.map(drop)
    }

    async fn list_tables(&self) -> Result<Vec<TableInfo>, DbError> {
        let rows = self
            .rows(
                "SELECT TABLE_SCHEMA, TABLE_NAME, TABLE_TYPE FROM INFORMATION_SCHEMA.TABLES \
                 ORDER BY TABLE_SCHEMA, TABLE_NAME",
                &[],
            )
            .await?;
        rows.iter()
            .map(|row| {
                Ok(TableInfo {
                    table: TableRef {
                        schema: Some(text(row, 0)?),
                        name: text(row, 1)?,
                    },
                    kind: if text(row, 2)? == "VIEW" {
                        TableKind::View
                    } else {
                        TableKind::Table
                    },
                })
            })
            .collect()
    }

    async fn list_columns(&self, table: &TableRef) -> Result<Vec<ColumnInfo>, DbError> {
        let schema = table.schema.as_deref().unwrap_or("dbo");
        let sql = format!(
            "SELECT {COLUMNS} FROM INFORMATION_SCHEMA.COLUMNS c \
             WHERE c.TABLE_SCHEMA = @P1 AND c.TABLE_NAME = @P2 ORDER BY c.ORDINAL_POSITION"
        );
        let rows = self.rows(&sql, &[&schema, &table.name.as_str()]).await?;
        rows.iter().map(|row| column_info(row, 0)).collect()
    }

    async fn explain(&self, sql: &str) -> Result<Vec<crate::plan::Step>, DbError> {
        let statement = crate::plan::command(self.kind(), sql)?;
        let mut conn = self.pool.get().await?;
        let rows = showplan(&mut conn.client, &statement).await?;
        self.pool.put(conn);
        Ok(crate::plan::sql_server(rows))
    }

    async fn schema(&self) -> Result<crate::schema::Schema, DbError> {
        let mut builder = crate::schema::Builder::new(self.kind());
        let table = |schema, name| TableRef {
            schema: Some(schema),
            name,
        };
        let columns = self
            .rows(
                &format!(
                    "SELECT c.TABLE_SCHEMA, c.TABLE_NAME, {COLUMNS} \
                     FROM INFORMATION_SCHEMA.COLUMNS c \
                     JOIN INFORMATION_SCHEMA.TABLES t \
                       ON t.TABLE_SCHEMA = c.TABLE_SCHEMA AND t.TABLE_NAME = c.TABLE_NAME \
                     WHERE t.TABLE_TYPE = 'BASE TABLE' \
                     ORDER BY c.TABLE_SCHEMA, c.TABLE_NAME, c.ORDINAL_POSITION"
                ),
                &[],
            )
            .await?;
        for row in &columns {
            builder.column(table(text(row, 0)?, text(row, 1)?), column_info(row, 2)?);
        }
        let links = self
            .rows(
                "SELECT OBJECT_SCHEMA_NAME(k.parent_object_id), OBJECT_NAME(k.parent_object_id), \
                        COL_NAME(k.parent_object_id, k.parent_column_id), \
                        OBJECT_SCHEMA_NAME(k.referenced_object_id), OBJECT_NAME(k.referenced_object_id), \
                        COL_NAME(k.referenced_object_id, k.referenced_column_id), \
                        CONVERT(NVARCHAR(20), k.constraint_object_id) \
                 FROM sys.foreign_key_columns k \
                 ORDER BY k.constraint_object_id, k.constraint_column_id",
                &[],
            )
            .await?;
        for row in &links {
            builder.link(
                text(row, 6)?,
                table(text(row, 0)?, text(row, 1)?),
                text(row, 2)?,
                table(text(row, 3)?, text(row, 4)?),
                text(row, 5)?,
            );
        }
        Ok(builder.finish())
    }

    async fn structure(&self, table: &TableRef) -> Result<Structure, DbError> {
        let kind = self.kind();
        let quoted = |columns: &[String]| columns.iter().map(|c| kind.quote(c)).collect::<Vec<_>>();
        let target = TableRef {
            schema: Some(table.schema.clone().unwrap_or_else(|| "dbo".into())),
            name: table.name.clone(),
        }
        .sql_name_for(kind);
        let id: &[&dyn ToSql] = &[&target.as_str()];
        let mut out = Structure::default();
        let object = self
            .rows(
                "SELECT RTRIM(type), OBJECT_DEFINITION(object_id) FROM sys.objects \
                 WHERE object_id = OBJECT_ID(@P1)",
                id,
            )
            .await?;
        let object = object.first().ok_or_else(|| structure::missing(table))?;
        let view = text(object, 0)? == "V";

        let mut parts = Vec::new();
        if !view {
            // The type needs its length, precision or scale, as in CREATE TABLE.
            let columns = self
                .rows(
                    "SELECT QUOTENAME(c.name) + ' ' + CASE WHEN cc.definition IS NOT NULL \
                       THEN 'AS ' + cc.definition + CASE cc.is_persisted WHEN 1 THEN ' PERSISTED' ELSE '' END \
                       ELSE CASE WHEN t.is_user_defined = 1 \
                              THEN QUOTENAME(SCHEMA_NAME(t.schema_id)) + '.' + QUOTENAME(t.name) \
                              ELSE t.name + CASE \
                                WHEN t.name IN ('varchar', 'char', 'varbinary', 'binary', 'nvarchar', 'nchar') \
                                  THEN '(' + CASE WHEN c.max_length = -1 THEN 'max' ELSE CONVERT(varchar(10), \
                                    c.max_length / CASE WHEN t.name LIKE 'n%' THEN 2 ELSE 1 END) END + ')' \
                                WHEN t.name IN ('decimal', 'numeric') THEN '(' + CONVERT(varchar(10), c.precision) \
                                  + ', ' + CONVERT(varchar(10), c.scale) + ')' \
                                WHEN t.name IN ('datetime2', 'time', 'datetimeoffset') \
                                  THEN '(' + CONVERT(varchar(10), c.scale) + ')' ELSE '' END END \
                         + COALESCE(' IDENTITY(' + CONVERT(varchar(40), ic.seed_value) + ', ' \
                             + CONVERT(varchar(40), ic.increment_value) + ')', '') \
                         + COALESCE(' CONSTRAINT ' + QUOTENAME(d.name) + ' DEFAULT ' + d.definition, '') \
                         + CASE c.is_nullable WHEN 1 THEN ' NULL' ELSE ' NOT NULL' END END, c.name, \
                       CONVERT(int, CASE WHEN c.is_computed = 1 OR c.system_type_id = 189 THEN 1 ELSE 0 END) \
                     FROM sys.columns c JOIN sys.types t ON t.user_type_id = c.user_type_id \
                     LEFT JOIN sys.computed_columns cc \
                       ON cc.object_id = c.object_id AND cc.column_id = c.column_id \
                     LEFT JOIN sys.identity_columns ic \
                       ON ic.object_id = c.object_id AND ic.column_id = c.column_id \
                     LEFT JOIN sys.default_constraints d ON d.object_id = c.default_object_id \
                     WHERE c.object_id = OBJECT_ID(@P1) ORDER BY c.column_id",
                    id,
                )
                .await?;
            for row in &columns {
                parts.push(text(row, 0)?);
                // Computed columns and row versions (type 189).
                if row.try_get::<i32, _>(2)? == Some(1) {
                    out.parts.computed.push(text(row, 1)?);
                }
            }
        }
        let keys = self
            .rows(
                "SELECT k.name, CASE k.type WHEN 'PK' THEN 'PRIMARY KEY' ELSE 'UNIQUE' END, \
                        COL_NAME(ic.object_id, ic.column_id), i.type_desc COLLATE DATABASE_DEFAULT \
                 FROM sys.key_constraints k \
                 JOIN sys.indexes i ON i.object_id = k.parent_object_id AND i.index_id = k.unique_index_id \
                 JOIN sys.index_columns ic ON ic.object_id = i.object_id AND ic.index_id = i.index_id \
                 WHERE k.parent_object_id = OBJECT_ID(@P1) AND ic.key_ordinal > 0 \
                 ORDER BY k.type, k.name, ic.key_ordinal",
                id,
            )
            .await?;
        for (name, rows) in by_name(&keys)? {
            let (key, columns) = (text(rows[0], 1)?, texts(&rows, 2)?);
            parts.push(format!(
                "CONSTRAINT {} {key} {} {}",
                kind.quote(&name),
                text(rows[0], 3)?,
                structure::list(&quoted(&columns))
            ));
            out.keys.push(Item {
                name,
                detail: format!("{key} {}", structure::list(&columns)),
            });
        }
        let found = self
            .rows(
                "SELECT f.name, COL_NAME(k.parent_object_id, k.parent_column_id), \
                        OBJECT_SCHEMA_NAME(f.referenced_object_id), OBJECT_NAME(f.referenced_object_id), \
                        COL_NAME(k.referenced_object_id, k.referenced_column_id), \
                        REPLACE(f.update_referential_action_desc, '_', ' '), \
                        REPLACE(f.delete_referential_action_desc, '_', ' ') \
                 FROM sys.foreign_keys f \
                 JOIN sys.foreign_key_columns k ON k.constraint_object_id = f.object_id \
                 WHERE f.parent_object_id = OBJECT_ID(@P1) ORDER BY f.name, k.constraint_column_id",
                id,
            )
            .await?;
        let mut links = Vec::new();
        for (name, rows) in by_name(&found)? {
            let (columns, references) = (texts(&rows, 1)?, texts(&rows, 4)?);
            let target = TableRef {
                schema: Some(text(rows[0], 2)?),
                name: text(rows[0], 3)?,
            };
            let (update, delete) = (text(rows[0], 5)?, text(rows[0], 6)?);
            links.push(format!(
                "CONSTRAINT {} {}",
                kind.quote(&name),
                structure::foreign_key(
                    &quoted(&columns),
                    &target.sql_name_for(kind),
                    &quoted(&references),
                    &update,
                    &delete
                )
            ));
            let target = target.display_name();
            out.keys.push(Item {
                name,
                detail: structure::foreign_key(&columns, &target, &references, &update, &delete),
            });
        }
        let checks = self
            .rows(
                "SELECT name, definition FROM sys.check_constraints \
                 WHERE parent_object_id = OBJECT_ID(@P1) ORDER BY name",
                id,
            )
            .await?;
        for row in &checks {
            parts.push(format!(
                "CONSTRAINT {} CHECK {}",
                kind.quote(&text(row, 0)?),
                text(row, 1)?
            ));
        }
        if view {
            let source = source(object, 1)?;
            out.push_sql(&source);
            out.parts.create = own_batch(&source);
        } else {
            let head = format!("CREATE TABLE {target}");
            out.parts.create = format!("{};", structure::create_table(&head, &parts));
            out.parts.links = links
                .iter()
                .map(|link| format!("ALTER TABLE {target} ADD {link};"))
                .collect();
            parts.append(&mut links);
            out.push_sql(&structure::create_table(&head, &parts));
            out.rebuilt = true;
        }
        self.structure_indexes(&target, &mut out).await?;
        let triggers = self
            .rows(
                "SELECT t.name, OBJECT_DEFINITION(t.object_id), \
                        CASE t.is_instead_of_trigger WHEN 1 THEN 'INSTEAD OF ' ELSE 'AFTER ' END, e.type_desc \
                 FROM sys.triggers t JOIN sys.trigger_events e ON e.object_id = t.object_id \
                 WHERE t.parent_id = OBJECT_ID(@P1) ORDER BY t.name, e.type",
                id,
            )
            .await?;
        for (name, rows) in by_name(&triggers)? {
            // SQL Server only accepts CREATE TRIGGER as the first statement of a batch.
            out.sql.push_str("\nGO");
            let source = source(rows[0], 1)?;
            out.push_sql(&source);
            out.parts.triggers.push(own_batch(&source));
            out.triggers.push(Item {
                name,
                detail: format!("{}{}", text(rows[0], 2)?, texts(&rows, 3)?.join(", ")),
            });
        }
        Ok(out)
    }

    async fn begin(&self) -> Result<Box<dyn Session>, DbError> {
        if self.read_only {
            return Err(DbError::ReadOnly);
        }
        let mut conn = self.pool.get().await?;
        conn.client.begin_transaction().await?;
        Ok(Box::new(Open { conn, usable: true }))
    }

    async fn apply_edits(&self, plan: &crate::edits::EditPlan) -> Result<(), DbError> {
        if self.read_only {
            return Err(DbError::ReadOnly);
        }
        plan.validate(self).await?;
        let mut conn = self.pool.get().await?;
        let client = &mut conn.client;
        client.begin_transaction().await?;
        for statement in plan.statements() {
            // Only EditPlan can construct these quoted, single-statement queries.
            // On failure the dropped connection rolls the transaction back.
            let result = client.execute(statement.as_str(), &[]).await?;
            crate::edits::check_count(result.total())?;
        }
        client.commit_transaction().await?;
        self.pool.put(conn);
        Ok(())
    }

    fn execute(&self, sql: String, options: QueryOptions) -> QueryCursor {
        let (tx, cursor) = QueryCursor::channel(options.cancel.clone());
        let pool = Arc::clone(&self.pool);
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
        let mut conn = self.pool.get().await?;
        let client = &mut conn.client;
        // DDL is transactional here: a failed import also removes a new table,
        // because the dropped connection rolls everything back.
        client.begin_transaction().await?;
        if let Some(setup) = setup {
            // Names in `setup` are quoted with `DriverKind::quote`.
            client.execute(setup, &[]).await?;
        }
        let written = insert_all(client, table, columns, &mut rows, cancel).await?;
        client.commit_transaction().await?;
        self.pool.put(conn);
        Ok(written)
    }

    async fn close(&self) {
        self.pool.permits.close();
        let idle = match self.pool.idle.lock() {
            Ok(mut idle) => std::mem::take(&mut *idle),
            Err(_) => Vec::new(),
        };
        for (client, _) in idle {
            let _ = client.close().await;
        }
    }
}

/// `CREATE VIEW` and `CREATE TRIGGER` must be alone in their batch. Unlike
/// `GO`, which only some tools understand, this works in every script.
fn own_batch(source: &str) -> String {
    let source = source.trim().trim_end_matches(';');
    format!("EXEC sys.sp_executesql N'{}';", source.replace('\'', "''"))
}

impl SqlServerDriver {
    async fn structure_indexes(&self, target: &str, out: &mut Structure) -> Result<(), DbError> {
        let kind = self.kind();
        let rows = self
            .rows(
                "SELECT i.name, COL_NAME(ic.object_id, ic.column_id), \
                        CASE ic.is_descending_key WHEN 1 THEN ' DESC' ELSE '' END, \
                        CONVERT(int, ic.is_included_column), \
                        CASE i.is_unique WHEN 1 THEN 'UNIQUE ' ELSE '' END, i.type_desc, \
                        COALESCE(' WHERE ' + i.filter_definition, ''), CONVERT(int, i.type) \
                 FROM sys.indexes i \
                 JOIN sys.index_columns ic ON ic.object_id = i.object_id AND ic.index_id = i.index_id \
                 WHERE i.object_id = OBJECT_ID(@P1) AND i.type > 0 AND i.is_primary_key = 0 \
                   AND i.is_unique_constraint = 0 AND i.is_hypothetical = 0 \
                 ORDER BY i.name, ic.is_included_column, ic.key_ordinal, ic.index_column_id",
                &[&target],
            )
            .await?;
        for (name, rows) in by_name(&rows)? {
            let columns = |included: i32, quote: bool| -> Result<Vec<String>, DbError> {
                let mut columns = Vec::new();
                for row in &rows {
                    if row.try_get::<i32, _>(3)? == Some(included) {
                        let name = text(row, 1)?;
                        let name = if quote { kind.quote(&name) } else { name };
                        columns.push(format!("{name}{}", text(row, 2)?));
                    }
                }
                Ok(columns)
            };
            let body = |quote| -> Result<String, DbError> {
                let mut body = structure::list(&columns(0, quote)?);
                let included = columns(1, quote)?;
                if !included.is_empty() {
                    body = format!("{body} INCLUDE {}", structure::list(&included));
                }
                Ok(format!("{body}{}", text(rows[0], 6)?))
            };
            let (unique, method) = (text(rows[0], 4)?, text(rows[0], 5)?);
            // Clustered and nonclustered B-trees. The rest have a syntax of their own.
            let detail = if matches!(rows[0].try_get::<i32, _>(7)?, Some(1 | 2)) {
                out.push_index(&format!(
                    "CREATE {unique}{method} INDEX {} ON {target} {}",
                    kind.quote(&name),
                    body(true)?
                ));
                format!("{unique}{method} {}", body(false)?)
            } else {
                out.push_note(&format!("{method} index {} is not included.", kind.quote(&name)));
                method
            };
            out.indexes.push(Item { name, detail });
        }
        Ok(())
    }

    /// Runs one parameterized introspection query and returns its first result set.
    async fn rows(&self, sql: &str, params: &[&dyn ToSql]) -> Result<Vec<tiberius::Row>, DbError> {
        let mut conn = self.pool.get().await?;
        let rows = conn.client.query(sql, params).await?.into_first_result().await?;
        self.pool.put(conn);
        Ok(rows)
    }
}

/// Name, formatted type, nullability and primary key membership of a column
/// of `INFORMATION_SCHEMA.COLUMNS c`.
const COLUMNS: &str = "c.COLUMN_NAME, \
    c.DATA_TYPE + CASE \
      WHEN c.DATA_TYPE IN ('text', 'ntext', 'image', 'xml') THEN '' \
      WHEN c.CHARACTER_MAXIMUM_LENGTH = -1 THEN '(max)' \
      WHEN c.CHARACTER_MAXIMUM_LENGTH IS NOT NULL \
        THEN '(' + CAST(c.CHARACTER_MAXIMUM_LENGTH AS varchar(10)) + ')' \
      WHEN c.DATA_TYPE IN ('decimal', 'numeric') \
        THEN '(' + CAST(c.NUMERIC_PRECISION AS varchar(10)) + ',' + CAST(c.NUMERIC_SCALE AS varchar(10)) + ')' \
      ELSE '' END, \
    CAST(CASE WHEN c.IS_NULLABLE = 'YES' THEN 1 ELSE 0 END AS int), \
    CAST(CASE WHEN EXISTS ( \
      SELECT 1 FROM INFORMATION_SCHEMA.TABLE_CONSTRAINTS tc \
      JOIN INFORMATION_SCHEMA.KEY_COLUMN_USAGE k \
        ON k.CONSTRAINT_SCHEMA = tc.CONSTRAINT_SCHEMA AND k.CONSTRAINT_NAME = tc.CONSTRAINT_NAME \
      WHERE tc.CONSTRAINT_TYPE = 'PRIMARY KEY' AND tc.TABLE_SCHEMA = c.TABLE_SCHEMA \
        AND tc.TABLE_NAME = c.TABLE_NAME AND k.COLUMN_NAME = c.COLUMN_NAME) THEN 1 ELSE 0 END AS int)";

fn column_info(row: &tiberius::Row, first: usize) -> Result<ColumnInfo, DbError> {
    let flag = |index| -> Result<bool, DbError> { Ok(row.try_get::<i32, _>(index)? == Some(1)) };
    Ok(ColumnInfo {
        name: text(row, first)?,
        data_type: text(row, first + 1)?,
        nullable: flag(first + 2)?,
        primary_key: flag(first + 3)?,
    })
}

fn text(row: &tiberius::Row, index: usize) -> Result<String, DbError> {
    row.try_get::<&str, _>(index)?
        .map(str::to_owned)
        .ok_or_else(|| DbError::Internal("unexpected NULL in SQL Server catalog".into()))
}

fn texts(rows: &[&tiberius::Row], index: usize) -> Result<Vec<String>, DbError> {
    rows.iter().map(|row| text(row, index)).collect()
}

/// Groups catalog rows that start with the name of their key, index or trigger.
fn by_name(rows: &[tiberius::Row]) -> Result<Vec<(String, Vec<&tiberius::Row>)>, DbError> {
    let named = rows.iter().map(|row| Ok((text(row, 0)?, row)));
    Ok(structure::group(named.collect::<Result<_, DbError>>()?))
}

/// The stored SQL of a view or trigger, NULL when the server hides it.
fn source(row: &tiberius::Row, index: usize) -> Result<String, DbError> {
    Ok(row
        .try_get::<&str, _>(index)?
        .unwrap_or("-- The definition is encrypted, or your login lacks VIEW DEFINITION.\n")
        .to_owned())
}

/// Compiles `sql` without running it and returns the estimated plan rows.
async fn showplan(client: &mut Connection, sql: &str) -> Result<Vec<ShowplanRow>, DbError> {
    // SET SHOWPLAN_ALL must be alone in its batch.
    client
        .simple_query("SET SHOWPLAN_ALL ON")
        .await?
        .into_results()
        .await?;
    let rows = client.simple_query(sql).await?.into_results().await;
    client
        .simple_query("SET SHOWPLAN_ALL OFF")
        .await?
        .into_results()
        .await?;
    let number = |row: &tiberius::Row, name: &str| -> Option<f64> {
        match row.get_column_data(name).ok()? {
            ColumnData::F32(value) => value.map(f64::from),
            ColumnData::F64(value) => *value,
            ColumnData::I32(value) => value.map(f64::from),
            ColumnData::I64(value) => value.map(|v| v as f64),
            _ => None,
        }
    };
    let string = |row: &tiberius::Row, name: &str| row.get::<&str, _>(name).unwrap_or_default().to_owned();
    Ok(rows?
        .iter()
        .flatten()
        .map(|row| {
            let operation = row
                .get::<&str, _>("PhysicalOp")
                .map_or_else(|| string(row, "Type"), str::to_owned);
            ShowplanRow {
                node: number(row, "NodeId").unwrap_or_default() as i64,
                parent: number(row, "Parent").unwrap_or_default() as i64,
                operation,
                detail: string(row, "StmtText"),
                rows: number(row, "EstimateRows"),
                cost: number(row, "TotalSubtreeCost"),
            }
        })
        .collect())
}

/// The connection of an open transaction.
struct Open {
    conn: Pooled,
    /// False once a cancelled query was not acknowledged.
    usable: bool,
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
        let client = &mut self.conn.client;
        client
            .simple_query(format!("SAVE TRANSACTION {SAVEPOINT}"))
            .await?
            .into_results()
            .await?;
        let result = tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(DbError::Cancelled),
            result = script(client, sql, page_size, pages, cancel) => result,
        };
        if matches!(result, Err(DbError::Cancelled)) {
            let stopped = tokio::time::timeout(Duration::from_secs(5), stop(client)).await;
            self.usable = matches!(stopped, Ok(Ok(())));
        }
        result
    }

    async fn settle(&mut self, keep: bool) -> State {
        if !self.usable {
            return State::Over;
        }
        // Some errors end the transaction, and others only let it roll back.
        let undo = if keep {
            String::new()
        } else {
            format!("IF XACT_STATE() = 1 ROLLBACK TRANSACTION {SAVEPOINT}; ")
        };
        let state = async {
            let rows = self
                .conn
                .client
                .simple_query(format!("{undo}SELECT CAST(XACT_STATE() AS int)"))
                .await?
                .into_first_result()
                .await?;
            Ok::<_, DbError>(match rows.first() {
                Some(row) => row.try_get::<i32, _>(0)?,
                None => None,
            })
        };
        match state.await {
            Ok(Some(1)) => State::Open,
            _ => State::Over,
        }
    }

    async fn end(&mut self, commit: bool) -> Result<(), DbError> {
        // A script may have nested others in it with `BEGIN TRANSACTION`.
        let sql = if commit {
            "WHILE @@TRANCOUNT > 0 COMMIT TRANSACTION"
        } else {
            "IF @@TRANCOUNT > 0 ROLLBACK TRANSACTION"
        };
        self.conn.client.simple_query(sql).await?.into_results().await?;
        Ok(())
    }
}

/// Stops the running query and leaves the connection ready for the next one.
async fn stop(client: &mut Connection) -> Result<(), DbError> {
    if client.cancel_query().await.is_err() {
        // The query had shown nothing yet: its answer ended first, and tiberius
        // did not read the server's "stopped", which is a second message. A
        // request that fails before it is sent makes the next one skip it.
        let _ = client.execute("", &[&Unsendable]).await;
    }
    client.simple_query("SELECT 1").await?.into_results().await?;
    Ok(())
}

/// A parameter that tiberius cannot encode: times have 7 decimals at most.
struct Unsendable;

impl ToSql for Unsendable {
    fn to_sql(&self) -> ColumnData<'_> {
        ColumnData::Time(Some(Time::new(0, 9)))
    }
}

/// Runs a script on a connection that may write.
async fn script(
    client: &mut Connection,
    sql: &str,
    page_size: usize,
    tx: &PageSender,
    cancel: &CancellationToken,
) -> Result<(), DbError> {
    let counted = counts_rows(sql);
    let batch = if counted {
        // A trailing result set reports the last statement's row count:
        // TDS sends counts in DONE tokens, which tiberius does not expose.
        Cow::Owned(format!("{sql}\n;SELECT @@ROWCOUNT AS [{ROW_COUNT}]"))
    } else {
        Cow::Borrowed(sql)
    };
    stream(client, batch, counted, ends_with_dml(sql), page_size, tx, cancel).await
}

async fn run(
    pool: &Pool,
    sql: &str,
    read_only: bool,
    page_size: usize,
    tx: &PageSender,
    cancel: &CancellationToken,
) -> Result<(), DbError> {
    let mut conn = tokio::select! {
        biased;
        _ = cancel.cancelled() => return Err(DbError::Cancelled),
        conn = pool.get() => conn?,
    };
    let client = &mut conn.client;
    let result = async {
        if read_only {
            let statement = crate::sql::read_only_statement(DriverKind::SqlServer, sql)?;
            // The server's parser decides what the batch contains, not ours:
            // `SELECT 1 COMMIT` is two statements even without a semicolon.
            let plan = showplan(client, statement).await?;
            let statements: Vec<_> = plan.iter().filter(|row| row.parent == 0).collect();
            if !matches!(statements.as_slice(), [only] if only.operation == "SELECT" || only.operation == "SELECT WITHOUT QUERY")
            {
                return Err(DbError::ReadOnly);
            }
            client.begin_transaction().await?;
            stream(
                client,
                Cow::Borrowed(statement),
                false,
                false,
                page_size,
                tx,
                cancel,
            )
            .await?;
            client.rollback_transaction().await?;
            Ok(())
        } else {
            script(client, sql, page_size, tx, cancel).await
        }
    };
    let result = tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(DbError::Cancelled),
        result = result => result,
    };
    match result {
        Ok(()) => pool.put(conn),
        Err(DbError::Cancelled) => {
            // Dropping the stream only stops reading: an attention also stops
            // the statement on the server. The connection is not reused.
            let _ = tokio::time::timeout(Duration::from_secs(5), conn.client.cancel_query()).await;
        }
        // The connection may hold an open transaction or unread results.
        Err(_) => {}
    }
    result
}

/// CREATE PROCEDURE, FUNCTION, TRIGGER and VIEW must be alone in their batch,
/// and a trailing statement would become part of the procedure's body.
fn counts_rows(sql: &str) -> bool {
    use crate::sql::{tokenize, LexState, TokenKind};
    !tokenize(sql, &mut LexState::Normal).iter().any(|token| {
        matches!(token.kind, TokenKind::Keyword | TokenKind::Identifier)
            && ["PROCEDURE", "PROC", "FUNCTION", "TRIGGER", "VIEW", "SCHEMA"]
                .iter()
                .any(|word| sql[token.range.clone()].eq_ignore_ascii_case(word))
    })
}

/// Whether the last statement in `sql` is DML whose `@@ROWCOUNT` reports
/// modified rows rather than a trailing `SELECT`'s own row count.
fn ends_with_dml(sql: &str) -> bool {
    let Some(range) = crate::sql::split_statements(sql).into_iter().last() else {
        return false;
    };
    let first = sql[range].split(|c: char| !c.is_ascii_alphabetic()).next();
    first.is_some_and(|word| {
        ["INSERT", "UPDATE", "DELETE", "MERGE"]
            .iter()
            .any(|dml| word.eq_ignore_ascii_case(dml))
    })
}

fn final_rows_affected(shown: bool, dml_tail: bool, rows_affected: Option<u64>) -> Option<u64> {
    if shown && !dml_tail {
        Some(0)
    } else {
        rows_affected
    }
}

/// About how many result sets a batch has. T-SQL needs no `;` between statements,
/// so this counts each `SELECT` that is not part of another statement.
fn count_results(sql: &str) -> usize {
    use crate::sql::{tokenize, LexState, TokenKind};
    let (mut count, mut depth) = (0usize, 0usize);
    // Whether the next SELECT belongs to an INSERT; the word before it tells
    // if it continues a UNION, or runs instead of the one before.
    let (mut consumed, mut previous) = (false, "");
    for token in tokenize(sql, &mut LexState::Normal) {
        let text = &sql[token.range];
        match text {
            "(" => depth += 1,
            ")" => depth = depth.saturating_sub(1),
            ";" => consumed = false,
            _ => {}
        }
        if depth > 0 || !matches!(token.kind, TokenKind::Keyword | TokenKind::Identifier) {
            continue;
        }
        let is = |word: &str| text.eq_ignore_ascii_case(word);
        if is("SELECT") {
            let joined = ["UNION", "ALL", "EXCEPT", "INTERSECT", "ELSE"]
                .iter()
                .any(|word| previous.eq_ignore_ascii_case(word));
            if !joined && !std::mem::take(&mut consumed) {
                count += 1;
            }
        } else if is("EXEC") || is("EXECUTE") {
            count += 1;
        } else if is("INSERT") {
            consumed = true;
        } else if is("VALUES") {
            consumed = false;
        }
        previous = text;
    }
    count
}

/// Sends every result set as pages, except the row count appended by [`run`].
async fn stream(
    client: &mut Connection,
    batch: Cow<'_, str>,
    counted: bool,
    dml_tail: bool,
    page_size: usize,
    tx: &PageSender,
    cancel: &CancellationToken,
) -> Result<(), DbError> {
    let expected = count_results(&batch).saturating_sub(usize::from(counted));
    let mut items = client.simple_query(batch.into_owned()).await?;
    let mut results = Results::new(page_size);
    let mut in_count = false;
    let mut rows_affected = None;
    while let Some(item) = items.try_next().await? {
        match item {
            QueryItem::Metadata(meta) => {
                let names = meta.columns();
                in_count = counted && names.len() == 1 && names[0].name() == ROW_COUNT;
                if !in_count {
                    let columns = names.iter().map(column_meta).collect();
                    let last = results.begun() + 1 >= expected;
                    query::send(tx, cancel, results.begin(columns, last)).await?;
                }
            }
            QueryItem::Row(row) if in_count => {
                rows_affected = row
                    .get::<i32, _>(0)
                    .map(|count| u64::try_from(count).unwrap_or(0));
            }
            QueryItem::Row(_) if results.is_cut() => {}
            QueryItem::Row(row) => {
                let row = row.cells().map(|(_, data)| decode(data)).collect();
                query::send(tx, cancel, results.push(row)).await?;
            }
        }
    }
    // A count after a trailing SELECT is the SELECT's own row count;
    // preserve it when the batch ends with a DML statement.
    let affected = final_rows_affected(results.begun() > 0, dml_tail, rows_affected);
    query::send_page(tx, cancel, results.finish(affected)).await
}

/// One parameterized `INSERT` per row inside the transaction.
/// The most parameters that a request can have.
const MAX_PARAMETERS: usize = 2_000;
/// Rows in one request.
const INSERT_ROWS: usize = 100;

async fn insert_all(
    client: &mut Connection,
    table: &TableRef,
    columns: &[String],
    rows: &mut mpsc::Receiver<ImportBatch>,
    cancel: &CancellationToken,
) -> Result<u64, DbError> {
    let target = table.sql_name_for(DriverKind::SqlServer);
    let names: Vec<String> = columns
        .iter()
        .map(|name| DriverKind::SqlServer.quote(name))
        .collect();
    let names = names.join(", ");
    let mut described = client
        .query(format!("SELECT TOP 0 {names} FROM {target}"), &[])
        .await?;
    // NULL is sent as text, which these types take only when it is converted.
    let binary: Vec<bool> = described.columns().await?.map_or(Vec::new(), |columns| {
        let binary = |column: &tiberius::Column| {
            use ColumnType::{BigBinary, BigVarBin, Image};
            matches!(column.column_type(), BigBinary | BigVarBin | Image)
        };
        columns.iter().map(binary).collect()
    });
    described.into_results().await?;
    // One statement per row, because rows in the same one must agree on their types.
    let insert = |rows: usize| -> String {
        let width = columns.len();
        let row = |row: usize| {
            let place = |at: usize| {
                let parameter = format!("@P{}", row * width + at + 1);
                match binary.get(at) {
                    Some(true) => format!("CONVERT(varbinary(max), {parameter})"),
                    _ => parameter,
                }
            };
            let places: Vec<String> = (0..width).map(place).collect();
            format!("INSERT INTO {target} ({names}) VALUES ({});", places.join(", "))
        };
        (0..rows).map(row).collect::<Vec<_>>().join("\n")
    };
    let many = (MAX_PARAMETERS / columns.len().max(1)).clamp(1, INSERT_ROWS);
    let full = insert(many);
    let mut written = 0;
    loop {
        match import::recv_batch(rows, cancel).await? {
            Next::Rows(batch) => {
                for rows in batch.chunks(many) {
                    let params: Vec<Param> = rows.iter().flatten().map(Param).collect();
                    let params: Vec<&dyn ToSql> = params.iter().map(|p| p as &dyn ToSql).collect();
                    let sql = match rows.len() {
                        rows if rows == many => full.clone(),
                        rows => insert(rows),
                    };
                    client.execute(sql, &params).await?;
                    written += rows.len() as u64;
                }
            }
            Next::Commit => return Ok(written),
        }
    }
}

struct Param<'a>(&'a Value);

impl ToSql for Param<'_> {
    fn to_sql(&self) -> ColumnData<'_> {
        match self.0 {
            // An untyped NULL converts to any column type.
            Value::Null => ColumnData::String(None),
            Value::Bool(v) => ColumnData::Bit(Some(*v)),
            Value::Int(v) => ColumnData::I64(Some(*v)),
            Value::Float(v) => ColumnData::F64(Some(*v)),
            Value::Text(v) => ColumnData::String(Some(Cow::Borrowed(v.as_str()))),
            Value::Bytes(v) => ColumnData::Binary(Some(Cow::Borrowed(v.as_slice()))),
        }
    }
}

fn column_meta(column: &tiberius::Column) -> ColumnMeta {
    ColumnMeta {
        name: column.name().to_owned(),
        type_name: type_name(column.column_type()).to_owned(),
    }
}

fn type_name(kind: ColumnType) -> &'static str {
    match kind {
        ColumnType::Null => "null",
        ColumnType::Bit | ColumnType::Bitn => "bit",
        ColumnType::Int1 => "tinyint",
        ColumnType::Int2 => "smallint",
        ColumnType::Int4 | ColumnType::Intn => "int",
        ColumnType::Int8 => "bigint",
        ColumnType::Float4 => "real",
        ColumnType::Float8 | ColumnType::Floatn => "float",
        ColumnType::Money | ColumnType::Money4 => "money",
        ColumnType::Decimaln | ColumnType::Numericn => "decimal",
        ColumnType::Guid => "uniqueidentifier",
        ColumnType::Datetime | ColumnType::Datetimen => "datetime",
        ColumnType::Datetime4 => "smalldatetime",
        ColumnType::Daten => "date",
        ColumnType::Timen => "time",
        ColumnType::Datetime2 => "datetime2",
        ColumnType::DatetimeOffsetn => "datetimeoffset",
        ColumnType::BigVarBin => "varbinary",
        ColumnType::BigBinary => "binary",
        ColumnType::Image => "image",
        ColumnType::BigVarChar => "varchar",
        ColumnType::BigChar => "char",
        ColumnType::NVarchar => "nvarchar",
        ColumnType::NChar => "nchar",
        ColumnType::Text => "text",
        ColumnType::NText => "ntext",
        ColumnType::Xml => "xml",
        ColumnType::Udt => "udt",
        ColumnType::SSVariant => "sql_variant",
    }
}

/// Integers, floats and bits keep their types; DECIMAL and MONEY stay text to
/// keep their exact digits, dates are written as ISO 8601.
fn decode(data: &ColumnData<'static>) -> Value {
    let or_null = |value: Option<Value>| value.unwrap_or(Value::Null);
    or_null(match data {
        ColumnData::U8(v) => v.map(|v| Value::Int(v.into())),
        ColumnData::I16(v) => v.map(|v| Value::Int(v.into())),
        ColumnData::I32(v) => v.map(|v| Value::Int(v.into())),
        ColumnData::I64(v) => v.map(Value::Int),
        ColumnData::F32(v) => v.map(|v| Value::Float(v.into())),
        ColumnData::F64(v) => v.map(Value::Float),
        ColumnData::Bit(v) => v.map(Value::Bool),
        ColumnData::String(v) => v.as_ref().map(|v| Value::Text(v.to_string())),
        ColumnData::Guid(v) => v.map(|v| Value::Text(v.to_string().to_uppercase())),
        ColumnData::Binary(v) => v.as_ref().map(|v| Value::Bytes(v.to_vec())),
        ColumnData::Numeric(v) => v.map(|v: Numeric| Value::Text(v.to_string())),
        ColumnData::Xml(v) => v.as_ref().map(|v| Value::Text(v.to_string())),
        ColumnData::DateTime(v) => v.map(|v| {
            // Days since 1900-01-01 and 1/300 s ticks.
            let millis = (u64::from(v.seconds_fragments()) * 10 + 1) / 3;
            Value::Text(format!(
                "{} {}.{:03}",
                date(i64::from(v.days()) + DAYS_TO_1900),
                clock(millis / 1000),
                millis % 1000
            ))
        }),
        ColumnData::SmallDateTime(v) => v.map(|v| {
            Value::Text(format!(
                "{} {}",
                date(i64::from(v.days()) + DAYS_TO_1900),
                clock(u64::from(v.seconds_fragments()) * 60)
            ))
        }),
        ColumnData::Date(v) => v.map(|v: Date| Value::Text(date(i64::from(v.days())))),
        ColumnData::Time(v) => v.map(|v| Value::Text(time(v))),
        ColumnData::DateTime2(v) => v.map(|v| Value::Text(datetime2(v))),
        ColumnData::DateTimeOffset(v) => v.map(|v| {
            // Stored as UTC; show the local time the offset describes.
            let utc = v.datetime2();
            let scale = utc.time().scale();
            let per_minute = 60 * 10u64.pow(u32::from(scale));
            let per_day = 1440 * per_minute as i128;
            let total = i128::from(utc.date().days()) * per_day
                + i128::from(utc.time().increments())
                + i128::from(v.offset()) * per_minute as i128;
            let local = DateTime2::new(
                Date::new(total.div_euclid(per_day) as u32),
                Time::new(total.rem_euclid(per_day) as u64, scale),
            );
            let offset = v.offset();
            let sign = if offset < 0 { '-' } else { '+' };
            let offset = offset.unsigned_abs();
            Value::Text(format!(
                "{} {sign}{:02}:{:02}",
                datetime2(local),
                offset / 60,
                offset % 60
            ))
        }),
    })
}

/// Days from 0001-01-01 to 1900-01-01.
const DAYS_TO_1900: i64 = 693_595;

/// `YYYY-MM-DD` for a count of days since 0001-01-01 (proleptic Gregorian).
pub(crate) fn date(days: i64) -> String {
    // Howard Hinnant's civil_from_days, shifted from 1970-01-01 to 0001-01-01.
    let z = days - 719_162 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

fn clock(seconds: u64) -> String {
    format!(
        "{:02}:{:02}:{:02}",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60
    )
}

/// `HH:MM:SS` plus as many fraction digits as the column's scale.
fn time(time: Time) -> String {
    let scale = u32::from(time.scale());
    let unit = 10u64.pow(scale);
    let seconds = clock(time.increments() / unit);
    if scale == 0 {
        seconds
    } else {
        format!(
            "{seconds}.{:0width$}",
            time.increments() % unit,
            width = scale as usize
        )
    }
}

fn datetime2(value: DateTime2) -> String {
    format!("{} {}", date(i64::from(value.date().days())), time(value.time()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_login_never_falls_back_to_sql_credentials() {
        let config = SqlServerConfig {
            windows_auth: true,
            ..SqlServerConfig::default()
        };
        #[cfg(windows)]
        assert!(matches!(authentication(&config), Ok(AuthMethod::Integrated)));
        #[cfg(not(windows))]
        assert!(matches!(authentication(&config), Err(DbError::InvalidConfig(_))));
    }

    #[tokio::test]
    async fn browser_discovers_a_dynamic_tcp_port_and_explains_timeouts() {
        use tokio::net::{TcpListener, UdpSocket};

        let browser = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = server.local_addr().unwrap().port();
        let mut config = Config::new();
        config.host("127.0.0.1");
        config.instance_name("SHOP");
        assert_eq!(config.get_addr(), "127.0.0.1:1434");
        config.port(browser.local_addr().unwrap().port());
        let reply = async {
            let mut request = [0; 64];
            let (len, peer) = browser.recv_from(&mut request).await.unwrap();
            assert_eq!(&request[..len], b"\x04SHOP");
            let body = format!("InstanceName;SHOP;tcp;{port};;");
            let mut packet = vec![5];
            packet.extend((body.len() as u16).to_le_bytes());
            packet.extend(body.as_bytes());
            browser.send_to(&packet, peer).await.unwrap();
        };
        let (_, socket) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(reply, instance_socket(&config))
        })
        .await
        .unwrap();
        assert_eq!(socket.unwrap().peer_addr().unwrap().port(), port);
        let message = instance_socket(&config).await.unwrap_err().to_string();
        assert!(message.contains("SQL Browser") && message.contains("TCP port"));
    }

    #[test]
    fn dates_and_times_are_iso_8601() {
        assert_eq!(date(0), "0001-01-01");
        assert_eq!(date(DAYS_TO_1900), "1900-01-01");
        assert_eq!(date(738_885), "2024-01-01");
        assert_eq!(date(738_885 + 59), "2024-02-29");
        assert_eq!(time(Time::new(452_961_234_567, 7)), "12:34:56.1234567");
        assert_eq!(time(Time::new(3_661, 0)), "01:01:01");
        let datetime = tiberius::time::DateTime::new(45_290, 300 * 3600 + 1);
        assert_eq!(
            decode(&ColumnData::DateTime(Some(datetime))),
            Value::Text("2024-01-01 01:00:00.003".into())
        );
        // 2024-01-01 23:30 UTC at +02:00 is 01:30 on the next day.
        let utc = DateTime2::new(Date::new(738_885), Time::new(84_600, 0));
        let offset = tiberius::time::DateTimeOffset::new(utc, 120);
        assert_eq!(
            decode(&ColumnData::DateTimeOffset(Some(offset))),
            Value::Text("2024-01-02 01:30:00 +02:00".into())
        );
    }

    #[test]
    fn values_keep_their_types() {
        assert_eq!(decode(&ColumnData::I16(Some(-3))), Value::Int(-3));
        assert_eq!(decode(&ColumnData::Bit(Some(true))), Value::Bool(true));
        assert_eq!(decode(&ColumnData::String(None)), Value::Null);
        let numeric = Numeric::new_with_scale(-1250, 2);
        assert_eq!(
            decode(&ColumnData::Numeric(Some(numeric))),
            Value::Text("-12.50".into())
        );
    }

    #[test]
    fn row_counts_skip_batches_that_must_stand_alone() {
        assert!(counts_rows("UPDATE t SET a = 1 -- a view of it"));
        assert!(counts_rows("SELECT 'CREATE VIEW' FROM t"));
        assert!(!counts_rows("CREATE OR ALTER PROCEDURE p AS SELECT 1"));
        assert!(!counts_rows("create view v as select 1"));
    }

    #[test]
    fn results_are_counted_without_semicolons() {
        assert_eq!(count_results("SELECT * FROM a SELECT * FROM b"), 2);
        assert_eq!(count_results("SELECT 1 UNION ALL SELECT 2; EXEC p"), 2);
        assert_eq!(count_results("WITH t AS (SELECT 1 AS n) SELECT * FROM t"), 1);
        assert_eq!(
            count_results("INSERT INTO a (n) SELECT n FROM b; SELECT * FROM a"),
            1
        );
        assert_eq!(count_results("INSERT INTO a VALUES (1) SELECT * FROM a"), 1);
    }

    #[test]
    fn multi_statement_batch_preserves_dml_rows_affected() {
        assert!(!ends_with_dml("SELECT * FROM items"));
        assert!(!ends_with_dml("UPDATE items SET a = 1; SELECT * FROM items"));
        assert!(ends_with_dml("UPDATE items SET a = 1"));
        assert!(ends_with_dml("SELECT 1; -- mutate\nUPDATE items SET a = 2"));
        assert!(ends_with_dml("SELECT 1; DELETE FROM items WHERE id = 1"));
        assert!(ends_with_dml("SELECT 1; INSERT INTO items VALUES (1)"));
        assert!(ends_with_dml(
            "SELECT 1; MERGE INTO items USING src ON 1=1 WHEN MATCHED THEN DELETE"
        ));

        // Pure SELECT: ignore SELECT's own @@ROWCOUNT.
        assert_eq!(final_rows_affected(true, false, Some(5)), Some(0));
        // Pure DML: keep @@ROWCOUNT.
        assert_eq!(final_rows_affected(false, true, Some(3)), Some(3));
        // Multi-statement SELECT + DML: keep DML's @@ROWCOUNT even though a result set was shown.
        assert_eq!(final_rows_affected(true, true, Some(3)), Some(3));
    }
}
