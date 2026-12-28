use std::fmt;
use std::path::PathBuf;

use percent_encoding::percent_decode_str;
use url::Url;

use crate::error::DbError;

/// Supported database engines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DriverKind {
    Sqlite,
    DuckDb,
    Postgres,
    MySql,
    SqlServer,
    ClickHouse,
    Oracle,
    /// A server with SQLite's SQL, such as a Turso database.
    LibSql,
}

impl DriverKind {
    /// Do its SQL and its catalog follow SQLite's rules?
    pub fn is_sqlite(self) -> bool {
        matches!(self, Self::Sqlite | Self::LibSql)
    }
}

impl fmt::Display for DriverKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Sqlite => "SQLite",
            Self::DuckDb => "DuckDB",
            Self::Postgres => "PostgreSQL",
            Self::MySql => "MySQL",
            Self::SqlServer => "SQL Server",
            Self::ClickHouse => "ClickHouse",
            Self::Oracle => "Oracle",
            Self::LibSql => "libSQL",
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
    /// An existing local file or a private `:memory:` database.
    DuckDb {
        path: PathBuf,
    },
    Postgres(PostgresConfig),
    MySql(MySqlConfig),
    SqlServer(SqlServerConfig),
    ClickHouse(ClickHouseConfig),
    Oracle(OracleConfig),
    LibSql(LibSqlConfig),
}

impl ConnectionConfig {
    pub fn kind(&self) -> DriverKind {
        match self {
            Self::Sqlite { .. } => DriverKind::Sqlite,
            Self::DuckDb { .. } => DriverKind::DuckDb,
            Self::Postgres(_) => DriverKind::Postgres,
            Self::MySql(_) => DriverKind::MySql,
            Self::SqlServer(_) => DriverKind::SqlServer,
            Self::ClickHouse(_) => DriverKind::ClickHouse,
            Self::Oracle(_) => DriverKind::Oracle,
            Self::LibSql(_) => DriverKind::LibSql,
        }
    }

    /// The SSH tunnel to open first, with the database host and port it forwards to.
    pub fn ssh(&self) -> Option<(&SshConfig, &str, u16)> {
        let (ssh, host, port) = match self {
            Self::Postgres(c) => (&c.ssh, &c.host, c.port),
            Self::MySql(c) => (&c.ssh, &c.host, c.port),
            Self::SqlServer(c) => (&c.ssh, &c.host, c.port),
            Self::ClickHouse(c) => (&c.ssh, &c.host, c.port),
            Self::Oracle(c) => (&c.ssh, &c.host, c.port),
            Self::LibSql(c) => (&c.ssh, &c.host, c.port),
            Self::Sqlite { .. } | Self::DuckDb { .. } => return None,
        };
        ssh.as_ref().map(|ssh| (ssh, host.as_str(), port))
    }

    /// `user@host:port/database` (or the file), safe to display.
    pub fn label(&self) -> String {
        match self {
            Self::Sqlite { path } | Self::DuckDb { path } => path.display().to_string(),
            Self::Postgres(c) => c.label(),
            Self::MySql(c) => c.label(),
            Self::SqlServer(c) => c.label(),
            Self::ClickHouse(c) => c.label(),
            Self::Oracle(c) => c.label(),
            Self::LibSql(c) => c.label(),
        }
    }
}

/// TLS policy for network connections.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SslMode {
    Disable,
    /// Use TLS when the server offers it (libpq's default).
    #[default]
    Prefer,
    /// Always use TLS, but accept any certificate.
    Require,
    /// Also check that a trusted authority issued the certificate for this host.
    VerifyFull,
}

impl SslMode {
    pub const ALL: [SslMode; 4] = [Self::Disable, Self::Prefer, Self::Require, Self::VerifyFull];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Disable => "disable",
            Self::Prefer => "prefer",
            Self::Require => "require",
            Self::VerifyFull => "verify-full",
        }
    }
}

impl fmt::Display for SslMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// An SSH server that forwards the database connection (`ssh -L`).
#[derive(Clone, PartialEq, Eq)]
pub struct SshConfig {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub auth: SshAuth,
    /// SHA-256 fingerprint (`SHA256:...`) the user accepted for this server.
    /// Checked when `~/.ssh/known_hosts` does not list the host.
    pub host_key: Option<String>,
}

impl SshConfig {
    pub const DEFAULT_PORT: u16 = 22;
}

