//! The connection form: editable fields, validation, and conversion to a
//! saved [`Profile`] or a [`ConnectionConfig`].

use std::path::PathBuf;

use castordb_core::{
    ClickHouseConfig, ConnectionConfig, DriverKind, LibSqlConfig, MySqlConfig, OracleConfig, PostgresConfig,
    SqlServerConfig, SslMode,
};
use iced::widget::{button, checkbox, column, row, text, text_input, TextInput};
use iced::{Element, Fill};

use crate::app::Message;
use crate::design::{self as ui, Icon};
use crate::profiles::{Profile, SshTunnel, Target};
use crate::safety::{Environment, Safety};

#[derive(Debug, Clone)]
pub enum FormMessage {
    Name(String),
    Folder(String),
    Environment(Environment),
    Color(String),
    ReadOnly(bool),
    Kind(DriverKind),
    LocalPath(String),
    Host(String),
    Port(String),
    Database(String),
    User(String),
    Password(String),
    #[cfg(windows)]
    WindowsAuth(bool),
    SslMode(SslMode),
    CaFile(String),
    SavePassword(bool),
    Url(String),
    ApplyUrl,
    /// The whole field content after a paste: applied right away.
    PastedUrl(String),
    /// Expands or collapses the SSH Tunnel section.
    ToggleSsh,
    SshEnabled(bool),
    SshHost(String),
    SshPort(String),
    SshUser(String),
    SshUseKey(bool),
    SshKeyPath(String),
    SshSecret(String),
}

/// The SSH Tunnel section of the form.
#[derive(Debug, Clone, Default)]
pub struct SshForm {
    pub open: bool,
    pub enabled: bool,
    pub host: String,
    /// Empty means 22.
    pub port: String,
    pub user: String,
    pub use_key: bool,
    pub key_path: String,
    /// The typed password or key passphrase. Empty with `save_password`
    /// means "use the stored one".
    pub secret: String,
    /// The host key fingerprint the user trusted.
    pub host_key: Option<String>,
    /// A fingerprint the server showed on the last attempt, awaiting the user's OK.
    pub offered_key: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ConnectionForm {
    /// The saved profile being edited, if any.
    pub profile_id: Option<String>,
    pub name: String,
    pub folder: String,
    pub safety: Safety,
    pub kind: DriverKind,
    pub windows_auth: bool,
    pub local_path: String,
    pub host: String,
    pub port: String,
    pub database: String,
    pub user: String,
    /// Typed by the user. Empty with `save_password` means "use the stored one".
    pub password: String,
    pub ssl_mode: SslMode,
    /// The CA to trust besides the system's. Used by `verify-full` only.
    pub ca_file: String,
    pub save_password: bool,
    pub url: String,
    pub ssh: SshForm,
}

impl Default for ConnectionForm {
    fn default() -> Self {
        let pg = PostgresConfig::default();
        Self {
            profile_id: None,
            name: String::new(),
            folder: String::new(),
            safety: Safety::default(),
            kind: DriverKind::Sqlite,
            windows_auth: false,
            local_path: String::new(),
            host: pg.host,
            port: pg.port.to_string(),
            database: pg.database,
            user: pg.user,
            password: String::new(),
            ssl_mode: pg.ssl_mode,
            ca_file: String::new(),
            save_password: false,
            url: String::new(),
            ssh: SshForm::default(),
        }
    }
}

impl ConnectionForm {
    /// A form for a SQLite file (dropped on the window or given on the command line).
    pub fn from_sqlite_path(path: PathBuf) -> Self {
        Self::from_local_path(path, DriverKind::Sqlite)
    }

    pub fn from_local_path(path: PathBuf, kind: DriverKind) -> Self {
        Self {
            kind,
            local_path: path.display().to_string(),
            ..Self::default()
        }
    }

    /// A form filled from a PostgreSQL configuration (e.g. a command-line URL).
    pub fn from_postgres(config: PostgresConfig) -> Self {
        Self {
            kind: DriverKind::Postgres,
            host: config.host,
            port: config.port.to_string(),
            database: config.database,
            user: config.user,
            password: config.password.unwrap_or_default(),
            ssl_mode: config.ssl_mode,
            ca_file: display(&config.ca_file),
            ..Self::default()
        }
    }

    /// A form filled from a MySQL configuration (e.g. a command-line URL).
    pub fn from_mysql(config: MySqlConfig) -> Self {
        Self {
            kind: DriverKind::MySql,
            host: config.host,
            port: config.port.to_string(),
            database: config.database,
            user: config.user,
            password: config.password.unwrap_or_default(),
            ssl_mode: config.ssl_mode,
            ca_file: display(&config.ca_file),
            ..Self::default()
        }
    }

    /// A form filled from a SQL Server configuration (e.g. a command-line URL).
    pub fn from_sql_server(config: SqlServerConfig) -> Self {
        Self {
            kind: DriverKind::SqlServer,
            windows_auth: config.windows_auth,
            host: config.host,
            port: config.port.to_string(),
            database: config.database,
            user: config.user,
            password: config.password.unwrap_or_default(),
            ssl_mode: config.ssl_mode,
            ca_file: display(&config.ca_file),
            ..Self::default()
        }
    }

    /// A form filled from a ClickHouse configuration (e.g. a command-line URL).
    pub fn from_clickhouse(config: ClickHouseConfig) -> Self {
        Self {
            kind: DriverKind::ClickHouse,
            host: config.host,
            port: config.port.to_string(),
            database: config.database,
            user: config.user,
            password: config.password.unwrap_or_default(),
            ssl_mode: config.ssl_mode,
            ca_file: display(&config.ca_file),
            ..Self::default()
        }
    }

    /// A form filled from an Oracle configuration (e.g. a command-line URL).
    pub fn from_oracle(config: OracleConfig) -> Self {
        Self {
            kind: DriverKind::Oracle,
            host: config.host,
            port: config.port.to_string(),
            database: config.database,
            user: config.user,
            password: config.password.unwrap_or_default(),
            ssl_mode: config.ssl_mode,
            ca_file: display(&config.ca_file),
            ..Self::default()
        }
    }

