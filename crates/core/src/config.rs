use std::fmt;
use std::path::PathBuf;

use percent_encoding::percent_decode_str;
use url::Url;

use crate::error::DbError;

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
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectionConfig {
    /// A local SQLite file. It must already exist: a DB client should never
    /// silently create an empty database because of a typo in the path.
    Sqlite {
        path: PathBuf,
    },
    Postgres(PostgresConfig),
}

impl ConnectionConfig {
    pub fn kind(&self) -> DriverKind {
        match self {
            Self::Sqlite { .. } => DriverKind::Sqlite,
            Self::Postgres(_) => DriverKind::Postgres,
        }
    }
}

/// TLS policy for PostgreSQL connections.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SslMode {
    Disable,
    /// Use TLS when the server offers it (libpq's default).
    #[default]
    Prefer,
    Require,
}

impl SslMode {
    pub const ALL: [SslMode; 3] = [Self::Disable, Self::Prefer, Self::Require];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Disable => "disable",
            Self::Prefer => "prefer",
            Self::Require => "require",
        }
    }
}

impl fmt::Display for SslMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// PostgreSQL connection parameters, entered as separate fields so that
/// passwords never need URL-escaping and never appear in a URL.
#[derive(Clone, PartialEq, Eq)]
pub struct PostgresConfig {
    pub host: String,
    pub port: u16,
    pub database: String,
    pub user: String,
    /// `None` lets libpq-style sources (`PGPASSWORD`, `.pgpass`) provide it.
    pub password: Option<String>,
    pub ssl_mode: SslMode,
}

impl PostgresConfig {
    pub const DEFAULT_PORT: u16 = 5432;

    /// Parses a `postgres://user:password@host:port/database?sslmode=...` URL,
    /// as given by most hosting providers.
    pub fn from_url(input: &str) -> Result<Self, DbError> {
        let invalid = |reason: &str| DbError::InvalidConfig(format!("invalid PostgreSQL URL: {reason}"));
        let url = Url::parse(input.trim()).map_err(|error| invalid(&error.to_string()))?;
        if !matches!(url.scheme(), "postgres" | "postgresql") {
            return Err(invalid("the scheme must be postgres:// or postgresql://"));
        }
        let host = url
            .host_str()
            .filter(|host| !host.is_empty())
            .ok_or_else(|| invalid("missing host"))?;
        let decode = |text: &str| percent_decode_str(text).decode_utf8_lossy().into_owned();

        let mut ssl_mode = SslMode::default();
        for (key, value) in url.query_pairs() {
            if key == "sslmode" {
                ssl_mode = match value.as_ref() {
                    "disable" => SslMode::Disable,
                    "allow" | "prefer" => SslMode::Prefer,
                    "require" | "verify-ca" | "verify-full" => SslMode::Require,
                    other => return Err(invalid(&format!("unknown sslmode `{other}`"))),
                };
            }
        }

        let database = decode(url.path().trim_start_matches('/'));
        let user = decode(url.username());
        Ok(Self {
            host: host.trim_start_matches('[').trim_end_matches(']').to_owned(),
            port: url.port().unwrap_or(Self::DEFAULT_PORT),
            database: if database.is_empty() {
                "postgres".to_owned()
            } else {
                database
            },
            user: if user.is_empty() {
                "postgres".to_owned()
            } else {
                user
            },
            password: url.password().map(decode),
            ssl_mode,
        })
    }

    /// `user@host:port/database`, safe to display (no password).
    pub fn label(&self) -> String {
        format!("{}@{}:{}/{}", self.user, self.host, self.port, self.database)
    }
}

impl Default for PostgresConfig {
    fn default() -> Self {
        Self {
            host: "localhost".to_owned(),
            port: Self::DEFAULT_PORT,
            database: "postgres".to_owned(),
            user: "postgres".to_owned(),
            password: None,
            ssl_mode: SslMode::default(),
        }
    }
}

// Manual impl so that passwords never end up in logs.
impl fmt::Debug for PostgresConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PostgresConfig")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("database", &self.database)
            .field("user", &self.user)
            .field("password", &self.password.as_ref().map(|_| "<redacted>"))
            .field("ssl_mode", &self.ssl_mode)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_full_url_with_escaped_password() {
        let config = PostgresConfig::from_url(
            "postgresql://app%40corp:p%40ss%3Aw0rd@db.example.com:6543/sales?sslmode=require",
        )
        .expect("valid url");
        assert_eq!(config.host, "db.example.com");
        assert_eq!(config.port, 6543);
        assert_eq!(config.database, "sales");
        assert_eq!(config.user, "app@corp");
        assert_eq!(config.password.as_deref(), Some("p@ss:w0rd"));
        assert_eq!(config.ssl_mode, SslMode::Require);
        assert_eq!(config.label(), "app@corp@db.example.com:6543/sales");
    }

    #[test]
    fn fills_defaults() {
        let config = PostgresConfig::from_url("postgres://localhost").expect("valid url");
        assert_eq!(config.port, 5432);
        assert_eq!(config.database, "postgres");
        assert_eq!(config.user, "postgres");
        assert_eq!(config.password, None);
        assert_eq!(config.ssl_mode, SslMode::Prefer);
    }

    #[test]
    fn rejects_other_schemes_and_bad_sslmode() {
        assert!(PostgresConfig::from_url("mysql://localhost/db").is_err());
        assert!(PostgresConfig::from_url("postgres://localhost/db?sslmode=maybe").is_err());
        assert!(PostgresConfig::from_url("not a url").is_err());
    }

    #[test]
    fn debug_never_prints_the_password() {
        let config = PostgresConfig {
            password: Some("hunter2".into()),
            ..PostgresConfig::default()
        };
        let printed = format!("{:?}", ConnectionConfig::Postgres(config));
        assert!(!printed.contains("hunter2"), "{printed}");
        assert!(printed.contains("<redacted>"));
    }
}
