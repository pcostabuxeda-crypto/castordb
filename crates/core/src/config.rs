use std::fmt;
use std::path::PathBuf;

/// Supported database engines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DriverKind {
    Sqlite,
    Postgres,
}

impl fmt::Display for DriverKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Sqlite => "SQLite",
            Self::Postgres => "PostgreSQL",
        })
    }
}

/// How to reach a database.
#[derive(Clone, PartialEq, Eq)]
pub enum ConnectionConfig {
    /// A local SQLite file. It must already exist: a DB client should never
    /// silently create an empty database because of a typo in the path.
    Sqlite { path: PathBuf },
    /// A PostgreSQL connection URL, e.g. `postgres://user:pass@localhost:5432/app`.
    Postgres { url: String },
}

impl ConnectionConfig {
    pub fn kind(&self) -> DriverKind {
        match self {
            Self::Sqlite { .. } => DriverKind::Sqlite,
            Self::Postgres { .. } => DriverKind::Postgres,
        }
    }
}

// Manual impl so that passwords embedded in URLs never end up in logs.
impl fmt::Debug for ConnectionConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Sqlite { path } => f.debug_struct("Sqlite").field("path", path).finish(),
            Self::Postgres { .. } => f.debug_struct("Postgres").field("url", &"<redacted>").finish(),
        }
    }
}
