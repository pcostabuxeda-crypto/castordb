//! The common driver interface and the factory that builds a driver from a
//! [`ConnectionConfig`].

mod clickhouse;
mod duckdb;
mod http;
mod libsql;
mod mysql;
pub(crate) mod oracle;
mod postgres;
mod sqlite;
pub(crate) mod sqlserver;
mod ssh;
mod tls;

use std::sync::Arc;

use async_trait::async_trait;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

pub use clickhouse::ClickHouseDriver;
pub use duckdb::DuckDbDriver;
pub use libsql::LibSqlDriver;
pub use mysql::MySqlDriver;
pub use oracle::OracleDriver;
pub use postgres::PostgresDriver;
pub use sqlite::SqliteDriver;
pub use sqlserver::SqlServerDriver;
pub use ssh::Tunnel;

use crate::config::{ConnectionConfig, DriverKind};
use crate::error::DbError;
use crate::import::ImportBatch;
use crate::query::{QueryCursor, QueryOptions};
use crate::transaction::Session;
use crate::types::{ColumnInfo, TableInfo, TableRef};

/// Operations every database engine must provide.
///
/// Drivers own a small connection pool, so they are cheap to share behind an
/// `Arc` and can serve introspection while a long query is streaming.
#[async_trait]
pub trait DatabaseDriver: Send + Sync + 'static {
    fn kind(&self) -> DriverKind;

    /// True for protected pools. Check before starting any CSV file work.
    fn is_read_only(&self) -> bool {
        false
    }

    /// Human-readable name of the connection (file name, host/database...).
    fn label(&self) -> &str;

    /// Tables and views visible to the user, sorted by schema and name.
    async fn list_tables(&self) -> Result<Vec<TableInfo>, DbError>;

    /// Columns of one table or view, in declaration order.
    async fn list_columns(&self, table: &TableRef) -> Result<Vec<ColumnInfo>, DbError>;

    /// Ask the planner for estimates without running the underlying statement.
    async fn explain(&self, _sql: &str) -> Result<Vec<crate::plan::Step>, DbError> {
        Err(DbError::InvalidConfig(
            "Query plans are unavailable for this driver.".into(),
        ))
    }

    /// Loads the accessible tables, columns and foreign key pairs in bulk.
    async fn schema(&self) -> Result<crate::schema::Schema, DbError> {
        Err(DbError::InvalidConfig(
            "Schema diagrams are unavailable for this driver.".into(),
        ))
    }

    /// Keys, indexes, triggers and definition of one table or view.
    async fn structure(&self, _table: &TableRef) -> Result<crate::structure::Structure, DbError> {
        Err(DbError::InvalidConfig(
            "Table structure is unavailable for this driver.".into(),
        ))
    }

    /// Queries running on the server now, the longest first, without this
    /// one. A user with few permissions sees only their own.
    async fn running_queries(&self) -> Result<Vec<crate::activity::Running>, DbError> {
        Err(DbError::InvalidConfig(
            "Active queries are unavailable for this driver.".into(),
        ))
    }

    /// Asks the server to stop a query from [`Self::running_queries`].
    async fn stop_query(&self, _id: &str) -> Result<(), DbError> {
        Err(DbError::InvalidConfig(
            "Active queries are unavailable for this driver.".into(),
        ))
    }

    /// Opens a transaction on a connection of its own, which never returns to
    /// the pool. See [`crate::transaction`].
    async fn begin(&self) -> Result<Box<dyn Session>, DbError> {
        Err(DbError::InvalidConfig(
            "Transactions are unavailable for this driver.".into(),
        ))
    }

    /// Commits the entire reviewed batch or rolls it back on the first failure.
    async fn apply_edits(&self, plan: &crate::edits::EditPlan) -> Result<(), DbError>;

    /// Starts executing `sql` in the background and returns a cursor that
    /// yields its rows page by page. Errors surface through the cursor.
    ///
    /// Must be called from within a tokio runtime.
    fn execute(&self, sql: String, options: QueryOptions) -> QueryCursor;

    /// In one transaction: runs `setup` (e.g. `CREATE TABLE`), then writes
    /// every batch from `rows` into `columns` of `table`. Commits only when
    /// the reader sends [`ImportBatch::Done`]; any error, a reader that
    /// stops early or `cancel` rolls everything back. Returns the rows written.
    /// ClickHouse has no transactions: there, rows already sent stay. Oracle
    /// cannot roll `setup` back, so its driver drops the new table instead.
    async fn import(
        &self,
        setup: Option<String>,
        table: &TableRef,
        columns: &[String],
        rows: mpsc::Receiver<ImportBatch>,
        cancel: &CancellationToken,
    ) -> Result<u64, DbError>;

    /// Closes every pooled connection.
    async fn close(&self);
}

/// Opens a connection pool for `config` and returns it as a trait object.
pub async fn connect(config: &ConnectionConfig) -> Result<Arc<dyn DatabaseDriver>, DbError> {
    connect_with_access(config, false).await
}

/// Open a new pool with immutable access settings for its lifetime. A
/// configured SSH tunnel opens first and closes with the returned driver.
pub async fn connect_with_access(
    config: &ConnectionConfig,
    read_only: bool,
) -> Result<Arc<dyn DatabaseDriver>, DbError> {
    if let ConnectionConfig::SqlServer(server) = config {
        crate::config::SqlServerConfig::server_parts(&server.host, server.ssh.is_some())?;
    }
    let Some((ssh, host, port)) = config.ssh() else {
        return connect_direct(config, read_only, None)
            .await
            .map_err(tls::explain);
    };
    let tunnel = Tunnel::open(ssh, host, port).await?;
    Ok(Arc::new(ssh::TunneledDriver {
        inner: connect_direct(config, read_only, Some(tunnel.local_port()))
            .await
            .map_err(tls::explain)?,
        label: format!("{} via {}", config.label(), ssh.host),
        tunnel,
    }))
}

/// With `tunnel`, a server is reached at that local port. It keeps its own host
/// name, which is the one its certificate must have.
async fn connect_direct(
    config: &ConnectionConfig,
    read_only: bool,
    tunnel: Option<u16>,
) -> Result<Arc<dyn DatabaseDriver>, DbError> {
    match config {
        ConnectionConfig::DuckDb { path } => {
            Ok(Arc::new(DuckDbDriver::open_with_access(path, read_only).await?))
        }
        ConnectionConfig::Sqlite { path } => {
            Ok(Arc::new(SqliteDriver::open_with_access(path, read_only).await?))
        }
        ConnectionConfig::MySql(config) => Ok(Arc::new(
            MySqlDriver::connect_with_access(config, read_only, tunnel).await?,
        )),
        ConnectionConfig::SqlServer(config) => Ok(Arc::new(
            SqlServerDriver::connect_with_access(config, read_only, tunnel).await?,
        )),
        ConnectionConfig::ClickHouse(config) => Ok(Arc::new(
            ClickHouseDriver::connect_with_access(config, read_only, tunnel).await?,
        )),
        ConnectionConfig::Oracle(config) => Ok(Arc::new(
            OracleDriver::connect_with_access(config, read_only, tunnel).await?,
        )),
        ConnectionConfig::LibSql(config) => Ok(Arc::new(
            LibSqlDriver::connect_with_access(config, read_only, tunnel).await?,
        )),
        ConnectionConfig::Postgres(config) => Ok(Arc::new(
            PostgresDriver::connect_with_access(config, read_only, tunnel).await?,
        )),
    }
}
