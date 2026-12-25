//! Certificate checks of `verify-full` against servers inside the test process.
//!
//! The servers only speak enough of each protocol to reach the TLS handshake,
//! then hang up. SQL Server wraps its handshake, so `sqlserver.rs` covers it.

#[path = "common/ssh.rs"]
mod server;

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use castordb_core::{
    connect, ClickHouseConfig, ConnectionConfig, DbError, DriverKind, LibSqlConfig, MySqlConfig,
    OracleConfig, PostgresConfig, SshAuth, SshConfig, SslMode,
};
use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio_rustls::rustls::{self, ServerConfig};
use tokio_rustls::TlsAcceptor;

type Result<T, E = Box<dyn std::error::Error>> = std::result::Result<T, E>;

const ENGINES: [DriverKind; 5] = [
    DriverKind::Postgres,
    DriverKind::MySql,
    DriverKind::ClickHouse,
    DriverKind::Oracle,
    DriverKind::LibSql,
];

/// A CA, its PEM file and a certificate it issued for `localhost`.
struct Authority {
    file: PathBuf,
    tls: TlsAcceptor,
    _dir: tempfile::TempDir,
}

fn authority() -> Result<Authority> {
    let mut ca = CertificateParams::new(Vec::new())?;
    ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let ca_key = KeyPair::generate()?;
    let dir = tempfile::tempdir()?;
    let file = dir.path().join("ca.pem");
    std::fs::write(&file, ca.self_signed(&ca_key)?.pem())?;

    let key = KeyPair::generate()?;
    let certificate =
        CertificateParams::new(vec!["localhost".into()])?.signed_by(&key, &Issuer::new(ca, ca_key))?;
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_single_cert(
            vec![certificate.der().clone()],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.serialize_der())),
        )?;
    Ok(Authority {
        file,
        tls: TlsAcceptor::from(Arc::new(config)),
        _dir: dir,
    })
}

/// Starts a server. Returns its port and how many handshakes clients completed.
async fn serve(kind: DriverKind, tls: TlsAcceptor) -> Result<(u16, Arc<AtomicUsize>)> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let accepted = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&accepted);
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            if greet(kind, &mut socket).await.is_ok() && tls.accept(socket).await.is_ok() {
                count.fetch_add(1, Ordering::SeqCst);
            }
        }
    });
    Ok((port, accepted))
}

/// What each server exchanges before TLS starts.
async fn greet(kind: DriverKind, socket: &mut TcpStream) -> std::io::Result<()> {
    match kind {
        DriverKind::Postgres => {
            socket.read_exact(&mut [0; 8]).await?;
            socket.write_all(b"S").await
        }
        DriverKind::MySql => {
            // Protocol 10 with the capabilities PROTOCOL_41, SSL, SECURE_CONNECTION and PLUGIN_AUTH.
            let mut hello = b"\x0a8.0.0\0\x01\0\0\x0012345678\0\x00\x8a\x2d\x02\0\x08\0\x15".to_vec();
            hello.extend([0; 10]);
            hello.extend(b"123456789012\0mysql_native_password\0");
            socket.write_all(&[hello.len() as u8, 0, 0, 0]).await?;
            socket.write_all(&hello).await?;
            socket.read_exact(&mut [0; 36]).await.map(|_| ())
        }
        _ => Ok(()),
    }
}

fn config(
    kind: DriverKind,
    host: &str,
    port: u16,
    ssl_mode: SslMode,
    ca_file: Option<PathBuf>,
    ssh: Option<SshConfig>,
) -> ConnectionConfig {
    let host = host.to_owned();
    match kind {
        DriverKind::Postgres => ConnectionConfig::Postgres(PostgresConfig {
            host,
            port,
            ssl_mode,
            ca_file,
            ssh,
            ..PostgresConfig::default()
        }),
        DriverKind::MySql => ConnectionConfig::MySql(MySqlConfig {
            host,
            port,
            ssl_mode,
            ca_file,
            ssh,
            ..MySqlConfig::default()
        }),
        DriverKind::Oracle => ConnectionConfig::Oracle(OracleConfig {
            host,
            port,
            database: "FREEPDB1".into(),
            ssl_mode,
            ca_file,
            ssh,
            ..OracleConfig::default()
        }),
        DriverKind::LibSql => ConnectionConfig::LibSql(LibSqlConfig {
            host,
            port,
            token: None,
            ssl_mode,
            ca_file,
            ssh,
        }),
        _ => ConnectionConfig::ClickHouse(ClickHouseConfig {
            host,
            port,
            ssl_mode,
            ca_file,
            ssh,
            ..ClickHouseConfig::default()
        }),
    }
}

