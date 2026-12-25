//! SSH tunnels against an in-process russh server, so no SSH daemon is needed.
//!
//! The server forwards `direct-tcpip` channels to whatever the client asks
//! for. With `CASTORDB_PG_URL` set, a PostgreSQL driver also runs through it.

#[path = "common/ssh.rs"]
mod server;

use std::net::SocketAddr;
use std::time::Duration;

use castordb_core::driver::Tunnel;
use castordb_core::{connect, ConnectionConfig, DbError, PostgresConfig, QueryOptions, SshAuth, Value};
use russh::keys::ssh_key::LineEnding;
use server::{fingerprint, key, ssh, ssh_server, PASSWORD};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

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
