//! SSH tunnels, like `ssh -L`: a port on 127.0.0.1 whose connections the SSH
//! server forwards to the database host. The tunnel belongs to the driver that
//! uses it, so it closes when that connection closes.

use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use russh::client::{self, Handle};
use russh::keys::{self, HashAlg, PrivateKeyWithHashAlg, PublicKey, PublicKeyOrCertificate};
use russh::Disconnect;
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio::task::{JoinHandle, JoinSet};
use tokio_util::sync::CancellationToken;

use super::DatabaseDriver;
use crate::config::{DriverKind, SshAuth, SshConfig};
use crate::error::DbError;
use crate::import::ImportBatch;
use crate::query::{QueryCursor, QueryOptions};
use crate::types::{ColumnInfo, TableInfo, TableRef};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// An open SSH session listening on a local port.
pub struct Tunnel {
    local_port: u16,
    session: Arc<Handle<Verifier>>,
    forwarder: JoinHandle<()>,
}

impl Tunnel {
    /// Logs in to the SSH server, checks that it can reach `host:port`, then
    /// listens on a free local port.
    pub async fn open(ssh: &SshConfig, host: &str, port: u16) -> Result<Self, DbError> {
        let session = async {
            let session = login(ssh).await?;
            // Report an unreachable database here, not as a reset connection later.
            let probe = session
                .channel_open_direct_tcpip(host, port.into(), "127.0.0.1", 0)
                .await
                .map_err(|error| {
                    DbError::Ssh(format!("{} could not reach {host}:{port}: {error}", ssh.host))
                })?;
            let _ = probe.close().await;
            Ok::<_, DbError>(session)
        };
        let session = tokio::time::timeout(CONNECT_TIMEOUT, session)
            .await
            .map_err(|_| DbError::ConnectTimeout(CONNECT_TIMEOUT.as_secs()))??;

        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let local_port = listener.local_addr()?.port();
        let session = Arc::new(session);
        let forwarder = tokio::spawn(forward(listener, Arc::clone(&session), host.to_owned(), port));
        Ok(Self {
            local_port,
            session,
            forwarder,
        })
    }

    pub fn local_port(&self) -> u16 {
        self.local_port
    }

    /// Stops forwarding and says goodbye to the SSH server.
    pub async fn close(&self) {
        self.forwarder.abort();
        let _ = self.session.disconnect(Disconnect::ByApplication, "", "en").await;
    }
}

impl Drop for Tunnel {
    fn drop(&mut self) {
        // Aborting drops the listener and every forwarded channel; the SSH
        // session ends once the last handle is gone.
        self.forwarder.abort();
    }
}

async fn login(ssh: &SshConfig) -> Result<Handle<Verifier>, DbError> {
    let config = Arc::new(client::Config {
        keepalive_interval: Some(Duration::from_secs(30)),
        nodelay: true,
        ..client::Config::default()
    });
    let verifier = Verifier {
        host: ssh.host.clone(),
        port: ssh.port,
        pinned: ssh.host_key.clone(),
        known_hosts: std::env::home_dir().map(|home| home.join(".ssh").join("known_hosts")),
    };
    let mut session = client::connect(config, (ssh.host.as_str(), ssh.port), verifier)
        .await
        .map_err(|error| error.into_db(ssh))?;
    let result = match &ssh.auth {
        SshAuth::Password(password) => session.authenticate_password(&ssh.user, password).await,
        SshAuth::PrivateKey { path, passphrase } => {
            let key = keys::load_secret_key(path, passphrase.as_deref()).map_err(|error| {
                DbError::Ssh(format!(
                    "could not read the private key {}: {error}",
                    path.display()
                ))
            })?;
            let hash = session
                .best_supported_rsa_hash()
                .await
                .map_err(|error| SshError::Ssh(error).into_db(ssh))?
                .flatten();
            session
                .authenticate_publickey(&ssh.user, PrivateKeyWithHashAlg::new(Arc::new(key), hash))
                .await
        }
    };
    let result = result.map_err(|error| SshError::Ssh(error).into_db(ssh))?;
    if !result.success() {
        return Err(DbError::Ssh(format!(
            "{}@{} rejected the {}",
            ssh.user,
            ssh.host,
            match ssh.auth {
                SshAuth::Password(_) => "password",
                SshAuth::PrivateKey { .. } => "private key",
            }
        )));
    }
    Ok(session)
}