/// These servers never log anyone in, so connecting always fails.
async fn fails(config: ConnectionConfig) -> Result<DbError> {
    match connect(&config).await {
        Ok(_) => Err("the test server let a client in".into()),
        Err(error) => Ok(error),
    }
}

#[tokio::test]
async fn verify_full_checks_the_authority_and_the_host_name() -> Result<()> {
    let ours = authority()?;
    let other = authority()?;
    for kind in ENGINES {
        let (port, accepted) = serve(kind, ours.tls.clone()).await?;
        let refused =
            |host, ca: Option<&PathBuf>| config(kind, host, port, SslMode::VerifyFull, ca.cloned(), None);
        for (case, reason) in [
            (refused("localhost", None), "does not know"),
            (refused("localhost", Some(&other.file)), "does not know"),
            (refused("127.0.0.1", Some(&ours.file)), "another host name"),
        ] {
            let error = fails(case).await?;
            assert!(
                matches!(&error, DbError::Certificate(text) if text.contains(reason)),
                "{kind}: {error}"
            );
        }
        assert_eq!(accepted.load(Ordering::SeqCst), 0, "{kind}");

        let error = fails(refused("localhost", Some(&ours.file))).await?;
        assert!(!matches!(error, DbError::Certificate(_)), "{kind}: {error}");
        assert_eq!(accepted.load(Ordering::SeqCst), 1, "{kind}");

        // `require` encrypts and accepts any certificate.
        fails(config(kind, "127.0.0.1", port, SslMode::Require, None, None)).await?;
        assert_eq!(accepted.load(Ordering::SeqCst), 2, "{kind}");
    }
    Ok(())
}

/// The driver talks to a local port, but the certificate names the real host.
#[tokio::test]
async fn verify_full_checks_the_real_host_through_a_tunnel() -> Result<()> {
    let ours = authority()?;
    let host_key = server::key(21);
    let pinned = Some(server::fingerprint(&host_key));
    let ssh_port = server::ssh_server(host_key, server::key(22).public_key().clone()).await;
    let ssh = || {
        let auth = SshAuth::Password(server::PASSWORD.into());
        Some(server::ssh(ssh_port, auth, pinned.clone()))
    };
    for kind in ENGINES {
        let (port, accepted) = serve(kind, ours.tls.clone()).await?;
        let ca = Some(ours.file.clone());
        let error = fails(config(
            kind,
            "127.0.0.1",
            port,
            SslMode::VerifyFull,
            ca.clone(),
            ssh(),
        ))
        .await?;
        assert!(matches!(error, DbError::Certificate(_)), "{kind}: {error}");
        assert_eq!(accepted.load(Ordering::SeqCst), 0, "{kind}");
        fails(config(kind, "localhost", port, SslMode::VerifyFull, ca, ssh())).await?;
        assert_eq!(accepted.load(Ordering::SeqCst), 1, "{kind}");
    }
    Ok(())
}

#[tokio::test]
async fn a_wrong_ca_file_is_named() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let text = dir.path().join("notes.pem");
    std::fs::write(&text, "not a certificate")?;
    for (file, reason) in [
        (dir.path().join("missing.pem"), "Could not read"),
        (text, "PEM format"),
    ] {
        let name = file
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default()
            .to_owned();
        let error = fails(config(
            DriverKind::Postgres,
            "localhost",
            1,
            SslMode::VerifyFull,
            Some(file),
            None,
        ))
        .await?
        .to_string();
        assert!(error.contains(reason) && error.contains(&name), "{error}");
    }
    Ok(())
}