#[derive(Clone, PartialEq, Eq)]
pub enum SshAuth {
    Password(String),
    /// An OpenSSH, PEM or PKCS#8 private key file.
    PrivateKey {
        path: PathBuf,
        passphrase: Option<String>,
    },
}

impl fmt::Debug for SshConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SshConfig")
            .field("target", &format!("{}@{}:{}", self.user, self.host, self.port))
            .field("auth", &self.auth)
            .field("host_key", &self.host_key)
            .finish()
    }
}

// Manual impl so that SSH secrets never end up in logs.
impl fmt::Debug for SshAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Password(_) => f.write_str("Password(<redacted>)"),
            Self::PrivateKey { path, passphrase } => f
                .debug_struct("PrivateKey")
                .field("path", path)
                .field("passphrase", &passphrase.as_ref().map(|_| "<redacted>"))
                .finish(),
        }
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
    /// PEM file with the CA to trust besides the system's, for [`SslMode::VerifyFull`].
    pub ca_file: Option<PathBuf>,
    pub ssh: Option<SshConfig>,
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
        let mut ca_file = None;
        for (key, value) in url.query_pairs() {
            if key == "sslmode" {
                ssl_mode = match value.as_ref() {
                    "disable" => SslMode::Disable,
                    "allow" | "prefer" => SslMode::Prefer,
                    "require" => SslMode::Require,
                    // `verify-ca` skips the host name: be strict instead of adding a weaker mode.
                    "verify-ca" | "verify-full" => SslMode::VerifyFull,
                    other => return Err(invalid(&format!("unknown sslmode `{other}`"))),
                };
            } else if key == "sslrootcert" {
                ca_file = root_cert(&value);
            }
        }
        let ssl_mode = with_root_cert(ssl_mode, &ca_file);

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
            ca_file,
            ssh: None,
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
            ca_file: None,
            ssh: None,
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
            .field("ca_file", &self.ca_file)
            .field("ssh", &self.ssh)
            .finish()
    }
}

/// One database per session. Both URL schemes use the MySQL wire protocol.
#[derive(Clone, PartialEq, Eq)]
pub struct MySqlConfig {
    pub host: String,
    pub port: u16,
    pub database: String,
    pub user: String,
    pub password: Option<String>,
    pub ssl_mode: SslMode,
    /// PEM file with the CA to trust besides the system's, for [`SslMode::VerifyFull`].
    pub ca_file: Option<PathBuf>,
    pub ssh: Option<SshConfig>,
}

impl Default for MySqlConfig {
    fn default() -> Self {
        Self {
            host: "localhost".into(),
            port: Self::DEFAULT_PORT,
            database: String::new(),
            user: "root".into(),
            password: None,
            ssl_mode: SslMode::Prefer,
            ca_file: None,
            ssh: None,
        }
    }
}

impl MySqlConfig {
    pub const DEFAULT_PORT: u16 = 3306;

    pub fn from_url(input: &str) -> Result<Self, DbError> {
        server_url(input, ["mysql", "mariadb"], "MySQL", Self::default())
    }

    pub fn label(&self) -> String {
        format!("{}@{}:{}/{}", self.user, self.host, self.port, self.database)
    }
}

