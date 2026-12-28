//! CastorDB core: database drivers, schema introspection and paged, cancellable
//! query execution. This crate has no GUI dependencies; front-ends talk to it
//! through the asynchronous [`engine`] (request/event channels).

pub mod activity;
pub mod backup;
pub mod browse;
pub mod config;
mod convert;
pub mod design;
pub mod diff;
pub mod driver;
pub mod edits;
pub mod engine;
pub mod error;
pub mod export;
pub mod fake;
pub mod format;
pub mod import;
pub mod insert;
pub mod params;
pub mod permissions;
pub mod plan;
pub mod query;
pub mod routines;
pub mod sample;
pub mod schema;
pub mod search;
pub mod sizes;
pub mod sql;
pub mod structure;
pub mod sync;
pub mod transaction;
pub mod transfer;
pub mod types;

pub use config::{
    ClickHouseConfig, ConnectionConfig, DriverKind, LibSqlConfig, MySqlConfig, OracleConfig, PostgresConfig,
    SqlServerConfig, SshAuth, SshConfig, SslMode,
};
pub use driver::{connect, DatabaseDriver};
pub use error::DbError;
pub use export::ExportFormat;
pub use insert::InsertInto;
pub use query::{QueryCursor, QueryOptions, KEPT_ROWS};
pub use types::{ColumnInfo, ColumnMeta, Page, Row, TableInfo, TableKind, TableRef, Value};

/// Default number of rows per page. Large enough to keep round-trips low,
/// small enough to keep memory flat while browsing.
pub const DEFAULT_PAGE_SIZE: usize = 500;