    /// A form filled from a libSQL configuration (e.g. a command-line URL).
    pub fn from_libsql(config: LibSqlConfig) -> Self {
        Self {
            kind: DriverKind::LibSql,
            host: config.host,
            port: config.port.to_string(),
            database: String::new(),
            user: String::new(),
            password: config.token.unwrap_or_default(),
            ssl_mode: config.ssl_mode,
            ca_file: display(&config.ca_file),
            ..Self::default()
        }
    }

    pub fn from_profile(profile: &Profile) -> Self {
        let mut form = Self {
            profile_id: Some(profile.id.clone()),
            name: profile.name.clone(),
            folder: profile.folder.clone(),
            safety: profile.safety.clone(),
            kind: profile.kind(),
            windows_auth: matches!(
                profile.target,
                Target::Sqlserver {
                    windows_auth: true,
                    ..
                }
            ),
            save_password: profile.save_password,
            ..Self::default()
        };
        match &profile.target {
            Target::Sqlite { path } | Target::DuckDb { path } => form.local_path = path.display().to_string(),
            Target::Postgres {
                host,
                port,
                database,
                user,
                ssl_mode,
                ca_file,
                ssh,
            }
            | Target::Mysql {
                host,
                port,
                database,
                user,
                ssl_mode,
                ca_file,
                ssh,
            }
            | Target::Sqlserver {
                windows_auth: _,
                host,
                port,
                database,
                user,
                ssl_mode,
                ca_file,
                ssh,
            }
            | Target::Clickhouse {
                host,
                port,
                database,
                user,
                ssl_mode,
                ca_file,
                ssh,
            }
            | Target::Oracle {
                host,
                port,
                database,
                user,
                ssl_mode,
                ca_file,
                ssh,
            } => {
                form.database = database.clone();
                form.user = user.clone();
                form.set_server(host, *port, *ssl_mode, ca_file, ssh.as_ref());
            }
            Target::Libsql {
                host,
                port,
                ssl_mode,
                ca_file,
                ssh,
            } => {
                form.database.clear();
                form.user.clear();
                form.set_server(host, *port, *ssl_mode, ca_file, ssh.as_ref());
            }
        }
        form
    }

    fn set_server(
        &mut self,
        host: &str,
        port: u16,
        ssl_mode: SslMode,
        ca_file: &Option<PathBuf>,
        ssh: Option<&SshTunnel>,
    ) {
        self.host = host.to_owned();
        self.port = port.to_string();
        self.ssl_mode = ssl_mode;
        self.ca_file = display(ca_file);
        if let Some(ssh) = ssh {
            self.ssh = SshForm {
                open: true,
                enabled: true,
                host: ssh.host.clone(),
                port: ssh.port.to_string(),
                user: ssh.user.clone(),
                use_key: ssh.key_path.is_some(),
                key_path: display(&ssh.key_path),
                host_key: ssh.host_key.clone(),
                ..SshForm::default()
            };
        }
    }

    /// Applies a field change. Returns a message for the status bar, if any.
    pub fn update(&mut self, message: FormMessage) -> Option<String> {
        match message {
            FormMessage::Name(name) => self.name = name,
            FormMessage::Folder(folder) => self.folder = folder,
            FormMessage::Environment(env) => {
                self.safety.environment = env;
                if env == Environment::Production {
                    self.safety.read_only = true;
                }
            }
            FormMessage::ReadOnly(value) => self.safety.read_only = value,
            FormMessage::Color(value) => self.safety.color = value,
            FormMessage::Kind(kind) => {
                // Swap the other server's defaults, but keep anything typed.
                // Port, user and database; MySQL, SQL Server and Oracle have no default database.
                // A file has none of them: its form holds the PostgreSQL ones it started with.
                let defaults = |kind| match kind {
                    DriverKind::MySql => (MySqlConfig::DEFAULT_PORT, "root", ""),
                    DriverKind::SqlServer => (SqlServerConfig::DEFAULT_PORT, "sa", ""),
                    DriverKind::ClickHouse => (ClickHouseConfig::DEFAULT_PORT, "default", "default"),
                    DriverKind::Oracle => (OracleConfig::DEFAULT_PORT, "system", ""),
                    DriverKind::LibSql => (LibSqlConfig::DEFAULT_PORT, "", ""),
                    DriverKind::Postgres | DriverKind::Sqlite | DriverKind::DuckDb => {
                        (PostgresConfig::default().port, "postgres", "postgres")
                    }
                };
                let (old, new) = (defaults(self.kind), defaults(kind));
                if self.port == old.0.to_string() {
                    self.port = new.0.to_string();
                }
                if self.user == old.1 {
                    self.user = new.1.into();
                }
                if self.database == old.2 {
                    self.database = new.2.into();
                }
                // A token on its way to the internet needs a checked certificate.
                let ssl = |kind| match kind {
                    DriverKind::LibSql => LibSqlConfig::default().ssl_mode,
                    _ => SslMode::default(),
                };
                if self.ssl_mode == ssl(self.kind) {
                    self.ssl_mode = ssl(kind);
                }
                if self.kind != kind && matches!(kind, DriverKind::Sqlite | DriverKind::DuckDb) {
                    self.local_path.clear();
                }
                if self.kind != kind {
                    self.windows_auth = false;
                }
                self.kind = kind;
            }
            FormMessage::LocalPath(path) => self.local_path = path,
            FormMessage::Host(host) => self.host = host,
            FormMessage::Port(port) => {
                // Digits only, so the field can never hold an unusable value.
                if port.chars().all(|c| c.is_ascii_digit()) && port.len() <= 5 {
                    self.port = port;
                }
            }
            FormMessage::Database(database) => self.database = database,
            FormMessage::User(user) => self.user = user,
            FormMessage::Password(password) => self.password = password,
            #[cfg(windows)]
            FormMessage::WindowsAuth(enabled) => {
                self.windows_auth = enabled && self.kind == DriverKind::SqlServer;
                if self.windows_auth {
                    self.password.clear();
                    self.url.clear();
                }
            }
            FormMessage::SslMode(mode) => self.ssl_mode = mode,
            FormMessage::CaFile(path) => self.ca_file = path,
            FormMessage::SavePassword(save) => self.save_password = save,
            FormMessage::Url(url) => self.url = url,
            FormMessage::ApplyUrl => return Some(self.apply_url()),
            FormMessage::PastedUrl(url) => {
                self.url = url;
                return Some(self.apply_url());
            }
            FormMessage::ToggleSsh => self.ssh.open = !self.ssh.open,
            FormMessage::SshEnabled(enabled) => self.ssh.enabled = enabled,
            FormMessage::SshHost(host) => {
                self.ssh.host = host;
                self.forget_host_key();
            }
            FormMessage::SshPort(port) => {
                if port.chars().all(|c| c.is_ascii_digit()) && port.len() <= 5 {
                    self.ssh.port = port;
                    self.forget_host_key();
                }
            }
            FormMessage::SshUser(user) => self.ssh.user = user,
            FormMessage::SshUseKey(use_key) => self.ssh.use_key = use_key,
            FormMessage::SshKeyPath(path) => self.ssh.key_path = path,
            FormMessage::SshSecret(secret) => self.ssh.secret = secret,
        }
        None
    }

