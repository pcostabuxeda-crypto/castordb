//! Saved connections.
//!
//! Non-secret settings live in `connections.toml` in the user's config
//! directory; passwords live only in the operating system's credential store
//! (Windows Credential Manager, macOS Keychain, Secret Service on Linux).
//! Every function here does blocking I/O: call them through [`run_blocking`].

use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use castordb_core::{ConnectionConfig, DriverKind, MySqlConfig, PostgresConfig, SqlServerConfig, SslMode};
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
    },
    /// MySQL or MariaDB.
    Mysql {
        host: String,
        port: u16,
        database: String,
        user: String,
        #[serde(default, with = "SslModeDef")]
        ssl_mode: SslMode,
    },
    Sqlserver {
        host: String,
        port: u16,
        database: String,
        user: String,
        #[serde(default, with = "SslModeDef")]
        ssl_mode: SslMode,
    },
}

/// Serde mirror of the core's [`SslMode`] (the core has no serde dependency).
#[derive(Serialize, Deserialize)]
#[serde(remote = "SslMode", rename_all = "lowercase")]
enum SslModeDef {
    Disable,
    Prefer,
    Require,
}

impl Profile {
    pub fn kind(&self) -> DriverKind {
        match self.target {
            Target::Sqlite { .. } => DriverKind::Sqlite,
            Target::DuckDb { .. } => DriverKind::DuckDb,
            Target::Postgres { .. } => DriverKind::Postgres,
            Target::Mysql { .. } => DriverKind::MySql,
            Target::Sqlserver { .. } => DriverKind::SqlServer,
        }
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
                ..
            }
            | Target::Mysql {
                host,
                port,
                database,
                user,
                ..
            }
            | Target::Sqlserver {
                host,
                port,
                database,
                user,
                ..
            } => format!("{user}@{host}:{port}/{database}"),
        }
    }

    pub fn to_config(&self, password: Option<String>) -> ConnectionConfig {
        match &self.target {
            Target::Sqlite { path } => ConnectionConfig::Sqlite { path: path.clone() },
            Target::DuckDb { path } => ConnectionConfig::DuckDb { path: path.clone() },
            Target::Postgres {
                host,
                port,
                database,
                user,
                ssl_mode,
            } => ConnectionConfig::Postgres(PostgresConfig {
                host: host.clone(),
                port: *port,
                database: database.clone(),
                user: user.clone(),
                password,
                ssl_mode: *ssl_mode,
            }),
            Target::Mysql {
                host,
                port,
                database,
                user,
                ssl_mode,
            } => ConnectionConfig::MySql(MySqlConfig {
                host: host.clone(),
                port: *port,
                database: database.clone(),
                user: user.clone(),
                password,
                ssl_mode: *ssl_mode,
            }),
            Target::Sqlserver {
                host,
                port,
                database,
                user,
                ssl_mode,
            } => ConnectionConfig::SqlServer(SqlServerConfig {
                host: host.clone(),
                port: *port,
                database: database.clone(),
                user: user.clone(),
                password,
                ssl_mode: *ssl_mode,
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

    #[cfg(test)]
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

fn keyring_entry(profile_id: &str) -> Result<keyring::Entry, ProfileError> {
    Ok(keyring::Entry::new(
        KEYRING_SERVICE,
        &format!("connection/{profile_id}"),
    )?)
}

pub fn load_password(profile_id: &str) -> Result<Option<String>, ProfileError> {
    match keyring_entry(profile_id)?.get_password() {
        Ok(password) => Ok(Some(password)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

pub fn store_password(profile_id: &str, password: &str) -> Result<(), ProfileError> {
    Ok(keyring_entry(profile_id)?.set_password(password)?)
}

/// Removes a stored password; succeeds if there was none.
pub fn delete_password(profile_id: &str) -> Result<(), ProfileError> {
    match keyring_entry(profile_id)?.delete_credential() {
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
                target: Target::Postgres {
                    host: "db.example.com".into(),
                    port: 6543,
                    database: "sales".into(),
                    user: "app".into(),
                    ssl_mode: SslMode::Require,
                },
                save_password: true,
            },
            Profile {
                id: "c3".into(),
                safety: Default::default(),
                name: "Shop".into(),
                target: Target::Mysql {
                    host: "mysql.example.com".into(),
                    port: 3306,
                    database: "shop".into(),
                    user: "root".into(),
                    ssl_mode: SslMode::Prefer,
                },
                save_password: true,
            },
            Profile {
                id: "c4".into(),
                safety: Default::default(),
                name: "Warehouse".into(),
                target: Target::Sqlserver {
                    host: "sql.example.com".into(),
                    port: 1433,
                    database: "warehouse".into(),
                    user: "sa".into(),
                    ssl_mode: SslMode::Require,
                },
                save_password: false,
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
        assert_eq!(samples()[2].detail(), "root@mysql.example.com:3306/shop");
        assert!(matches!(samples()[2].to_config(None), ConnectionConfig::MySql(_)));
        assert!(text.contains("kind = \"sqlserver\""), "{text}");
        assert_eq!(samples()[3].kind(), DriverKind::SqlServer);
        assert!(matches!(
            samples()[3].to_config(None),
            ConnectionConfig::SqlServer(_)
        ));
        assert!(text.contains("ssl_mode = \"require\""), "{text}");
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
                ..
            }
        ));
        assert!(!profiles[0].save_password);
        assert_eq!(profiles[0].safety, crate::safety::Safety::default());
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
        let ConnectionConfig::Postgres(config) = profiles[1].to_config(Some("s3cret".into())) else {
            panic!("expected a PostgreSQL config");
        };
        assert_eq!(config.port, 6543);
        assert_eq!(config.password.as_deref(), Some("s3cret"));
        assert_eq!(profiles[1].detail(), "app@db.example.com:6543/sales");
        assert_eq!(profiles[0].detail(), "app.db");
    }

    /// Touches the real OS credential store, so it only runs on request:
    /// `cargo test -p castordb-ui -- --ignored`.
    #[test]
    #[ignore]
    fn keyring_round_trip() {
        let id = format!("test-{}", new_id());
        assert_eq!(load_password(&id).expect("load"), None);
        store_password(&id, "p@ss").expect("store");
        assert_eq!(load_password(&id).expect("load").as_deref(), Some("p@ss"));
        delete_password(&id).expect("delete");
        assert_eq!(load_password(&id).expect("load"), None);
        delete_password(&id).expect("deleting twice is fine");
    }
}
