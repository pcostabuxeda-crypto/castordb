//! Saved connections.
//!
//! Non-secret settings live in `connections.toml` in the user's config
//! directory; passwords live only in the operating system's credential store
//! (Windows Credential Manager, macOS Keychain, Secret Service on Linux),
//! as do SSH passwords and private key passphrases.
//! Every function here does blocking I/O: call them through [`run_blocking`].

use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use castordb_core::{
    ClickHouseConfig, ConnectionConfig, DriverKind, LibSqlConfig, MySqlConfig, OracleConfig, PostgresConfig,
    SqlServerConfig, SshAuth, SshConfig, SslMode,
};
use serde::{Deserialize, Serialize};

const APP_NAME: &str = "CastorDB";
const FILE_NAME: &str = "connections.toml";
const KEYRING_SERVICE: &str = "castordb";

#[derive(Debug, thiserror::Error)]
pub enum ProfileError {
    #[error("no configuration directory is available for this user")]
    NoConfigDir,
    #[error("could not access {}: {source}", .path.display())]
    Io { path: PathBuf, source: std::io::Error },
    #[error("{} is not a valid connections file: {source}", .path.display())]
    Parse { path: PathBuf, source: toml::de::Error },
    #[error("could not write the connections file: {0}")]
    Serialize(#[from] toml::ser::Error),
    #[error("credential store: {0}")]
    Keyring(#[from] keyring::Error),
}

/// A saved connection. Never contains a password.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Profile {
    /// Stable identifier, also used as the key in the credential store.
    pub id: String,
    pub name: String,
    /// Groups connections in the list. Empty for none.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub folder: String,
    #[serde(flatten)]
    pub target: Target,
    /// Whether the password is kept in the OS credential store.
    #[serde(default)]
    pub save_password: bool,
    #[serde(default)]
    pub safety: crate::safety::Safety,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Target {
    DuckDb {
        path: PathBuf,
    },
    Sqlite {
        path: PathBuf,
    },
    Postgres {
        host: String,
        port: u16,
        database: String,
        user: String,
        #[serde(default, with = "SslModeDef")]
        ssl_mode: SslMode,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ca_file: Option<PathBuf>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ssh: Option<SshTunnel>,
    },
    /// MySQL or MariaDB.
    Mysql {
        host: String,
        port: u16,
        database: String,
        user: String,
        #[serde(default, with = "SslModeDef")]
        ssl_mode: SslMode,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ca_file: Option<PathBuf>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ssh: Option<SshTunnel>,
    },
    Sqlserver {
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        windows_auth: bool,
        host: String,
        port: u16,
        database: String,
        user: String,
        #[serde(default, with = "SslModeDef")]
        ssl_mode: SslMode,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ca_file: Option<PathBuf>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ssh: Option<SshTunnel>,
    },
    Clickhouse {
        host: String,
        port: u16,
        database: String,
        user: String,
        #[serde(default, with = "SslModeDef")]
        ssl_mode: SslMode,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ca_file: Option<PathBuf>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ssh: Option<SshTunnel>,
    },
    /// `database` is the service name.
    Oracle {
        host: String,
        port: u16,
        database: String,
        user: String,
        #[serde(default, with = "SslModeDef")]
        ssl_mode: SslMode,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ca_file: Option<PathBuf>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ssh: Option<SshTunnel>,
    },
    /// Its password is the auth token.
    Libsql {
        host: String,
        port: u16,
        #[serde(default, with = "SslModeDef")]
        ssl_mode: SslMode,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ca_file: Option<PathBuf>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ssh: Option<SshTunnel>,
    },
}

/// An SSH tunnel to reach a server. Its password or key passphrase lives in
/// the credential store, never here.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SshTunnel {
    pub host: String,
    pub port: u16,
    pub user: String,
    /// A private key file; `None` logs in with a password.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_path: Option<PathBuf>,
    /// The `SHA256:...` host key fingerprint the user trusted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_key: Option<String>,
}

impl SshTunnel {
    /// `secret` is the password, or the key's passphrase.
    pub fn to_config(&self, secret: Option<String>) -> SshConfig {
        SshConfig {
            host: self.host.clone(),
            port: self.port,
            user: self.user.clone(),
            auth: match &self.key_path {
                Some(path) => SshAuth::PrivateKey {
                    path: path.clone(),
                    passphrase: secret,
                },
                None => SshAuth::Password(secret.unwrap_or_default()),
            },
            host_key: self.host_key.clone(),
        }
    }
}

/// Serde mirror of the core's [`SslMode`] (the core has no serde dependency).
#[derive(Serialize, Deserialize)]
#[serde(remote = "SslMode", rename_all = "lowercase")]
enum SslModeDef {
    Disable,
    Prefer,
    Require,
    #[serde(rename = "verify-full")]
    VerifyFull,
}

impl Profile {
    pub fn kind(&self) -> DriverKind {
        match self.target {
            Target::Sqlite { .. } => DriverKind::Sqlite,
            Target::DuckDb { .. } => DriverKind::DuckDb,
            Target::Postgres { .. } => DriverKind::Postgres,
            Target::Mysql { .. } => DriverKind::MySql,
            Target::Sqlserver { .. } => DriverKind::SqlServer,
            Target::Clickhouse { .. } => DriverKind::ClickHouse,
            Target::Oracle { .. } => DriverKind::Oracle,
            Target::Libsql { .. } => DriverKind::LibSql,
        }
    }