/// Accepts local connections and forwards each one through its own channel.
async fn forward(listener: TcpListener, session: Arc<Handle<Verifier>>, host: String, port: u16) {
    // Dropped (and so aborted) with this task.
    let mut connections = JoinSet::new();
    loop {
        while connections.try_join_next().is_some() {}
        let (mut socket, peer) = match listener.accept().await {
            Ok(accepted) => accepted,
            Err(_) => {
                // Usually a client that gave up before being accepted.
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            }
        };
        let session = Arc::clone(&session);
        let host = host.clone();
        connections.spawn(async move {
            let channel = session
                .channel_open_direct_tcpip(host, port.into(), peer.ip().to_string(), peer.port().into())
                .await;
            // On failure the socket closes and the driver reports the reset.
            if let Ok(channel) = channel {
                let _ = tokio::io::copy_bidirectional(&mut socket, &mut channel.into_stream()).await;
            }
        });
    }
}

/// Accepts the server only if `~/.ssh/known_hosts` or the saved fingerprint knows its key.
struct Verifier {
    host: String,
    port: u16,
    pinned: Option<String>,
    known_hosts: Option<PathBuf>,
}

#[derive(Debug)]
enum SshError {
    Ssh(russh::Error),
    UnknownHostKey(String),
    HostKeyChanged(String),
}

impl From<russh::Error> for SshError {
    fn from(error: russh::Error) -> Self {
        Self::Ssh(error)
    }
}

impl SshError {
    fn into_db(self, ssh: &SshConfig) -> DbError {
        let server = format!("{}:{}", ssh.host, ssh.port);
        match self {
            Self::Ssh(error) => DbError::Ssh(format!("{server}: {error}")),
            Self::UnknownHostKey(fingerprint) => DbError::UnknownHostKey {
                host: server,
                fingerprint,
            },
            Self::HostKeyChanged(source) => DbError::Ssh(format!(
                "the host key of {server} does not match {source}. Someone may be intercepting \
                 the connection: confirm the server's key with its administrator."
            )),
        }
    }
}

impl client::Handler for Verifier {
    type Error = SshError;

    async fn check_server_key(&mut self, key: &PublicKeyOrCertificate) -> Result<bool, SshError> {
        let key = match key {
            PublicKeyOrCertificate::PublicKey { key, .. } => key.clone(),
            PublicKeyOrCertificate::Certificate(certificate) => {
                PublicKey::from(certificate.public_key().clone())
            }
        };
        verify(
            &self.host,
            self.port,
            &key,
            self.pinned.as_deref(),
            self.known_hosts.as_deref(),
        )
    }
}

/// `known_hosts` wins when it lists the host; otherwise the key must match
/// the fingerprint the user accepted. An unknown key is never accepted here.
fn verify(
    host: &str,
    port: u16,
    key: &PublicKey,
    pinned: Option<&str>,
    known_hosts: Option<&Path>,
) -> Result<bool, SshError> {
    if let Some(path) = known_hosts {
        match keys::check_known_hosts_path(host, port, key, path) {
            Ok(true) => return Ok(true),
            Err(keys::Error::KeyChanged { line }) => {
                return Err(SshError::HostKeyChanged(format!(
                    "{} line {line}",
                    path.display()
                )))
            }
            // Not listed, or an unreadable file: fall back to the saved fingerprint.
            Ok(false) | Err(_) => {}
        }
    }
    let fingerprint = fingerprint(key);
    match pinned {
        Some(pinned) if pinned == fingerprint => Ok(true),
        Some(_) => Err(SshError::HostKeyChanged(
            "the key saved with this connection".into(),
        )),
        None => Err(SshError::UnknownHostKey(fingerprint)),
    }
}

/// `SHA256:<base64>`, as printed by `ssh-keygen -l`.
fn fingerprint(key: &PublicKey) -> String {
    key.fingerprint(HashAlg::Sha256).to_string()
}

