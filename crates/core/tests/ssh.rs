//! SSH tunnels against an in-process russh server, so no SSH daemon is needed.
//!
//! The server forwards `direct-tcpip` channels to whatever the client asks
//! for. With `CASTORDB_PG_URL` set, a PostgreSQL driver also runs through it.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use castordb_core::driver::Tunnel;
use castordb_core::{
    connect, ConnectionConfig, DbError, PostgresConfig, QueryOptions, SshAuth, SshConfig, Value,
};
use russh::keys::ssh_key::private::Ed25519Keypair;
use russh::keys::ssh_key::{HashAlg, LineEnding};
use russh::keys::{PrivateKey, PublicKey};
use russh::server::{self, Auth, ChannelOpenHandle, Msg, Session, VerifiedPublicKey};
use russh::{Channel, ChannelOpenFailure};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const USER: &str = "castor";
const PASSWORD: &str = "s3cret";

/// Deterministic test-only keys, so no private key file lives in the repository.
fn key(seed: u8) -> PrivateKey {
    PrivateKey::from(Ed25519Keypair::from_seed(&[seed; 32]))
}

fn fingerprint(key: &PrivateKey) -> String {
    key.public_key().fingerprint(HashAlg::Sha256).to_string()
}

#[derive(Clone)]
struct Handler {
    client_key: PublicKey,
}

impl server::Handler for Handler {
    type Error = russh::Error;

    async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, Self::Error> {
        Ok(if user == USER && password == PASSWORD {
            Auth::Accept
        } else {
            Auth::reject()
        })
    }

    async fn auth_publickey(&mut self, user: &str, key: VerifiedPublicKey<'_>) -> Result<Auth, Self::Error> {
        Ok(if user == USER && *key.public_key == self.client_key {
            Auth::Accept
        } else {
            Auth::reject()
        })
    }

    async fn channel_open_direct_tcpip(
        &mut self,
        channel: Channel<Msg>,
        host: &str,
        port: u32,
        _originator_address: &str,
        _originator_port: u32,
        reply: ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        match TcpStream::connect(format!("{host}:{port}")).await {
            Ok(mut socket) => {
                reply.accept().await;
                tokio::spawn(async move {
                    let _ = tokio::io::copy_bidirectional(&mut socket, &mut channel.into_stream()).await;
                });
            }
            Err(_) => reply.reject(ChannelOpenFailure::ConnectFailed).await,
        }
        Ok(())
    }
}

/// Starts an SSH server; returns its port.
async fn ssh_server(host_key: PrivateKey, client_key: PublicKey) -> u16 {
    let config = Arc::new(server::Config {
        keys: vec![host_key],
        auth_rejection_time: Duration::from_millis(10),
        auth_rejection_time_initial: Some(Duration::ZERO),
        ..server::Config::default()
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("address").port();
    let handler = Handler { client_key };
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            let (config, handler) = (Arc::clone(&config), handler.clone());
            tokio::spawn(async move {
                if let Ok(session) = server::run_stream(config, socket, handler).await {
                    let _ = session.await;
                }
            });
        }
    });
    port
}

/// Echoes every byte back; returns its address.
async fn echo_server() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("address");
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            tokio::spawn(async move {
                let (mut read, mut write) = socket.split();
                let _ = tokio::io::copy(&mut read, &mut write).await;
            });
        }
    });
    address
}

fn ssh(port: u16, auth: SshAuth, host_key: Option<String>) -> SshConfig {
    SshConfig {
        host: "127.0.0.1".into(),
        port,
        user: USER.into(),
        auth,
        host_key,
    }
}

async fn echo_through(tunnel: &Tunnel) -> std::io::Result<Vec<u8>> {
    let mut socket = TcpStream::connect(("127.0.0.1", tunnel.local_port())).await?;
    socket.write_all(b"ping").await?;
    let mut reply = vec![0; 4];
    socket.read_exact(&mut reply).await?;
    Ok(reply)
}