    /// The connection for a file that other people or computers can read.
    /// It has nothing that belongs to this one: neither the key of its stored
    /// passwords nor the trust in its SSH server.
    fn portable(&self) -> Self {
        let mut profile = self.clone();
        profile.id = String::new();
        profile.save_password = false;
        match &mut profile.target {
            Target::Postgres { ssh, .. }
            | Target::Mysql { ssh, .. }
            | Target::Sqlserver { ssh, .. }
            | Target::Clickhouse { ssh, .. }
            | Target::Oracle { ssh, .. }
            | Target::Libsql { ssh, .. } => {
                if let Some(ssh) = ssh {
                    ssh.host_key = None;
                }
            }
            Target::Sqlite { .. } | Target::DuckDb { .. } => {}
        }
        profile
    }

    /// Short, password-free description shown under the name.
    pub fn detail(&self) -> String {
        match &self.target {
            Target::Sqlite { path } | Target::DuckDb { path } => path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.display().to_string()),
            Target::Postgres {
                host,
                port,
                database,
                user,
                ssh,
                ..
            }
            | Target::Mysql {
                host,
                port,
                database,
                user,
                ssh,
                ..
            }
            | Target::Clickhouse {
                host,
                port,
                database,
                user,
                ssh,
                ..
            }
            | Target::Oracle {
                host,
                port,
                database,
                user,
                ssh,
                ..
            } => match ssh {
                Some(ssh) => format!("{user}@{host}:{port}/{database} via {}", ssh.host),
                None => format!("{user}@{host}:{port}/{database}"),
            },
            Target::Sqlserver { ssh, .. } => {
                let label = self.to_config(None, None).label();
                match ssh {
                    Some(ssh) => format!("{label} via {}", ssh.host),
                    None => label,
                }
            }
            Target::Libsql { host, port, ssh, .. } => {
                let port = match *port {
                    LibSqlConfig::DEFAULT_PORT => String::new(),
                    port => format!(":{port}"),
                };
                match ssh {
                    Some(ssh) => format!("{host}{port} via {}", ssh.host),
                    None => format!("{host}{port}"),
                }
            }
        }
    }

    /// The SSH tunnel, for server targets that use one.
    pub fn ssh(&self) -> Option<&SshTunnel> {
        match &self.target {
            Target::Postgres { ssh, .. }
            | Target::Mysql { ssh, .. }
            | Target::Sqlserver { ssh, .. }
            | Target::Clickhouse { ssh, .. }
            | Target::Oracle { ssh, .. }
            | Target::Libsql { ssh, .. } => ssh.as_ref(),
            Target::Sqlite { .. } | Target::DuckDb { .. } => None,
        }
    }