/// Parses `scheme://user:password@host:port/database?sslmode=...` for the
/// servers that share [`MySqlConfig`]'s fields; `defaults` fills the gaps.
fn server_url(
    input: &str,
    schemes: [&str; 2],
    engine: &str,
    defaults: MySqlConfig,
) -> Result<MySqlConfig, DbError> {
    let invalid = || {
        DbError::InvalidConfig(format!(
            "Use {}:// or {}:// with a host and database.",
            schemes[0], schemes[1]
        ))
    };
    let url = Url::parse(input.trim()).map_err(|_| invalid())?;
    if !schemes.contains(&url.scheme()) || url.fragment().is_some() {
        return Err(invalid());
    }
    let decode = |s: &str| percent_decode_str(s).decode_utf8_lossy().into_owned();
    let host = url.host_str().filter(|h| !h.is_empty()).ok_or_else(invalid)?;
    let database = decode(url.path().trim_start_matches('/'));
    if database.is_empty() || database.contains(['/', '\0']) || url.port() == Some(0) {
        return Err(invalid());
    }
    let mut config = MySqlConfig {
        host: host.trim_start_matches('[').trim_end_matches(']').into(),
        port: url.port().unwrap_or(defaults.port),
        database,
        password: url.password().map(decode),
        ..defaults
    };
    if !url.username().is_empty() {
        config.user = decode(url.username());
    }
    for (key, value) in url.query_pairs() {
        match key.to_ascii_lowercase().as_str() {
            "sslmode" | "ssl-mode" | "ssl_mode" => {
                config.ssl_mode = match value.to_ascii_lowercase().as_str() {
                    "disable" | "disabled" => SslMode::Disable,
                    "prefer" | "preferred" => SslMode::Prefer,
                    "require" | "required" => SslMode::Require,
                    "verify-ca" | "verify_ca" | "verify-full" | "verify_identity" => SslMode::VerifyFull,
                    _ => {
                        return Err(DbError::InvalidConfig(format!(
                            "Unsupported {engine} SSL mode. Choose disable, prefer, require or verify-full."
                        )))
                    }
                }
            }
            "sslrootcert" | "ssl-ca" | "ssl_ca" => config.ca_file = root_cert(&value),
            _ => {
                return Err(DbError::InvalidConfig(format!(
                    "Unsupported {engine} URL option. Only sslmode and sslrootcert are supported."
                )))
            }
        }
    }
    config.ssl_mode = with_root_cert(config.ssl_mode, &config.ca_file);
    Ok(config)
}

/// The `sslrootcert` of a URL. `system` names the certificates that are always trusted.
fn root_cert(value: &str) -> Option<PathBuf> {
    (!matches!(value, "" | "system")).then(|| value.into())
}

/// Like libpq, `require` checks the certificate when the URL names a CA for it.
fn with_root_cert(mode: SslMode, ca_file: &Option<PathBuf>) -> SslMode {
    match mode {
        SslMode::Require if ca_file.is_some() => SslMode::VerifyFull,
        mode => mode,
    }
}

/// SQL Server login. A host of the form `server\instance` uses SQL Browser
/// instead of the TCP port. Only Windows can use the current session login.
/// TLS follows libpq's meaning: `prefer` and `require` encrypt without
/// verifying the certificate, so self-signed servers work.
#[derive(Clone, PartialEq, Eq)]
pub struct SqlServerConfig {
    pub host: String,
    pub windows_auth: bool,
    pub port: u16,
    pub database: String,
    pub user: String,
    pub password: Option<String>,
    pub ssl_mode: SslMode,
    /// PEM file with the CA to trust besides the system's, for [`SslMode::VerifyFull`].
    pub ca_file: Option<PathBuf>,
    pub ssh: Option<SshConfig>,
}

impl Default for SqlServerConfig {
    fn default() -> Self {
        Self {
            host: "localhost".into(),
            windows_auth: false,
            port: Self::DEFAULT_PORT,
            database: String::new(),
            user: "sa".into(),
            password: None,
            ssl_mode: SslMode::Prefer,
            ca_file: None,
            ssh: None,
        }
    }
}

impl SqlServerConfig {
    pub const DEFAULT_PORT: u16 = 1433;

    pub fn from_url(input: &str) -> Result<Self, DbError> {
        // A backslash is not a valid URL host character. Normalize the form
        // typed in a shell as well as accepting a percent-encoded separator.
        let input = input.replace('\\', "%5C");
        let defaults = MySqlConfig {
            // Distinguish an omitted port from an explicit :1433.
            port: 0,
            user: "sa".into(),
            ..MySqlConfig::default()
        };
        let MySqlConfig {
            host,
            port,
            database,
            user,
            password,
            ssl_mode,
            ca_file,
            ..
        } = server_url(&input, ["sqlserver", "mssql"], "SQL Server", defaults)?;
        let host = percent_decode_str(&host)
            .decode_utf8()
            .map_err(|_| DbError::InvalidConfig("Invalid SQL Server host encoding".into()))?
            .into_owned();
        if Self::server_parts(&host, false)?.1.is_some() && port != 0 {
            return Err(DbError::InvalidConfig(
                "Specify a SQL Server instance or a TCP port, not both.".into(),
            ));
        }
        Ok(Self {
            host,
            windows_auth: false,
            port: if port == 0 { Self::DEFAULT_PORT } else { port },
            database,
            user,
            password,
            ssl_mode,
            ca_file,
            ssh: None,
        })
    }

