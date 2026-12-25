use std::path::PathBuf;

/// Every fallible operation in the core returns this error type.
#[derive(Debug, thiserror::Error)]
pub enum DbError {
    #[error("{0}")]
    Sqlx(#[from] sqlx::Error),

    #[error("{0}")]
    DuckDb(#[from] duckdb::Error),

    /// A SQL Server error, with the server's own message when it sent one.
    #[error("{0}")]
    SqlServer(String),

    /// A ClickHouse error, with the server's own message when it sent one.
    #[error("{0}")]
    ClickHouse(String),

    /// An Oracle error, with the server's own message when it sent one.
    #[error("{0}")]
    Oracle(String),

    /// A libSQL error, with the server's own message when it sent one.
    #[error("{0}")]
    LibSql(String),

    #[error("database file not found: {}", .0.display())]
    FileNotFound(PathBuf),

    #[error("Read-only connection. Run one SELECT, WITH or VALUES statement at a time.")]
    ReadOnly,

    #[error("not connected to a database")]
    NotConnected,

    #[error("{0}")]
    Edit(&'static str),

    #[error("{0}")]
    InvalidConfig(String),

    #[error("SSH tunnel: {0}")]
    Ssh(String),

    /// The SSH server's key is in neither `known_hosts` nor the connection:
    /// the user must compare `fingerprint` with the real one before trusting it.
    #[error("SSH tunnel: {host} has an unknown host key {fingerprint}")]
    UnknownHostKey { host: String, fingerprint: String },

    /// `verify-full` did not accept the server's certificate.
    #[error("{0}")]
    Certificate(String),

    #[error("could not reach the server within {0} seconds")]
    ConnectTimeout(u64),

    /// The query to stop has already ended, or its id belongs to another one.
    #[error("That query has already finished.")]
    Finished,

    #[error("query cancelled")]
    Cancelled,

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("CSV error: {0}")]
    Csv(#[from] csv::Error),

    /// A result the chosen export format cannot hold, or an Excel or Parquet writer error.
    #[error("{0}")]
    Export(String),

    /// A CSV value that does not fit its column, or an impossible import plan.
    #[error("{0}")]
    Import(String),

    #[error("internal error: {0}")]
    Internal(String),
}

impl From<tiberius::error::Error> for DbError {
    fn from(error: tiberius::error::Error) -> Self {
        match error {
            tiberius::error::Error::Server(token) => Self::SqlServer(token.message().to_owned()),
            other => Self::SqlServer(other.to_string()),
        }
    }
}

impl DbError {
    pub fn is_cancelled(&self) -> bool {
        matches!(self, Self::Cancelled)
    }
}