    /// `ssh_secret` is the SSH password or private key passphrase.
    pub fn to_config(&self, password: Option<String>, ssh_secret: Option<String>) -> ConnectionConfig {
        let ssh = self.ssh().map(|ssh| ssh.to_config(ssh_secret));
        match &self.target {
            Target::Sqlite { path } => ConnectionConfig::Sqlite { path: path.clone() },
            Target::DuckDb { path } => ConnectionConfig::DuckDb { path: path.clone() },
            Target::Postgres {
                host,
                port,
                database,
                user,
                ssl_mode,
                ca_file,
                ..
            } => ConnectionConfig::Postgres(PostgresConfig {
                host: host.clone(),
                port: *port,
                database: database.clone(),
                user: user.clone(),
                password,
                ssl_mode: *ssl_mode,
                ca_file: ca_file.clone(),
                ssh,
            }),
            Target::Mysql {
                host,
                port,
                database,
                user,
                ssl_mode,
                ca_file,
                ..
            } => ConnectionConfig::MySql(MySqlConfig {
                host: host.clone(),
                port: *port,
                database: database.clone(),
                user: user.clone(),
                password,
                ssl_mode: *ssl_mode,
                ca_file: ca_file.clone(),
                ssh,
            }),
            Target::Sqlserver {
                windows_auth,
                host,
                port,
                database,
                user,
                ssl_mode,
                ca_file,
                ..
            } => ConnectionConfig::SqlServer(SqlServerConfig {
                windows_auth: *windows_auth,
                host: host.clone(),
                port: *port,
                database: database.clone(),
                user: user.clone(),
                password: password.filter(|_| !windows_auth),
                ssl_mode: *ssl_mode,
                ca_file: ca_file.clone(),
                ssh,
            }),
            Target::Clickhouse {
                host,
                port,
                database,
                user,
                ssl_mode,
                ca_file,
                ..
            } => ConnectionConfig::ClickHouse(ClickHouseConfig {
                host: host.clone(),
                port: *port,
                database: database.clone(),
                user: user.clone(),
                password,
                ssl_mode: *ssl_mode,
                ca_file: ca_file.clone(),
                ssh,
            }),
            Target::Oracle {
                host,
                port,
                database,
                user,
                ssl_mode,
                ca_file,
                ..
            } => ConnectionConfig::Oracle(OracleConfig {
                host: host.clone(),
                port: *port,
                database: database.clone(),
                user: user.clone(),
                password,
                ssl_mode: *ssl_mode,
                ca_file: ca_file.clone(),
                ssh,
            }),
            Target::Libsql {
                host,
                port,
                ssl_mode,
                ca_file,
                ..
            } => ConnectionConfig::LibSql(LibSqlConfig {
                host: host.clone(),
                port: *port,
                token: password,
                ssl_mode: *ssl_mode,
                ca_file: ca_file.clone(),
                ssh,
            }),
        }
    }
}

/// Generates an identifier that is unique for this user's profiles.
pub fn new_id() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or_default();
    format!("c{nanos:x}")
}

/// Writes the connections to a file to share, without passwords.
pub fn export(path: PathBuf, profiles: &[Profile]) -> Result<(), ProfileError> {
    let profiles: Vec<Profile> = profiles.iter().map(Profile::portable).collect();
    ProfileStore::at(path).save(&profiles)
}

/// Adds the connections of a shared file that are not in `profiles` yet and
/// returns how many. Each one gets its own identifier: with the one in the
/// file it could take the stored password of another connection.
pub fn merge(profiles: &mut Vec<Profile>, imported: &[Profile]) -> usize {
    let before = profiles.len();
    let id = new_id();
    for profile in imported {
        let profile = profile.portable();
        if !profiles.iter().any(|known| known.portable() == profile) {
            let id = format!("{id}-{}", profiles.len());
            profiles.push(Profile { id, ..profile });
        }
    }
    profiles.len() - before
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct ProfileFile {
    #[serde(default, rename = "connection")]
    connections: Vec<Profile>,
}

/// Reads and writes the connections file.
#[derive(Debug, Clone)]
pub struct ProfileStore {
    path: PathBuf,
}

impl ProfileStore {
    /// `<config dir>/CastorDB/connections.toml` for the current user.
    pub fn default_location() -> Result<Self, ProfileError> {
        directories::ProjectDirs::from("", "", APP_NAME)
            .map(|dirs| Self::at(dirs.config_dir().join(FILE_NAME)))
            .ok_or(ProfileError::NoConfigDir)
    }

    pub fn at(path: PathBuf) -> Self {
        Self { path }
    }

    pub fn path(&self) -> &std::path::Path {
        &self.path
    }

    /// Returns the saved profiles; a missing file means "none yet".
    pub fn load(&self) -> Result<Vec<Profile>, ProfileError> {
        let text = match std::fs::read_to_string(&self.path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(source) => return Err(self.io_error(source)),
        };
        let file: ProfileFile = toml::from_str(&text).map_err(|source| ProfileError::Parse {
            path: self.path.clone(),
            source,
        })?;
        Ok(file.connections)
    }

    /// Replaces the file atomically (write to a temporary file, then rename),
    /// so a crash never leaves a half-written file behind.
    pub fn save(&self, profiles: &[Profile]) -> Result<(), ProfileError> {
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir).map_err(|source| self.io_error(source))?;
        }
        let file = ProfileFile {
            connections: profiles.to_vec(),
        };
        let text = toml::to_string_pretty(&file)?;
        let temporary = self.path.with_extension("toml.tmp");
        std::fs::write(&temporary, text).map_err(|source| self.io_error(source))?;
        std::fs::rename(&temporary, &self.path).map_err(|source| self.io_error(source))
    }

    fn io_error(&self, source: std::io::Error) -> ProfileError {
        ProfileError::Io {
            path: self.path.clone(),
            source,
        }
    }
}