    /// Validate before opening a tunnel or looking up the server.
    pub fn server_parts(host: &str, ssh: bool) -> Result<(&str, Option<&str>), DbError> {
        let (server, instance) = match host.split_once('\\') {
            Some((server, instance)) => (server, Some(instance)),
            None => (host, None),
        };
        if server.is_empty()
            || server.contains(['/', '@', '?', '#', '\0'])
            || server.chars().any(char::is_whitespace)
            || instance.is_some_and(|name| {
                name.is_empty()
                    || name.contains(['\\', '/', ':', '@', '?', '#', '\0'])
                    || name.chars().any(char::is_whitespace)
            })
        {
            return Err(DbError::InvalidConfig(
                r"Enter a SQL Server host or server\instance.".into(),
            ));
        }
        if instance.is_some() && ssh {
            return Err(DbError::InvalidConfig(
                "SQL Browser cannot discover a named instance through SSH. Remove the instance name and enter its TCP port.".into(),
            ));
        }
        // SQL Server tools use .\INSTANCE for a local named instance.
        let server = if server == "." && instance.is_some() {
            "localhost"
        } else {
            server
        };
        Ok((server, instance))
    }

    pub fn label(&self) -> String {
        let login = if self.windows_auth { "Windows" } else { &self.user };
        if self.host.contains('\\') {
            format!("{login}@{}/{}", self.host, self.database)
        } else {
            format!("{login}@{}:{}/{}", self.host, self.port, self.database)
        }
    }
}

/// The HTTP interface of a ClickHouse server, one database per session. TLS
/// has its own port; `prefer` tries it and falls back to plain HTTP.
#[derive(Clone, PartialEq, Eq)]
pub struct ClickHouseConfig {
    pub host: String,
    pub port: u16,
    pub database: String,
    pub user: String,
    pub password: Option<String>,
    pub ssl_mode: SslMode,
    /// PEM file with the CA to trust besides the system's, for [`SslMode::VerifyFull`].
    pub ca_file: Option<PathBuf>,
    pub ssh: Option<SshConfig>,
}

impl Default for ClickHouseConfig {
    fn default() -> Self {
        Self {
            host: "localhost".into(),
            port: Self::DEFAULT_PORT,
            database: "default".into(),
            user: "default".into(),
            password: None,
            ssl_mode: SslMode::Prefer,
            ca_file: None,
            ssh: None,
        }
    }
}

impl ClickHouseConfig {
    pub const DEFAULT_PORT: u16 = 8123;
    pub const DEFAULT_TLS_PORT: u16 = 8443;

    pub fn from_url(input: &str) -> Result<Self, DbError> {
        let defaults = MySqlConfig {
            port: 0,
            user: "default".into(),
            ..MySqlConfig::default()
        };
        let MySqlConfig {
            host,
            port,
            database,
            user,
            password,
            ssl_mode,
            ca_file,
            ..
        } = server_url(input, ["clickhouse", "ch"], "ClickHouse", defaults)?;
        Ok(Self {
            host,
            port: match (port, ssl_mode) {
                (0, SslMode::Require | SslMode::VerifyFull) => Self::DEFAULT_TLS_PORT,
                (0, _) => Self::DEFAULT_PORT,
                _ => port,
            },
            database,
            user,
            password,
            ssl_mode,
            ca_file,
            ssh: None,
        })
    }

    pub fn label(&self) -> String {
        format!("{}@{}:{}/{}", self.user, self.host, self.port, self.database)
    }
}

/// An Oracle server and one of its services (`database`), such as `FREEPDB1`.
/// TLS has its own port; `prefer` tries it and falls back to a plain connection.
#[derive(Clone, PartialEq, Eq)]
pub struct OracleConfig {
    pub host: String,
    pub port: u16,
    pub database: String,
    pub user: String,
    pub password: Option<String>,
    pub ssl_mode: SslMode,
    /// PEM file with the CA to trust besides the system's, for [`SslMode::VerifyFull`].
    pub ca_file: Option<PathBuf>,
    pub ssh: Option<SshConfig>,
}

impl Default for OracleConfig {
    fn default() -> Self {
        Self {
            host: "localhost".into(),
            port: Self::DEFAULT_PORT,
            database: String::new(),
            user: "system".into(),
            password: None,
            ssl_mode: SslMode::Prefer,
            ca_file: None,
            ssh: None,
        }
    }
}