    /// A trusted key belongs to one server: another host or port must be confirmed again.
    fn forget_host_key(&mut self) {
        self.ssh.host_key = None;
        self.ssh.offered_key = None;
    }

    /// The server's key was unknown: show it so the user can trust it.
    pub fn offer_host_key(&mut self, fingerprint: String) {
        self.ssh.open = true;
        self.ssh.offered_key = Some(fingerprint);
    }

    /// The user compared the offered fingerprint and trusts it.
    pub fn trust_host_key(&mut self) {
        if let Some(fingerprint) = self.ssh.offered_key.take() {
            self.ssh.host_key = Some(fingerprint);
        }
    }

    /// Fills the server fields from a pasted `postgres://`, `mysql://`,
    /// `mariadb://`, `sqlserver://`, `mssql://`, `clickhouse://`, `ch://`, `oracle://` or `libsql://`
    /// URL. An `https://` or `http://` address is a libSQL server too.
    fn apply_url(&mut self) -> String {
        let url = self.url.trim();
        let parsed = if url.starts_with("clickhouse://") || url.starts_with("ch://") {
            ClickHouseConfig::from_url(url).map(|c| {
                (
                    DriverKind::ClickHouse,
                    c.host,
                    c.port,
                    c.database,
                    c.user,
                    c.password,
                    (c.ssl_mode, c.ca_file),
                )
            })
        } else if url.starts_with("oracle://") || url.starts_with("oracledb://") {
            OracleConfig::from_url(url).map(|c| {
                (
                    DriverKind::Oracle,
                    c.host,
                    c.port,
                    c.database,
                    c.user,
                    c.password,
                    (c.ssl_mode, c.ca_file),
                )
            })
        } else if ["libsql://", "https://", "http://"]
            .iter()
            .any(|scheme| url.starts_with(scheme))
        {
            LibSqlConfig::from_url(url).map(|c| {
                (
                    DriverKind::LibSql,
                    c.host,
                    c.port,
                    String::new(),
                    String::new(),
                    c.token,
                    (c.ssl_mode, c.ca_file),
                )
            })
        } else if url.starts_with("sqlserver://") || url.starts_with("mssql://") {
            SqlServerConfig::from_url(url).map(|c| {
                (
                    DriverKind::SqlServer,
                    c.host,
                    c.port,
                    c.database,
                    c.user,
                    c.password,
                    (c.ssl_mode, c.ca_file),
                )
            })
        } else if url.starts_with("mysql://") || url.starts_with("mariadb://") {
            MySqlConfig::from_url(url).map(|c| {
                (
                    DriverKind::MySql,
                    c.host,
                    c.port,
                    c.database,
                    c.user,
                    c.password,
                    (c.ssl_mode, c.ca_file),
                )
            })
        } else {
            PostgresConfig::from_url(url).map(|c| {
                (
                    DriverKind::Postgres,
                    c.host,
                    c.port,
                    c.database,
                    c.user,
                    c.password,
                    (c.ssl_mode, c.ca_file),
                )
            })
        };
        match parsed {
            Ok((kind, host, port, database, user, password, (ssl_mode, ca_file))) => {
                let config = (port, database, user, password, ssl_mode);
                self.kind = kind;
                self.windows_auth = false;
                self.host = host;
                self.port = config.0.to_string();
                self.database = config.1;
                self.user = config.2;
                self.ssl_mode = config.4;
                self.ca_file = display(&ca_file);
                if let Some(password) = config.3 {
                    self.password = password;
                }
                // The URL may contain a password: do not keep it on screen.
                self.url.clear();
                String::from("Fields filled from the URL")
            }
            Err(error) => error.to_string(),
        }
    }

    fn port(&self) -> Result<u16, String> {
        match self.port.parse::<u16>() {
            Ok(port) if port > 0 => Ok(port),
            _ => Err(String::from("Port must be a number between 1 and 65535")),
        }
    }

    fn ssh_tunnel(&self) -> Result<Option<SshTunnel>, String> {
        let ssh = &self.ssh;
        if !ssh.enabled {
            return Ok(None);
        }
        let host = ssh.host.trim();
        if host.is_empty() {
            return Err("SSH host is required".into());
        }
        let port = match ssh.port.parse::<u16>() {
            _ if ssh.port.is_empty() => castordb_core::SshConfig::DEFAULT_PORT,
            Ok(port) if port > 0 => port,
            _ => return Err("SSH port must be a number between 1 and 65535".into()),
        };
        let user = ssh.user.trim();
        if user.is_empty() {
            return Err("SSH user is required".into());
        }
        let key_path = if ssh.use_key {
            let path = ssh.key_path.trim();
            if path.is_empty() {
                return Err("Choose a private key file for SSH".into());
            }
            Some(typed_path(path))
        } else {
            None
        };
        Ok(Some(SshTunnel {
            host: host.to_owned(),
            port,
            user: user.to_owned(),
            key_path,
            host_key: ssh.host_key.clone(),
        }))
    }

    fn ca_file(&self) -> Option<PathBuf> {
        let path = self.ca_file.trim();
        (self.ssl_mode == SslMode::VerifyFull && !path.is_empty()).then(|| typed_path(path))
    }