/// A driver whose connections go through `tunnel`; closing it closes the tunnel.
pub(super) struct TunneledDriver {
    pub(super) inner: Arc<dyn DatabaseDriver>,
    pub(super) tunnel: Tunnel,
    pub(super) label: String,
}

#[async_trait]
impl DatabaseDriver for TunneledDriver {
    fn kind(&self) -> DriverKind {
        self.inner.kind()
    }

    fn is_read_only(&self) -> bool {
        self.inner.is_read_only()
    }

    fn label(&self) -> &str {
        &self.label
    }

    async fn list_tables(&self) -> Result<Vec<TableInfo>, DbError> {
        self.inner.list_tables().await
    }

    async fn list_columns(&self, table: &TableRef) -> Result<Vec<ColumnInfo>, DbError> {
        self.inner.list_columns(table).await
    }

    async fn explain(&self, sql: &str) -> Result<Vec<crate::plan::Step>, DbError> {
        self.inner.explain(sql).await
    }

    async fn schema(&self) -> Result<crate::schema::Schema, DbError> {
        self.inner.schema().await
    }

    async fn structure(&self, table: &TableRef) -> Result<crate::structure::Structure, DbError> {
        self.inner.structure(table).await
    }

    async fn running_queries(&self) -> Result<Vec<crate::activity::Running>, DbError> {
        self.inner.running_queries().await
    }

    async fn stop_query(&self, id: &str) -> Result<(), DbError> {
        self.inner.stop_query(id).await
    }

    async fn begin(&self) -> Result<Box<dyn crate::transaction::Session>, DbError> {
        self.inner.begin().await
    }

    async fn apply_edits(&self, plan: &crate::edits::EditPlan) -> Result<(), DbError> {
        self.inner.apply_edits(plan).await
    }

    fn execute(&self, sql: String, options: QueryOptions) -> QueryCursor {
        self.inner.execute(sql, options)
    }

    async fn import(
        &self,
        setup: Option<String>,
        table: &TableRef,
        columns: &[String],
        rows: mpsc::Receiver<ImportBatch>,
        cancel: &CancellationToken,
    ) -> Result<u64, DbError> {
        self.inner.import(setup, table, columns, rows, cancel).await
    }

    async fn close(&self) {
        self.inner.close().await;
        self.tunnel.close().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIBoDASLf3+FuMmx0JHQ45Y3O2hHfLmyUX8FD2vYA9pF5";
    const OTHER: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIIgtcSeYMmOWhYbJDFkcxwWNuuQvzqE/82U4XsB1xM7I";

    fn key(line: &str) -> PublicKey {
        PublicKey::from_openssh(line).expect("valid key")
    }

    #[test]
    fn unknown_keys_need_the_users_ok() {
        let server = key(KEY);
        let Err(SshError::UnknownHostKey(fp)) = verify("db", 22, &server, None, None) else {
            panic!("an unknown key must not be accepted");
        };
        assert!(fp.starts_with("SHA256:"), "{fp}");
        assert!(verify("db", 22, &server, Some(&fp), None).is_ok_and(|ok| ok));
        assert!(matches!(
            verify("db", 22, &key(OTHER), Some(&fp), None),
            Err(SshError::HostKeyChanged(_))
        ));
    }

    #[test]
    fn known_hosts_accepts_listed_keys_and_rejects_changed_ones() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("known_hosts");
        std::fs::write(&path, format!("bastion {KEY}\n[bastion]:2222 {KEY}\n")).expect("write");
        let ok = |host, port, line| verify(host, port, &key(line), None, Some(&path));
        assert!(ok("bastion", 22, KEY).is_ok_and(|ok| ok));
        assert!(ok("bastion", 2222, KEY).is_ok_and(|ok| ok));
        assert!(matches!(
            ok("bastion", 22, OTHER),
            Err(SshError::HostKeyChanged(_))
        ));
        // Not listed: the saved fingerprint decides.
        assert!(matches!(ok("other", 22, KEY), Err(SshError::UnknownHostKey(_))));
        let missing = dir.path().join("missing");
        assert!(matches!(
            verify("bastion", 22, &key(KEY), None, Some(&missing)),
            Err(SshError::UnknownHostKey(_))
        ));
    }
}