/// Which of a connection's secrets a credential store entry holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Secret {
    Database,
    /// The SSH password or private key passphrase.
    Ssh,
}

fn keyring_entry(profile_id: &str, secret: Secret) -> Result<keyring::Entry, ProfileError> {
    let account = match secret {
        Secret::Database => format!("connection/{profile_id}"),
        Secret::Ssh => format!("connection/{profile_id}/ssh"),
    };
    Ok(keyring::Entry::new(KEYRING_SERVICE, &account)?)
}

pub fn load_password(profile_id: &str, secret: Secret) -> Result<Option<String>, ProfileError> {
    match keyring_entry(profile_id, secret)?.get_password() {
        Ok(password) => Ok(Some(password)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

pub fn store_password(profile_id: &str, secret: Secret, password: &str) -> Result<(), ProfileError> {
    Ok(keyring_entry(profile_id, secret)?.set_password(password)?)
}

/// Removes a stored password; succeeds if there was none.
pub fn delete_password(profile_id: &str, secret: Secret) -> Result<(), ProfileError> {
    match keyring_entry(profile_id, secret)?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(error) => Err(error.into()),
    }
}

/// Runs blocking profile work on tokio's blocking pool and turns errors into
/// display strings (Iced messages must be `Clone`).
pub async fn run_blocking<T, F>(work: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, ProfileError> + Send + 'static,
{
    match tokio::task::spawn_blocking(work).await {
        Ok(result) => result.map_err(|error| error.to_string()),
        Err(error) => Err(format!("background task failed: {error}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn samples() -> Vec<Profile> {
        vec![
            Profile {
                id: "c1".into(),
                safety: Default::default(),
                name: "Local file".into(),
                folder: String::new(),
                target: Target::Sqlite {
                    path: PathBuf::from("C:/data/app.db"),
                },
                save_password: false,
            },
            Profile {
                id: "c2".into(),
                safety: crate::safety::Safety {
                    environment: crate::safety::Environment::Production,
                    color: "#b3c4d5".into(),
                    read_only: true,
                },
                name: "Staging".into(),
                folder: "Work".into(),
                target: Target::Postgres {
                    host: "db.example.com".into(),
                    port: 6543,
                    database: "sales".into(),
                    user: "app".into(),
                    ssl_mode: SslMode::Require,
                    ca_file: None,
                    ssh: Some(SshTunnel {
                        host: "bastion.example.com".into(),
                        port: 2222,
                        user: "deploy".into(),
                        key_path: Some(PathBuf::from("C:/keys/id_ed25519")),
                        host_key: Some("SHA256:abc".into()),
                    }),
                },
                save_password: true,
            },
            Profile {
                id: "c3".into(),
                safety: Default::default(),
                name: "Shop".into(),
                folder: String::new(),
                target: Target::Mysql {
                    host: "mysql.example.com".into(),
                    port: 3306,
                    database: "shop".into(),
                    user: "root".into(),
                    ssl_mode: SslMode::Prefer,
                    ca_file: None,
                    ssh: Some(SshTunnel {
                        host: "jump".into(),
                        port: 22,
                        user: "me".into(),
                        key_path: None,
                        host_key: None,
                    }),
                },
                save_password: true,
            },
            Profile {
                id: "c4".into(),
                safety: Default::default(),
                name: "Warehouse".into(),
                folder: String::new(),
                target: Target::Sqlserver {
                    windows_auth: false,
                    host: "sql.example.com".into(),
                    port: 1433,
                    database: "warehouse".into(),
                    user: "sa".into(),
                    ssl_mode: SslMode::Require,
                    ca_file: None,
                    ssh: None,
                },
                save_password: false,
            },
            Profile {
                id: "c5".into(),
                safety: Default::default(),
                name: "Logs".into(),
                folder: String::new(),
                target: Target::Clickhouse {
                    host: "logs.example.com".into(),
                    port: 8443,
                    database: "default".into(),
                    user: "default".into(),
                    ssl_mode: SslMode::VerifyFull,
                    ca_file: Some("/certs/ca.pem".into()),
                    ssh: None,
                },
                save_password: false,
            },
            Profile {
                id: "c6".into(),
                safety: Default::default(),
                name: "Billing".into(),
                folder: String::new(),
                target: Target::Oracle {
                    host: "ora.example.com".into(),
                    port: 1521,
                    database: "ORCLPDB1".into(),
                    user: "billing".into(),
                    ssl_mode: SslMode::Prefer,
                    ca_file: None,
                    ssh: None,
                },
                save_password: false,
            },
            Profile {
                id: "c7".into(),
                safety: Default::default(),
                name: "Edge".into(),
                folder: String::new(),
                target: Target::Libsql {
                    host: "shop-acme.turso.io".into(),
                    port: 443,
                    ssl_mode: SslMode::VerifyFull,
                    ca_file: None,
                    ssh: None,
                },
                save_password: true,
            },
        ]
    }

    #[test]
    fn missing_file_means_no_profiles() {
        let dir = tempfile::tempdir().expect("temp dir");
        let store = ProfileStore::at(dir.path().join("nested").join(FILE_NAME));
        assert_eq!(store.load().expect("load"), Vec::new());
    }

    #[test]
    fn round_trip_keeps_every_field_and_no_secret() {
        let dir = tempfile::tempdir().expect("temp dir");
        let store = ProfileStore::at(dir.path().join("nested").join(FILE_NAME));
        store.save(&samples()).expect("save");
        assert_eq!(store.load().expect("load"), samples());

        let text = std::fs::read_to_string(store.path()).expect("read");
        assert!(text.contains("kind = \"postgres\""), "{text}");
        assert!(text.contains("kind = \"mysql\""), "{text}");
        assert_eq!(samples()[2].kind(), DriverKind::MySql);
        assert_eq!(samples()[2].detail(), "root@mysql.example.com:3306/shop via jump");
        assert!(matches!(
            samples()[2].to_config(None, None),
            ConnectionConfig::MySql(_)
        ));
        assert!(text.contains("kind = \"sqlserver\""), "{text}");
        assert!(!text.contains("windows_auth"));
        let old = &store.load().unwrap()[3];
        let ConnectionConfig::SqlServer(server) = old.to_config(Some("saved".into()), None) else {
            panic!("expected SQL Server");
        };
        assert!(!server.windows_auth);
        assert_eq!(server.password.as_deref(), Some("saved"));
        assert_eq!(server.label(), "sa@sql.example.com:1433/warehouse");
        assert_eq!(samples()[3].kind(), DriverKind::SqlServer);
        assert!(matches!(
            samples()[3].to_config(None, None),
            ConnectionConfig::SqlServer(_)
        ));
        assert!(text.contains("kind = \"clickhouse\""), "{text}");
        assert!(matches!(
            samples()[4].to_config(None, None),
            ConnectionConfig::ClickHouse(_)
        ));
        assert!(text.contains("kind = \"oracle\""), "{text}");
        assert!(matches!(
            samples()[5].to_config(None, None),
            ConnectionConfig::Oracle(_)
        ));
        assert!(text.contains("kind = \"libsql\""), "{text}");
        assert!(matches!(
            samples()[6].to_config(Some("token".into()), None),
            ConnectionConfig::LibSql(config) if config.token.as_deref() == Some("token")
        ));
        assert!(text.contains("ssl_mode = \"require\""), "{text}");
        assert!(text.contains("ssl_mode = \"verify-full\""), "{text}");
        assert!(text.contains("ca_file = \"/certs/ca.pem\""), "{text}");
        assert!(text.contains("key_path = "), "{text}");
        assert!(text.contains("host_key = \"SHA256:abc\""), "{text}");
        assert!(
            !text.lines().any(|line| line.trim_start().starts_with("password")),
            "{text}"
        );
        assert!(!store.path().with_extension("toml.tmp").exists());
    }

    #[test]
    fn missing_ssl_mode_defaults_to_prefer() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join(FILE_NAME);
        std::fs::write(
            &path,
            "[[connection]]\nid = \"c9\"\nname = \"Old\"\nkind = \"postgres\"\n\
             host = \"localhost\"\nport = 5432\ndatabase = \"postgres\"\nuser = \"me\"\n",
        )
        .expect("write");
        let profiles = ProfileStore::at(path).load().expect("load");
        assert!(matches!(
            profiles[0].target,
            Target::Postgres {
                ssl_mode: SslMode::Prefer,
                ca_file: None,
                ..
            }
        ));
        assert!(!profiles[0].save_password);
        assert_eq!(profiles[0].safety, crate::safety::Safety::default());
    }

    #[test]
    fn a_shared_file_adds_new_connections_without_secrets() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("shared.toml");
        export(path.clone(), &samples()).expect("export");
        let text = std::fs::read_to_string(&path).expect("read");
        for private in ["c2", "SHA256", "save_password = true"] {
            assert!(!text.contains(private), "{private}\n{text}");
        }
        assert!(text.contains("folder = \"Work\""), "{text}");

        let shared = ProfileStore::at(path).load().expect("load");
        let mut same = samples();
        assert_eq!(merge(&mut same, &shared), 0);
        assert_eq!(same, samples());

        // A file made by hand cannot take the password stored for `c2`.
        let mut forged = samples();
        forged[1].name = "Other".into();
        let mut profiles = samples();
        assert_eq!(merge(&mut profiles, &forged), 1);
        assert_eq!(profiles[..samples().len()], samples());
        let added = &profiles[samples().len()];
        assert_eq!((added.name.as_str(), added.folder.as_str()), ("Other", "Work"));
        assert!(!added.save_password && added.id != "c2");
        assert!(added.ssh().is_some_and(|ssh| ssh.host_key.is_none()));

        let mut empty = Vec::new();
        assert_eq!(merge(&mut empty, &shared), samples().len());
        let ids: std::collections::HashSet<_> = empty.iter().map(|profile| &profile.id).collect();
        assert_eq!(ids.len(), samples().len());
    }

    #[test]
    fn corrupt_file_is_reported_not_overwritten() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join(FILE_NAME);
        std::fs::write(&path, "this is = = not toml").expect("write");
        let error = ProfileStore::at(path.clone()).load().expect_err("must fail");
        assert!(
            error.to_string().contains("not a valid connections file"),
            "{error}"
        );
        assert_eq!(
            std::fs::read_to_string(path).expect("read"),
            "this is = = not toml"
        );
    }

    #[test]
    fn profile_builds_the_matching_config() {
        let profiles = samples();
        let ConnectionConfig::Postgres(config) =
            profiles[1].to_config(Some("s3cret".into()), Some("key pass".into()))
        else {
            panic!("expected a PostgreSQL config");
        };
        assert_eq!(config.port, 6543);
        assert_eq!(config.password.as_deref(), Some("s3cret"));
        let ssh = config.ssh.expect("tunnel");
        assert_eq!(
            (ssh.host.as_str(), ssh.port, ssh.user.as_str()),
            ("bastion.example.com", 2222, "deploy")
        );
        assert_eq!(ssh.host_key.as_deref(), Some("SHA256:abc"));
        assert_eq!(
            ssh.auth,
            SshAuth::PrivateKey {
                path: "C:/keys/id_ed25519".into(),
                passphrase: Some("key pass".into())
            }
        );
        let ConnectionConfig::MySql(config) = profiles[2].to_config(None, Some("pw".into())) else {
            panic!("expected a MySQL config");
        };
        assert_eq!(config.ssh.expect("tunnel").auth, SshAuth::Password("pw".into()));
        assert_eq!(
            profiles[1].detail(),
            "app@db.example.com:6543/sales via bastion.example.com"
        );
        assert_eq!(profiles[0].detail(), "app.db");
    }

    /// Touches the real OS credential store, so it only runs on request:
    /// `cargo test -p castordb-ui -- --ignored`.
    #[test]
    #[ignore]
    fn keyring_round_trip() {
        let id = format!("test-{}", new_id());
        assert_eq!(load_password(&id, Secret::Database).expect("load"), None);
        store_password(&id, Secret::Database, "p@ss").expect("store");
        store_password(&id, Secret::Ssh, "ssh pass").expect("store");
        assert_eq!(
            load_password(&id, Secret::Database).expect("load").as_deref(),
            Some("p@ss")
        );
        assert_eq!(
            load_password(&id, Secret::Ssh).expect("load").as_deref(),
            Some("ssh pass")
        );
        for secret in [Secret::Database, Secret::Ssh] {
            delete_password(&id, secret).expect("delete");
            assert_eq!(load_password(&id, secret).expect("load"), None);
            delete_password(&id, secret).expect("deleting twice is fine");
        }
    }
}