    fn target(&self) -> Result<Target, String> {
        match self.kind {
            DriverKind::DuckDb => {
                let path = self.local_path.trim();
                if path.is_empty() {
                    return Err("Choose a DuckDB file or use :memory:".into());
                }
                if self.safety.read_only && path == ":memory:" {
                    return Err("Read-only DuckDB needs an existing database file.".into());
                }
                Ok(Target::DuckDb { path: path.into() })
            }
            DriverKind::Sqlite => {
                let path = self.local_path.trim();
                if path.is_empty() {
                    return Err(String::from("Choose a SQLite file first"));
                }
                Ok(Target::Sqlite {
                    path: PathBuf::from(path),
                })
            }
            DriverKind::Postgres => {
                let host = self.host.trim();
                if host.is_empty() {
                    return Err(String::from("Host is required"));
                }
                Ok(Target::Postgres {
                    host: host.to_owned(),
                    port: self.port()?,
                    database: non_empty_or(&self.database, "postgres"),
                    user: non_empty_or(&self.user, "postgres"),
                    ssl_mode: self.ssl_mode,
                    ca_file: self.ca_file(),
                    ssh: self.ssh_tunnel()?,
                })
            }
            DriverKind::MySql => {
                let host = self.host.trim();
                if host.is_empty() {
                    return Err(String::from("Host is required"));
                }
                let database = self.database.trim();
                if database.is_empty() {
                    return Err(String::from("Database is required for MySQL"));
                }
                Ok(Target::Mysql {
                    host: host.to_owned(),
                    port: self.port()?,
                    database: database.to_owned(),
                    user: non_empty_or(&self.user, "root"),
                    ssl_mode: self.ssl_mode,
                    ca_file: self.ca_file(),
                    ssh: self.ssh_tunnel()?,
                })
            }
            DriverKind::SqlServer => {
                let host = self.host.trim();
                if host.is_empty() {
                    return Err(String::from("Host is required"));
                }
                let (_, instance) = SqlServerConfig::server_parts(host, self.ssh.enabled)
                    .map_err(|error| error.to_string())?;
                if self.windows_auth && !cfg!(windows) {
                    return Err(
                        "Windows authentication requires Windows. Use a SQL Server login instead.".into(),
                    );
                }
                Ok(Target::Sqlserver {
                    windows_auth: self.windows_auth,
                    host: host.to_owned(),
                    port: if instance.is_some() {
                        SqlServerConfig::DEFAULT_PORT
                    } else {
                        self.port()?
                    },
                    database: non_empty_or(&self.database, "master"),
                    user: if self.windows_auth {
                        String::new()
                    } else {
                        non_empty_or(&self.user, "sa")
                    },
                    ssl_mode: self.ssl_mode,
                    ca_file: self.ca_file(),
                    ssh: self.ssh_tunnel()?,
                })
            }
            DriverKind::ClickHouse => {
                let host = self.host.trim();
                if host.is_empty() {
                    return Err(String::from("Host is required"));
                }
                Ok(Target::Clickhouse {
                    host: host.to_owned(),
                    port: self.port()?,
                    database: non_empty_or(&self.database, "default"),
                    user: non_empty_or(&self.user, "default"),
                    ssl_mode: self.ssl_mode,
                    ca_file: self.ca_file(),
                    ssh: self.ssh_tunnel()?,
                })
            }
            DriverKind::Oracle => {
                let host = self.host.trim();
                if host.is_empty() {
                    return Err(String::from("Host is required"));
                }
                let service = self.database.trim();
                if service.is_empty() {
                    return Err(String::from("Service name is required for Oracle"));
                }
                Ok(Target::Oracle {
                    host: host.to_owned(),
                    port: self.port()?,
                    database: service.to_owned(),
                    user: non_empty_or(&self.user, "system"),
                    ssl_mode: self.ssl_mode,
                    ca_file: self.ca_file(),
                    ssh: self.ssh_tunnel()?,
                })
            }
            DriverKind::LibSql => {
                let host = self.host.trim();
                if host.is_empty() {
                    return Err(String::from("Host is required"));
                }
                Ok(Target::Libsql {
                    host: host.to_owned(),
                    port: self.port()?,
                    ssl_mode: self.ssl_mode,
                    ca_file: self.ca_file(),
                    ssh: self.ssh_tunnel()?,
                })
            }
        }
    }

    /// Builds the profile to save under `id`; the name defaults to the target.
    pub fn to_profile(&self, id: String) -> Result<Profile, String> {
        let target = self.target()?;
        if !self.safety.color.trim().is_empty() && self.safety.custom_color().is_none() {
            return Err("Use a six-digit hex color such as #87BBFF or leave it blank.".into());
        }
        let mut profile = Profile {
            safety: self.safety.clone(),
            id,
            name: self.name.trim().to_owned(),
            folder: self.folder.trim().to_owned(),
            target,
            save_password: self.save_password
                && (!self.windows_auth || self.ssh.enabled)
                && !matches!(self.kind, DriverKind::Sqlite | DriverKind::DuckDb),
        };
        if profile.name.is_empty() {
            profile.name = profile.detail();
        }
        Ok(profile)
    }

    /// `true` when the passwords of a saved server connection may be in the OS store.
    fn has_stored_passwords(&self) -> bool {
        !matches!(self.kind, DriverKind::Sqlite | DriverKind::DuckDb)
            && self.save_password
            && self.profile_id.is_some()
    }

    /// `true` when connecting must first read a password from the OS store.
    pub fn needs_stored_password(&self) -> bool {
        self.has_stored_passwords()
            && ((!self.windows_auth && self.password.is_empty())
                || (self.ssh.enabled && self.ssh.secret.is_empty()))
    }

    /// Builds the configuration to connect with. The stored secrets are used
    /// when their fields are empty.
    pub fn to_config(
        &self,
        stored_password: Option<String>,
        stored_ssh_secret: Option<String>,
    ) -> Result<ConnectionConfig, String> {
        let typed = |value: &String| (!value.is_empty()).then(|| value.clone());
        let profile = self.to_profile(String::new())?;
        Ok(profile.to_config(
            typed(&self.password).or(stored_password),
            typed(&self.ssh.secret).or(stored_ssh_secret),
        ))
    }