impl OracleConfig {
    pub const DEFAULT_PORT: u16 = 1521;

    pub fn from_url(input: &str) -> Result<Self, DbError> {
        let defaults = MySqlConfig {
            port: Self::DEFAULT_PORT,
            user: "system".into(),
            ..MySqlConfig::default()
        };
        let MySqlConfig {
            host,
            port,
            database,
            user,
            password,
            ssl_mode,
            ca_file,
            ..
        } = server_url(input, ["oracle", "oracledb"], "Oracle", defaults)?;
        Ok(Self {
            host,
            port,
            database,
            user,
            password,
            ssl_mode,
            ca_file,
            ssh: None,
        })
    }

    pub fn label(&self) -> String {
        format!("{}@{}:{}/{}", self.user, self.host, self.port, self.database)
    }
}

/// A libSQL server: a Turso database or `sqld`. The address is the whole target,
/// and a token takes the place of the user and password.
#[derive(Clone, PartialEq, Eq)]
pub struct LibSqlConfig {
    pub host: String,
    pub port: u16,
    pub token: Option<String>,
    /// Checks the certificate unless told otherwise, like Turso's own clients.
    pub ssl_mode: SslMode,
    /// PEM file with the CA to trust besides the system's, for [`SslMode::VerifyFull`].
    pub ca_file: Option<PathBuf>,
    pub ssh: Option<SshConfig>,
}

impl Default for LibSqlConfig {
    fn default() -> Self {
        Self {
            host: "localhost".into(),
            port: Self::DEFAULT_PORT,
            token: None,
            ssl_mode: SslMode::VerifyFull,
            ca_file: None,
            ssh: None,
        }
    }
}

impl LibSqlConfig {
    pub const DEFAULT_PORT: u16 = 443;

    /// Parses `libsql://host?authToken=...`, or the `https://` and `http://`
    /// addresses of the same server.
    pub fn from_url(input: &str) -> Result<Self, DbError> {
        let error = |text: &str| Err(DbError::InvalidConfig(text.into()));
        let invalid = "Enter a libSQL URL such as libsql://database-org.turso.io?authToken=TOKEN";
        let Ok(url) = Url::parse(input.trim()) else {
            return error(invalid);
        };
        let (default_port, ssl_mode) = match url.scheme() {
            "libsql" | "https" => (Self::DEFAULT_PORT, SslMode::VerifyFull),
            "http" => (80, SslMode::Disable),
            _ => return error(invalid),
        };
        let host = url.host_str().unwrap_or_default();
        if host.is_empty() || !matches!(url.path(), "" | "/") || url.port() == Some(0) {
            return error(invalid);
        }
        if !url.username().is_empty() || url.password().is_some() {
            return error("libSQL uses a token instead of a user and password. Add it as ?authToken=TOKEN");
        }
        let mut config = Self {
            host: host.trim_start_matches('[').trim_end_matches(']').into(),
            port: url.port().unwrap_or(default_port),
            ssl_mode,
            ..Self::default()
        };
        for (key, value) in url.query_pairs() {
            match (key.to_ascii_lowercase().as_str(), &*value) {
                ("authtoken", _) => config.token = Some(value.into_owned()),
                ("tls", "0") => config.ssl_mode = SslMode::Disable,
                ("tls", "1") => {}
                ("sslmode", "disable") => config.ssl_mode = SslMode::Disable,
                ("sslmode", "prefer") => config.ssl_mode = SslMode::Prefer,
                ("sslmode", "require") => config.ssl_mode = SslMode::Require,
                ("sslmode", "verify-ca" | "verify-full") => config.ssl_mode = SslMode::VerifyFull,
                ("sslrootcert", _) => config.ca_file = root_cert(&value),
                _ => {
                    return error(
                        "Unsupported libSQL URL option. Only authToken, tls, sslmode and sslrootcert are supported.",
                    )
                }
            }
        }
        config.ssl_mode = with_root_cert(config.ssl_mode, &config.ca_file);
        Ok(config)
    }

    pub fn label(&self) -> String {
        match self.port {
            Self::DEFAULT_PORT => self.host.clone(),
            port => format!("{}:{port}", self.host),
        }
    }
}