#[tokio::test]
async fn password_login_asks_to_trust_the_host_key_then_forwards() {
    let host_key = key(1);
    let pinned = fingerprint(&host_key);
    let port = ssh_server(host_key, key(2).public_key().clone()).await;
    let echo = echo_server().await;
    let password = || SshAuth::Password(PASSWORD.into());

    let Err(DbError::UnknownHostKey { host, fingerprint }) =
        Tunnel::open(&ssh(port, password(), None), "127.0.0.1", echo.port()).await
    else {
        panic!("an unknown host key must be refused");
    };
    assert_eq!(
        (host, fingerprint.as_str()),
        (format!("127.0.0.1:{port}"), pinned.as_str())
    );

    let tunnel = Tunnel::open(&ssh(port, password(), Some(pinned)), "127.0.0.1", echo.port())
        .await
        .expect("trusted host");
    // Several connections share one SSH session, like a pool does.
    let (a, b) = tokio::join!(echo_through(&tunnel), echo_through(&tunnel));
    assert_eq!(
        (a.expect("first"), b.expect("second")),
        (b"ping".to_vec(), b"ping".to_vec())
    );

    let local = tunnel.local_port();
    tunnel.close().await;
    drop(tunnel);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        TcpStream::connect(("127.0.0.1", local)).await.is_err(),
        "the local port stays open"
    );
}

#[tokio::test]
async fn private_key_login_works_and_bad_secrets_are_reported() {
    let (host_key, client_key) = (key(3), key(4));
    let pinned = Some(fingerprint(&host_key));
    let port = ssh_server(host_key, client_key.public_key().clone()).await;
    let echo = echo_server().await;
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("id_ed25519");
    std::fs::write(
        &path,
        client_key.to_openssh(LineEnding::LF).expect("encode").as_bytes(),
    )
    .expect("write");

    let auth = SshAuth::PrivateKey {
        path: path.clone(),
        passphrase: None,
    };
    let tunnel = Tunnel::open(&ssh(port, auth, pinned.clone()), "127.0.0.1", echo.port())
        .await
        .expect("key login");
    assert_eq!(echo_through(&tunnel).await.expect("echo"), b"ping");

    let wrong_key = dir.path().join("other");
    std::fs::write(
        &wrong_key,
        key(5).to_openssh(LineEnding::LF).expect("encode").as_bytes(),
    )
    .expect("write");
    let cases = [
        (SshAuth::Password("nope".into()), "rejected the password"),
        (
            SshAuth::PrivateKey {
                path: wrong_key,
                passphrase: None,
            },
            "rejected the private key",
        ),
        (
            SshAuth::PrivateKey {
                path: dir.path().join("missing"),
                passphrase: None,
            },
            "could not read the private key",
        ),
    ];
    for (auth, expected) in cases {
        let Err(error) = Tunnel::open(&ssh(port, auth, pinned.clone()), "127.0.0.1", echo.port()).await
        else {
            panic!("{expected}: login must fail");
        };
        assert!(error.to_string().contains(expected), "{error}");
        assert!(!error.to_string().contains("nope"), "{error}");
    }
}

#[tokio::test]
async fn changed_host_keys_and_unreachable_targets_fail_clearly() {
    let port = ssh_server(key(6), key(7).public_key().clone()).await;
    let password = || SshAuth::Password(PASSWORD.into());

    let impostor = Some(fingerprint(&key(8)));
    let Err(error) = Tunnel::open(&ssh(port, password(), impostor), "127.0.0.1", 1).await else {
        panic!("a different host key must be refused");
    };
    assert!(error.to_string().contains("does not match"), "{error}");

    // Nothing listens on port 1: the SSH server cannot reach the database.
    let pinned = Some(fingerprint(&key(6)));
    let Err(error) = Tunnel::open(&ssh(port, password(), pinned), "127.0.0.1", 1).await else {
        panic!("an unreachable target must fail");
    };
    assert!(
        error.to_string().contains("could not reach 127.0.0.1:1"),
        "{error}"
    );
}

/// PostgreSQL through the tunnel; skipped unless `CASTORDB_PG_URL` is set.
#[tokio::test]
async fn postgres_runs_through_the_tunnel() -> Result<(), DbError> {
    let Some(url) = std::env::var("CASTORDB_PG_URL")
        .ok()
        .filter(|url| !url.is_empty())
    else {
        return Ok(());
    };
    let host_key = key(9);
    let pinned = Some(fingerprint(&host_key));
    let port = ssh_server(host_key, key(10).public_key().clone()).await;
    let config = PostgresConfig {
        ssh: Some(ssh(port, SshAuth::Password(PASSWORD.into()), pinned)),
        ..PostgresConfig::from_url(&url)?
    };
    let label = config.label();
    let driver = connect(&ConnectionConfig::Postgres(config)).await?;
    assert_eq!(driver.label(), format!("{label} via 127.0.0.1"));
    let mut cursor = driver.execute("SELECT 41 + 1".into(), QueryOptions::new(10));
    let page = cursor.next_page().await?.expect("one page");
    assert_eq!(page.rows[0][0], Value::Int(42));
    driver.close().await;
    Ok(())
}