    pub fn view(&self, busy: bool) -> Element<'_, Message> {
        let option = |kind, label: &'static str| {
            button(
                text(label)
                    .size(12)
                    .center()
                    .width(Fill)
                    .wrapping(text::Wrapping::None),
            )
            .style(if self.kind == kind {
                ui::selected
            } else {
                ui::secondary
            })
            .on_press_maybe((!busy).then_some(Message::Form(FormMessage::Kind(kind))))
            .padding([8, 0])
            .width(Fill)
        };
        let kind_picker = column![
            row![
                option(DriverKind::Sqlite, "SQLite"),
                option(DriverKind::DuckDb, "DuckDB")
            ]
            .spacing(4),
            row![
                option(DriverKind::Postgres, "PostgreSQL"),
                option(DriverKind::MySql, "MySQL"),
            ]
            .spacing(4),
            row![
                option(DriverKind::SqlServer, "SQL Server"),
                option(DriverKind::ClickHouse, "ClickHouse")
            ]
            .spacing(4),
            row![
                option(DriverKind::Oracle, "Oracle"),
                option(DriverKind::LibSql, "Turso / libSQL")
            ]
            .spacing(4)
        ]
        .spacing(4);
        let target: Element<'_, Message> = match self.kind {
            DriverKind::DuckDb => column![
                field(
                    "Database file",
                    row![
                        input("path/to/data.duckdb", &self.local_path, FormMessage::LocalPath),
                        button(text("Browse").size(13))
                            .style(ui::secondary)
                            .padding(8)
                            .on_press_maybe((!busy).then_some(Message::BrowseLocal))
                    ]
                    .spacing(4)
                ),
                button(text("Use in-memory database").size(12))
                    .style(ui::secondary)
                    .padding(7)
                    .width(Fill)
                    .on_press_maybe(
                        (!busy && !self.safety.read_only)
                            .then(|| Message::Form(FormMessage::LocalPath(":memory:".into())))
                    ),
                text("In-memory data is lost on disconnect.")
                    .size(11)
                    .color(ui::MUTED),
            ]
            .spacing(6)
            .into(),
            DriverKind::Sqlite => field(
                "Database file",
                row![
                    input("path/to/database.db", &self.local_path, FormMessage::LocalPath),
                    button(text("Browse").size(13))
                        .style(ui::secondary)
                        .padding(8)
                        .on_press_maybe((!busy).then_some(Message::BrowseLocal)),
                ]
                .spacing(4),
            ),
            DriverKind::Postgres
            | DriverKind::MySql
            | DriverKind::SqlServer
            | DriverKind::ClickHouse
            | DriverKind::Oracle
            | DriverKind::LibSql => {
                let token = self.kind == DriverKind::LibSql;
                let sql_server = self.kind == DriverKind::SqlServer;
                let named = sql_server && self.host.contains('\\');
                #[cfg(windows)]
                let windows_login = sql_server.then(|| {
                    checkbox(self.windows_auth)
                        .label("Use my Windows account")
                        .size(14)
                        .text_size(12)
                        .on_toggle(|enabled| Message::Form(FormMessage::WindowsAuth(enabled)))
                });
                #[cfg(not(windows))]
                let windows_login: Option<Element<'_, Message>> = None;
                let (port, database, user, url) = match self.kind {
                    DriverKind::MySql => ("3306", "database", "root", "mysql://host/db"),
                    DriverKind::SqlServer => ("1433", "master", "sa", "sqlserver://host/db"),
                    DriverKind::ClickHouse => ("8123", "default", "default", "clickhouse://host/db"),
                    DriverKind::Oracle => ("1521", "ORCLPDB1", "system", "oracle://host/service"),
                    DriverKind::LibSql => ("443", "", "", "libsql://name-org.turso.io"),
                    _ => ("5432", "postgres", "postgres", "postgres://host/db"),
                };
                let remember = checkbox(self.save_password)
                    .label(if self.windows_auth {
                        "Remember SSH secret in the OS keychain"
                    } else {
                        "Remember passwords in the OS keychain"
                    })
                    .size(14)
                    .text_size(12)
                    .on_toggle(|save| Message::Form(FormMessage::SavePassword(save)));
                let password_hint = match (self.has_stored_passwords(), token) {
                    (true, _) => "saved in keychain",
                    (false, true) => "if the server asks for one",
                    (false, false) => "password",
                };
                column![
                    row![
                        field(
                            if sql_server {
                                r"Host or host\instance"
                            } else {
                                "Host"
                            },
                            input("localhost", &self.host, FormMessage::Host)
                        ),
                        (!named).then(|| field("Port", input(port, &self.port, FormMessage::Port).width(64))),
                    ]
                    .spacing(6),
                    named.then(|| text("SQL Browser finds the TCP port automatically.")
                        .size(12)
                        .color(ui::SOFT)),
                    windows_login,
                    (!token).then(|| row![
                        field(
                            if self.kind == DriverKind::Oracle {
                                "Service name"
                            } else {
                                "Database"
                            },
                            input(database, &self.database, FormMessage::Database)
                        ),
                        (!self.windows_auth)
                            .then(|| field("User", input(user, &self.user, FormMessage::User))),
                    ]
                    .spacing(6)),
                    (!self.windows_auth).then(|| field(
                        if token { "Auth token" } else { "Password" },
                        input(password_hint, &self.password, FormMessage::Password).secure(true)
                    )),
                    (!self.windows_auth || self.ssh.enabled).then_some(remember),
                    row![
                        text("SSL").size(12),
                        ui::pick_list(&SslMode::ALL[..], Some(self.ssl_mode), |mode| {
                            Message::Form(FormMessage::SslMode(mode))
                        })
                        .text_size(12),
                    ]
                    .spacing(8)
                    .align_y(iced::Center),
                    (self.ssl_mode == SslMode::VerifyFull).then(|| field(
                        "CA certificate, if it is your own",
                        row![
                            input("system certificates", &self.ca_file, FormMessage::CaFile),
                            button(text("Browse").size(13))
                                .style(ui::secondary)
                                .padding(8)
                                .on_press_maybe((!busy).then_some(Message::BrowseCaFile)),
                        ]
                        .spacing(4),
                    )),
                    field(
                        "Or paste a connection URL",
                        row![
                            text_input(url, &self.url)
                                .secure(true)
                                .style(ui::input)
                                .padding(8)
                                .on_input(|url| Message::Form(FormMessage::Url(url)))
                                .on_paste(|url| Message::Form(FormMessage::PastedUrl(url)))
                                .on_submit(Message::Form(FormMessage::ApplyUrl))
                                .size(12),
                            button(text("Fill").size(12)).style(ui::secondary).on_press_maybe(
                                (!self.url.trim().is_empty()).then_some(Message::Form(FormMessage::ApplyUrl))
                            ),
                        ]
                        .spacing(4),
                    ),
                    self.ssh_view(busy),
                ]
                .spacing(6)
                .into()
            }
        };

        let actions = row![
            button(
                text(if busy { "Connecting…" } else { "Connect" })
                    .size(13)
                    .font(ui::BOLD)
                    .center()
                    .width(Fill)
            )
            .width(Fill)
            .padding(8)
            .style(ui::primary)
            .on_press_maybe((!busy).then_some(Message::Connect)),
            button(text("Save").size(13))
                .padding([8, 16])
                .style(ui::secondary)
                .on_press(Message::SaveProfile),
        ]
        .spacing(8);

        column![
            kind_picker,
            field(
                "Connection name",
                input("My database", &self.name, FormMessage::Name)
            ),
            field("Folder", input("None", &self.folder, FormMessage::Folder)),
            target,
            row![
                field(
                    "Environment",
                    ui::pick_list(
                        &[
                            Environment::Development,
                            Environment::Staging,
                            Environment::Production
                        ][..],
                        Some(self.safety.environment),
                        |env| Message::Form(FormMessage::Environment(env)),
                    )
                    .text_size(13)
                    .padding(8)
                    .width(Fill)
                ),
                field(
                    "Color",
                    row![
                        text("●").size(17).color(self.safety.accent()),
                        input("Auto", &self.safety.color, FormMessage::Color).width(83),
                    ]
                    .align_y(iced::Center)
                    .spacing(4)
                ),
            ]
            .spacing(8),
            column![
                checkbox(self.safety.read_only)
                    .label("Read only")
                    .size(15)
                    .text_size(13)
                    .on_toggle(|v| Message::Form(FormMessage::ReadOnly(v))),
                text(
                    if self.safety.environment == Environment::Production && !self.safety.read_only {
                        "Production writes enabled on connect"
                    } else {
                        "Applies on connect  ·  Optional color #RRGGBB"
                    }
                )
                .size(11)
                .color(
                    if self.safety.environment == Environment::Production && !self.safety.read_only {
                        ui::RED
                    } else {
                        ui::MUTED
                    }
                ),
            ]
            .spacing(5),
            actions,
        ]
        .spacing(12)
        .width(Fill)
        .into()
    }
}