impl fmt::Debug for LibSqlConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LibSqlConfig")
            .field("target", &self.label())
            .field("ssl_mode", &self.ssl_mode)
            .field("ca_file", &self.ca_file)
            .field("ssh", &self.ssh)
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for OracleConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OracleConfig")
            .field("target", &self.label())
            .field("ssl_mode", &self.ssl_mode)
            .field("ca_file", &self.ca_file)
            .field("ssh", &self.ssh)
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for ClickHouseConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClickHouseConfig")
            .field("target", &self.label())
            .field("ssl_mode", &self.ssl_mode)
            .field("ca_file", &self.ca_file)
            .field("ssh", &self.ssh)
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for SqlServerConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SqlServerConfig")
            .field("target", &self.label())
            .field("ssl_mode", &self.ssl_mode)
            .field("ca_file", &self.ca_file)
            .field("ssh", &self.ssh)
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for MySqlConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MySqlConfig")
            .field("target", &self.label())
            .field("ssl_mode", &self.ssl_mode)
            .field("ca_file", &self.ca_file)
            .field("ssh", &self.ssh)
            .finish_non_exhaustive()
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
    fn mysql_urls_parse_both_schemes_and_hide_the_password() {
        let config =
            MySqlConfig::from_url("mariadb://app:p%40ss@db.example:3307/shop?sslmode=require").unwrap();
        assert_eq!(
            (config.host.as_str(), config.port, config.database.as_str()),
            ("db.example", 3307, "shop")
        );
        assert_eq!(
            (config.user.as_str(), config.password.as_deref()),
            ("app", Some("p@ss"))
        );
        assert_eq!(config.ssl_mode, SslMode::Require);
        assert!(!format!("{config:?}").contains("p@ss"));
        let defaults = MySqlConfig::from_url("mysql://localhost/shop").unwrap();
        assert_eq!((defaults.port, defaults.user.as_str()), (3306, "root"));
        for bad in [
            "mysql://localhost",
            "postgres://h/db",
            "mysql://h/db?ssl-mode=maybe",
            "mysql://h/db?foo=1",
        ] {
            assert!(MySqlConfig::from_url(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn parses_libsql_urls() {
        let parse = |url: &str| LibSqlConfig::from_url(url).map(|c| (c.host, c.port, c.token, c.ssl_mode));
        let token = Some("s3cret".to_owned());
        for (url, expected) in [
            (
                "libsql://shop-acme.turso.io?authToken=s3cret",
                ("shop-acme.turso.io", 443, token.clone(), SslMode::VerifyFull),
            ),
            ("https://db.local/", ("db.local", 443, None, SslMode::VerifyFull)),
            (
                "http://127.0.0.1:8080",
                ("127.0.0.1", 8080, None, SslMode::Disable),
            ),
            (
                "libsql://localhost:8080?tls=0&authToken=s3cret",
                ("localhost", 8080, token, SslMode::Disable),
            ),
        ] {
            let (host, port, token, mode) = expected;
            assert_eq!(parse(url).unwrap(), (host.into(), port, token, mode), "{url}");
        }
        let config = LibSqlConfig::from_url("libsql://h?authToken=s3cret").unwrap();
        assert!(!format!("{config:?} {}", config.label()).contains("s3cret"));
        for url in [
            "libsql://",
            "libsql://h/db",
            "wss://h",
            "libsql://u:s3cret@h",
            "libsql://h?s3cret=1",
        ] {
            let error = parse(url).unwrap_err().to_string();
            assert!(!error.contains("s3cret"), "{error}");
        }
    }

    #[test]
    fn urls_ask_for_certificate_checks() {
        for (query, mode, file) in [
            ("sslmode=verify-full", SslMode::VerifyFull, None),
            ("sslmode=verify-ca&sslrootcert=system", SslMode::VerifyFull, None),
            (
                "sslmode=verify-full&sslrootcert=/ca.pem",
                SslMode::VerifyFull,
                Some("/ca.pem"),
            ),
            (
                "sslrootcert=/ca.pem&sslmode=require",
                SslMode::VerifyFull,
                Some("/ca.pem"),
            ),
            ("sslmode=require", SslMode::Require, None),
        ] {
            let file = file.map(PathBuf::from);
            let pg = PostgresConfig::from_url(&format!("postgres://h/db?{query}")).unwrap();
            assert_eq!((pg.ssl_mode, &pg.ca_file), (mode, &file), "{query}");
            let my = MySqlConfig::from_url(&format!("mysql://h/db?{query}")).unwrap();
            assert_eq!((my.ssl_mode, &my.ca_file), (mode, &file), "{query}");
            let ms = SqlServerConfig::from_url(&format!("mssql://h/db?{query}")).unwrap();
            assert_eq!((ms.ssl_mode, &ms.ca_file), (mode, &file), "{query}");
            let ch = ClickHouseConfig::from_url(&format!("ch://h/db?{query}")).unwrap();
            assert_eq!(
                (ch.ssl_mode, &ch.ca_file, ch.port),
                (mode, &file, 8443),
                "{query}"
            );
            let ora = OracleConfig::from_url(&format!("oracle://h/db?{query}")).unwrap();
            assert_eq!((ora.ssl_mode, &ora.ca_file), (mode, &file), "{query}");
            let lib = LibSqlConfig::from_url(&format!("libsql://h?{query}")).unwrap();
            assert_eq!((lib.ssl_mode, &lib.ca_file), (mode, &file), "{query}");
        }
    }

    #[test]
    fn sql_server_instance_urls_keep_the_login_and_hide_credentials() {
        assert_eq!(
            SqlServerConfig::server_parts(r".\REPORTS", false).unwrap(),
            ("localhost", Some("REPORTS"))
        );
        for url in [
            r"mssql://app:p%40ss@db\REPORTS/shop?sslmode=require",
            "sqlserver://app:p%40ss@db%5Creports/shop?sslmode=require",
        ] {
            let config = SqlServerConfig::from_url(url).unwrap();
            assert!(config.host.eq_ignore_ascii_case(r"db\reports"));
            assert!(!config.windows_auth);
            assert_eq!(config.password.as_deref(), Some("p@ss"));
            assert_eq!(config.ssl_mode, SslMode::Require);
            assert_eq!(config.label(), format!("app@{}/shop", config.host));
            assert!(!format!("{config:?}").contains("p@ss"));
        }
        for host in [r"db\", r"\reports", r"db\x\y", r"db\x:1433", "db%5C%20"] {
            let error = SqlServerConfig::from_url(&format!("sqlserver://app:secret@{host}/db")).unwrap_err();
            assert!(!error.to_string().contains("secret"));
        }
    }

    #[test]
    fn sql_server_urls_parse_and_hide_the_password() {
        let config = SqlServerConfig::from_url("mssql://app:p%40ss@db.example/shop?sslmode=require").unwrap();
        assert_eq!(
            (config.host.as_str(), config.port, config.database.as_str()),
            ("db.example", 1433, "shop")
        );
        assert_eq!(config.password.as_deref(), Some("p@ss"));
        assert_eq!(config.ssl_mode, SslMode::Require);
        assert!(!format!("{config:?}").contains("p@ss"));
        let defaults = SqlServerConfig::from_url("sqlserver://localhost:51433/master").unwrap();
        assert_eq!((defaults.port, defaults.user.as_str()), (51433, "sa"));
        for bad in [
            "sqlserver://localhost",
            "mysql://h/db",
            "mssql://h/db?encrypt=true",
        ] {
            let error = SqlServerConfig::from_url(bad).unwrap_err().to_string();
            assert!(
                error.contains("sqlserver://") || error.contains("SQL Server"),
                "{bad}: {error}"
            );
        }
    }

    #[test]
    fn debug_never_prints_the_password() {
        let config = PostgresConfig {
            password: Some("hunter2".into()),
            ..PostgresConfig::default()
        };
        let printed = format!("{:?}", ConnectionConfig::Postgres(config));
        assert!(!printed.contains("hunter2"), "{printed}");
        let ssh = |auth| {
            let config = MySqlConfig {
                ssh: Some(SshConfig {
                    host: "bastion".into(),
                    port: 22,
                    user: "me".into(),
                    auth,
                    host_key: None,
                }),
                ..MySqlConfig::default()
            };
            format!("{config:?}")
        };
        assert!(!ssh(SshAuth::Password("hunter2".into())).contains("hunter2"));
        let printed = ssh(SshAuth::PrivateKey {
            path: "id_ed25519".into(),
            passphrase: Some("hunter2".into()),
        });
        assert!(
            printed.contains("me@bastion:22") && !printed.contains("hunter2"),
            "{printed}"
        );
        assert!(printed.contains("<redacted>"));
    }
}
