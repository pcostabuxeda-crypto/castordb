//! The common driver interface and the factory that builds a driver from a
//! [`ConnectionConfig`].

mod postgres;
mod sqlite;

use std::sync::Arc;

use async_trait::async_trait;

pub use postgres::PostgresDriver;
pub use sqlite::SqliteDriver;

use crate::config::{ConnectionConfig, DriverKind};
use crate::error::DbError;
use crate::query::{QueryCursor, QueryOptions};
use crate::types::{ColumnInfo, TableInfo, TableRef};

/// Operations every database engine must provide.
///
/// Drivers own a small connection pool, so they are cheap to share behind an
/// `Arc` and can serve introspection while a long query is streaming.
#[async_trait]
pub trait DatabaseDriver: Send + Sync + 'static {
    fn kind(&self) -> DriverKind;

    /// Human-readable name of the connection (file name, host/database...).
    fn label(&self) -> &str;

    /// Tables and views visible to the user, sorted by schema and name.
    async fn list_tables(&self) -> Result<Vec<TableInfo>, DbError>;

    /// Columns of one table or view, in declaration order.
    async fn list_columns(&self, table: &TableRef) -> Result<Vec<ColumnInfo>, DbError>;

    /// Commits the entire reviewed batch or rolls it back on the first failure.
    async fn apply_edits(&self, plan: &crate::edits::EditPlan) -> Result<(), DbError>;

    /// Starts executing `sql` in the background and returns a cursor that
    /// yields its rows page by page. Errors surface through the cursor.
    ///
    /// Must be called from within a tokio runtime.
    fn execute(&self, sql: String, options: QueryOptions) -> QueryCursor;

    /// Closes every pooled connection.
    async fn close(&self);
}

/// Opens a connection pool for `config` and returns it as a trait object.
pub async fn connect(config: &ConnectionConfig) -> Result<Arc<dyn DatabaseDriver>, DbError> {
    match config {
        ConnectionConfig::Sqlite { path } => Ok(Arc::new(SqliteDriver::open(path).await?)),
        ConnectionConfig::Postgres(config) => Ok(Arc::new(PostgresDriver::connect(config).await?)),
    }
}