impl ConnectionForm {
    /// The expandable SSH Tunnel section.
    fn ssh_view(&self, busy: bool) -> Element<'_, Message> {
        let ssh = &self.ssh;
        let header = button(
            row![
                if ssh.open { Icon::Down } else { Icon::Right }.draw(12.0, ui::MUTED),
                text("SSH Tunnel").size(12).width(Fill),
                text(if ssh.enabled { "On" } else { "Off" })
                    .size(11)
                    .color(if ssh.enabled { ui::ACCENT } else { ui::MUTED }),
            ]
            .spacing(6),
        )
        .style(ui::quiet)
        .padding([6, 4])
        .width(Fill)
        .on_press(Message::Form(FormMessage::ToggleSsh));
        if !ssh.open {
            return header.into();
        }
        let enable = checkbox(ssh.enabled)
            .label("Connect through an SSH server")
            .size(14)
            .text_size(12)
            .on_toggle(|on| Message::Form(FormMessage::SshEnabled(on)));
        if !ssh.enabled {
            return column![header, enable].spacing(6).into();
        }
        let method = |use_key, label: &'static str| {
            button(text(label).size(12).center().width(Fill))
                .style(if ssh.use_key == use_key {
                    ui::selected
                } else {
                    ui::secondary
                })
                .on_press(Message::Form(FormMessage::SshUseKey(use_key)))
                .padding([6, 0])
                .width(Fill)
        };
        let secret_hint = match (self.has_stored_passwords(), ssh.use_key) {
            (true, _) => "saved in keychain",
            (false, true) => "only for encrypted keys",
            (false, false) => "SSH password",
        };
        let mut section = column![
            header,
            enable,
            row![
                field(
                    "SSH host",
                    input("bastion.example.com", &ssh.host, FormMessage::SshHost)
                ),
                field("Port", input("22", &ssh.port, FormMessage::SshPort).width(64)),
            ]
            .spacing(6),
            field("SSH user", input("user", &ssh.user, FormMessage::SshUser)),
            row![method(false, "Password"), method(true, "Private key")].spacing(4),
        ]
        .spacing(6);
        if ssh.use_key {
            section = section.push(field(
                "Private key file",
                row![
                    input("~/.ssh/id_ed25519", &ssh.key_path, FormMessage::SshKeyPath),
                    button(text("Browse").size(13))
                        .style(ui::secondary)
                        .padding(8)
                        .on_press_maybe((!busy).then_some(Message::BrowseSshKey)),
                ]
                .spacing(4),
            ));
        }
        section = section.push(field(
            if ssh.use_key {
                "Key passphrase"
            } else {
                "SSH password"
            },
            input(secret_hint, &ssh.secret, FormMessage::SshSecret).secure(true),
        ));
        section
            .push(match (&ssh.offered_key, &ssh.host_key) {
                (Some(offered), _) => column![
                    text("Unknown host key. Trust it only if it matches the server's fingerprint:")
                        .size(11)
                        .color(ui::ORANGE),
                    text(offered).size(11),
                    button(text("Trust and connect").size(12))
                        .style(ui::secondary)
                        .padding([6, 10])
                        .on_press_maybe((!busy).then_some(Message::TrustHostKey)),
                ]
                .spacing(5)
                .into(),
                (None, Some(trusted)) => Element::from(
                    text(format!("Trusted host key {trusted}"))
                        .size(11)
                        .color(ui::MUTED),
                ),
                (None, None) => {
                    text("Host keys are checked against ~/.ssh/known_hosts or confirmed on first connect.")
                        .size(11)
                        .color(ui::MUTED)
                        .into()
                }
            })
            .into()
    }
}

/// A small caption above an input.
fn field<'a>(label: &'a str, input: impl Into<Element<'a, Message>>) -> Element<'a, Message> {
    column![text(label).size(12).color(ui::SOFT), input.into()]
        .spacing(5)
        .into()
}

/// A form text input that submits the connection on Enter.
fn input<'a>(
    placeholder: &'a str,
    value: &'a str,
    on_input: fn(String) -> FormMessage,
) -> TextInput<'a, Message> {
    text_input(placeholder, value)
        .style(ui::input)
        .padding(8)
        .on_input(move |value| Message::Form(on_input(value)))
        .on_submit(Message::Connect)
        .size(13)
}

/// `~/.ssh/id_ed25519` as typed in a terminal.
fn typed_path(path: &str) -> PathBuf {
    match (path.strip_prefix("~/"), std::env::home_dir()) {
        (Some(rest), Some(home)) => home.join(rest),
        _ => PathBuf::from(path),
    }
}

fn display(path: &Option<PathBuf>) -> String {
    path.as_ref()
        .map(|path| path.display().to_string())
        .unwrap_or_default()
}

fn non_empty_or(value: &str, fallback: &str) -> String {
    let value = value.trim();
    if value.is_empty() {
        fallback.to_owned()
    } else {
        value.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sql_server_instance_round_trips_and_rejects_ssh_until_a_port_is_used() {
        let mut form = ConnectionForm::default();
        form.update(FormMessage::PastedUrl(r"sqlserver://app@db\SHOP/sales".into()));
        form.port.clear();
        let profile = form.to_profile("shop".into()).unwrap();
        assert_eq!(profile.detail(), r"app@db\SHOP/sales");
        let mut form = ConnectionForm::from_profile(&profile);
        assert_eq!(form.host, r"db\SHOP");
        form.update(FormMessage::SshEnabled(true));
        assert!(form.to_config(None, None).unwrap_err().contains("TCP port"));
        form.update(FormMessage::Host("db".into()));
        form.update(FormMessage::Port("50211".into()));
        form.update(FormMessage::SshHost("bastion".into()));
        form.update(FormMessage::SshUser("user".into()));
        assert_eq!(form.to_config(None, None).unwrap().label(), "app@db:50211/sales");
    }

    #[cfg(windows)]
    #[test]
    fn windows_account_ignores_saved_sql_credentials_and_preserves_ssh_secrets() {
        let mut form = ConnectionForm::default();
        form.update(FormMessage::Kind(DriverKind::SqlServer));
        form.update(FormMessage::Password("old".into()));
        form.update(FormMessage::SavePassword(true));
        form.update(FormMessage::WindowsAuth(true));
        let profile = form.to_profile("windows".into()).unwrap();
        assert!(!profile.save_password);
        let text = toml::to_string(&profile).unwrap();
        assert!(!text.contains("old"));
        let mut form = ConnectionForm::from_profile(&toml::from_str(&text).unwrap());
        assert!(form.windows_auth && form.password.is_empty() && !form.needs_stored_password());
        assert_eq!(profile.detail(), "Windows@localhost:1433/master");
        form.update(FormMessage::SshEnabled(true));
        form.update(FormMessage::SshHost("jump".into()));
        form.update(FormMessage::SshUser("user".into()));
        form.update(FormMessage::SavePassword(true));
        assert!(form.needs_stored_password());
        let config = form
            .to_config(Some("ignored".into()), Some("ssh".into()))
            .unwrap();
        let ConnectionConfig::SqlServer(server) = config else {
            panic!("expected SQL Server")
        };
        assert!(server.windows_auth && server.password.is_none());
        assert_eq!(
            server.ssh.unwrap().auth,
            castordb_core::SshAuth::Password("ssh".into())
        );
        form.update(FormMessage::PastedUrl("mssql://user@db/shop".into()));
        assert!(!form.windows_auth);
    }

    #[test]
    fn a_server_picked_after_a_file_gets_its_own_defaults() {
        let shown = |form: &ConnectionForm| {
            (
                form.port.clone(),
                form.user.clone(),
                form.database.clone(),
                form.ssl_mode,
            )
        };
        for file in [DriverKind::Sqlite, DriverKind::DuckDb] {
            let mut form = ConnectionForm::default();
            form.update(FormMessage::Kind(file));
            form.update(FormMessage::Kind(DriverKind::LibSql));
            let libsql = LibSqlConfig::default();
            assert_eq!(
                shown(&form),
                (
                    libsql.port.to_string(),
                    String::new(),
                    String::new(),
                    libsql.ssl_mode
                )
            );
            form.update(FormMessage::Kind(file));
            form.update(FormMessage::Kind(DriverKind::MySql));
            assert_eq!(
                shown(&form),
                ("3306".into(), "root".into(), String::new(), SslMode::default())
            );
            // What was typed stays.
            form.update(FormMessage::Port("4000".into()));
            form.update(FormMessage::User("ana".into()));
            form.update(FormMessage::Kind(file));
            form.update(FormMessage::Kind(DriverKind::Postgres));
            assert_eq!(
                shown(&form),
                ("4000".into(), "ana".into(), "postgres".into(), SslMode::default())
            );
        }
    }

    #[test]
    fn port_accepts_only_digits() {
        let mut form = ConnectionForm::default();
        form.update(FormMessage::Port("54a".into()));
        assert_eq!(form.port, "5432");
        form.update(FormMessage::Port("6543".into()));
        assert_eq!(form.port, "6543");
        form.update(FormMessage::Port(String::new()));
        assert!(form.port().is_err());
    }

    #[test]
    fn the_ca_file_belongs_to_verify_full() {
        let mut form = ConnectionForm::default();
        form.update(FormMessage::PastedUrl(
            "mysql://app@db.example.com/shop?sslmode=verify-full&sslrootcert=/certs/ca.pem".into(),
        ));
        let ca = |form: &ConnectionForm| match form.target() {
            Ok(Target::Mysql {
                ssl_mode, ca_file, ..
            }) => (ssl_mode, ca_file),
            other => panic!("{other:?}"),
        };
        assert_eq!(ca(&form), (SslMode::VerifyFull, Some("/certs/ca.pem".into())));
        form.update(FormMessage::SslMode(SslMode::Require));
        assert_eq!(ca(&form), (SslMode::Require, None));
        // Another URL without a file does not keep the old one.
        form.update(FormMessage::PastedUrl(
            "mysql://h/shop?sslmode=verify-full".into(),
        ));
        assert_eq!(ca(&form), (SslMode::VerifyFull, None));
    }

    #[test]
    fn pasted_url_fills_fields_and_is_cleared() {
        let mut form = ConnectionForm::default();
        form.update(FormMessage::Url(
            "postgres://app:s3cret@db.example.com:6543/sales?sslmode=require".into(),
        ));
        form.update(FormMessage::ApplyUrl);
        assert_eq!(form.kind, DriverKind::Postgres);
        assert_eq!(
            (
                form.host.as_str(),
                form.port.as_str(),
                form.database.as_str(),
                form.user.as_str()
            ),
            ("db.example.com", "6543", "sales", "app")
        );
        assert_eq!(form.password, "s3cret");
        assert_eq!(form.ssl_mode, SslMode::Require);
        assert!(form.url.is_empty());
    }

    #[test]
    fn pasting_a_url_applies_it_immediately() {
        let mut form = ConnectionForm::default();
        let notice = form.update(FormMessage::PastedUrl(
            "postgres://postgres:castordb@127.0.0.1:55432/castordb_test".into(),
        ));
        assert_eq!(notice.as_deref(), Some("Fields filled from the URL"));
        assert_eq!((form.host.as_str(), form.port.as_str()), ("127.0.0.1", "55432"));
        assert_eq!(form.database, "castordb_test");
        assert_eq!(form.password, "castordb");
        assert!(form.url.is_empty());

        // An invalid paste stays in the field and explains why.
        let notice = form.update(FormMessage::PastedUrl("mysql://nope".into()));
        assert!(notice.is_some_and(|n| n.contains("mysql://")));
        assert_eq!(form.url, "mysql://nope");
        let notice = form.update(FormMessage::PastedUrl("redis://nope".into()));
        assert!(notice.is_some_and(|n| n.contains("postgres://")));
    }

    #[test]
    fn profile_name_defaults_to_target_and_never_holds_password() {
        let mut form = ConnectionForm {
            kind: DriverKind::Postgres,
            password: "s3cret".into(),
            save_password: true,
            ..ConnectionForm::default()
        };
        let profile = form.to_profile("c1".into()).expect("valid");
        assert_eq!(profile.name, "postgres@localhost:5432/postgres");
        assert!(profile.save_password);

        // Back in the form, the password is not there: it must come from the keychain.
        form = ConnectionForm::from_profile(&profile);
        assert!(form.password.is_empty());
        assert!(form.needs_stored_password());
        let ConnectionConfig::Postgres(config) =
            form.to_config(Some("from-keychain".into()), None).expect("valid")
        else {
            panic!("expected PostgreSQL");
        };
        assert_eq!(config.password.as_deref(), Some("from-keychain"));
    }

    #[test]
    fn typed_password_wins_over_stored_one() {
        let form = ConnectionForm {
            kind: DriverKind::Postgres,
            password: "typed".into(),
            ..ConnectionForm::default()
        };
        let ConnectionConfig::Postgres(config) = form.to_config(Some("stored".into()), None).expect("valid")
        else {
            panic!("expected PostgreSQL");
        };
        assert_eq!(config.password.as_deref(), Some("typed"));
    }

    #[test]
    fn ssh_tunnel_round_trips_through_a_profile() {
        let mut form = ConnectionForm {
            kind: DriverKind::MySql,
            database: "shop".into(),
            save_password: true,
            ..ConnectionForm::default()
        };
        for message in [
            FormMessage::ToggleSsh,
            FormMessage::SshEnabled(true),
            FormMessage::SshHost("bastion".into()),
            FormMessage::SshUser("deploy".into()),
            FormMessage::SshUseKey(true),
            FormMessage::SshKeyPath("/keys/id_ed25519".into()),
            FormMessage::SshSecret("passphrase".into()),
        ] {
            form.update(message);
        }
        form.offer_host_key("SHA256:abc".into());
        form.trust_host_key();
        let profile = form.to_profile("c1".into()).expect("valid");
        assert_eq!(profile.detail(), "postgres@localhost:5432/shop via bastion");
        let ssh = profile.ssh().expect("tunnel");
        assert_eq!((ssh.port, ssh.host_key.as_deref()), (22, Some("SHA256:abc")));

        // Reopened, the secret must come from the keychain.
        let mut form = ConnectionForm::from_profile(&profile);
        assert!(form.ssh.open && form.ssh.enabled && form.ssh.use_key);
        form.password = "db".into();
        assert!(form.needs_stored_password(), "the SSH passphrase is stored");
        let ConnectionConfig::MySql(config) = form.to_config(None, Some("stored".into())).expect("valid")
        else {
            panic!("expected MySQL");
        };
        let ssh = config.ssh.expect("tunnel");
        assert_eq!(
            ssh.auth,
            castordb_core::SshAuth::PrivateKey {
                path: "/keys/id_ed25519".into(),
                passphrase: Some("stored".into())
            }
        );

        // Another server needs its key confirmed again.
        form.update(FormMessage::SshHost("other".into()));
        assert_eq!(form.ssh.host_key, None);
        form.update(FormMessage::SshEnabled(false));
        assert!(form.to_profile("c1".into()).expect("valid").ssh().is_none());
    }

    #[test]
    fn validation_errors() {
        let sqlite = ConnectionForm::default();
        assert_eq!(
            sqlite.to_config(None, None).unwrap_err(),
            "Choose a SQLite file first"
        );
        let pg = ConnectionForm {
            kind: DriverKind::Postgres,
            host: "  ".into(),
            ..ConnectionForm::default()
        };
        assert_eq!(pg.to_config(None, None).unwrap_err(), "Host is required");
        let mut ssh = ConnectionForm {
            kind: DriverKind::Postgres,
            ..ConnectionForm::default()
        };
        ssh.update(FormMessage::SshEnabled(true));
        assert_eq!(ssh.to_config(None, None).unwrap_err(), "SSH host is required");
        ssh.update(FormMessage::SshHost("bastion".into()));
        assert_eq!(ssh.to_config(None, None).unwrap_err(), "SSH user is required");
        ssh.update(FormMessage::SshUser("me".into()));
        ssh.update(FormMessage::SshUseKey(true));
        assert_eq!(
            ssh.to_config(None, None).unwrap_err(),
            "Choose a private key file for SSH"
        );
    }
}
