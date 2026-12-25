//! A private loopback hop between Oracle's driver and the server.
//!
//! `oracledb` keeps its socket to itself: a running call cannot be interrupted
//! and TLS always checks the certificate against its own list. The relay owns
//! the connection to the server instead, so it can send the protocol's
//! interrupt packet, which stops the statement, and use the app's TLS settings.

use std::io::{self, ErrorKind};
use std::net::Ipv4Addr;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{oneshot, Notify};
use tokio::task::AbortHandle;
use tokio_rustls::client::TlsStream;
use tokio_rustls::rustls::pki_types::ServerName;
use tokio_rustls::TlsConnector;

use crate::error::DbError;

const TLS_TIMEOUT: Duration = Duration::from_secs(5);

// TNS packets start with their length, a type at byte 4 and flags at byte 5.
const HEADER: usize = 8;
const ACCEPT: u8 = 2;
const REDIRECT: u8 = 5;
const RESEND: u8 = 11;
/// On a RESEND: start TLS again, now with the process that serves the session.
const TLS_AGAIN: u8 = 0x08;
const INTERRUPT: [u8; 11] = [0, 0, 0, 11, 12, 0, 0, 0, 1, 0, 3];

#[derive(Clone)]
pub(super) struct Tls {
    pub connector: TlsConnector,
    pub name: ServerName<'static>,
}

impl Tls {
    pub async fn start(&self, socket: TcpStream) -> io::Result<TlsStream<TcpStream>> {
        tokio::time::timeout(TLS_TIMEOUT, self.connector.connect(self.name.clone(), socket))
            .await
            .unwrap_or_else(|_| {
                Err(io::Error::new(
                    ErrorKind::TimedOut,
                    "no answer to the TLS greeting",
                ))
            })
    }
}

/// Stops the running call, and as a last resort the connection.
#[derive(Clone)]
pub(super) struct Interrupt {
    notify: Arc<Notify>,
    task: AbortHandle,
}

impl Interrupt {
    pub fn send(&self) {
        self.notify.notify_one();
    }

    pub fn disconnect(&self) {
        self.task.abort();
    }
}

/// Serves one connection. Dropping it disconnects both sides.
pub(super) struct Relay {
    pub port: u16,
    interrupt: Interrupt,
    failure: oneshot::Receiver<io::Error>,
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.interrupt.disconnect();
    }
}

impl Relay {
    pub async fn open(host: &str, port: u16, tls: Option<&Tls>) -> Result<Self, DbError> {
        let socket = TcpStream::connect((host, port)).await?;
        socket.set_nodelay(true)?;
        let server = match tls {
            None => Server::Plain(socket),
            Some(tls) => Server::Tls(Box::new(tls.start(socket).await.map_err(tls_error)?), tls.clone()),
        };
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let port = listener.local_addr()?.port();
        let notify = Arc::new(Notify::new());
        let (reason, failure) = oneshot::channel();
        let interrupt = Arc::clone(&notify);
        let task = tokio::spawn(async move {
            if let Err(error) = serve(listener, server, &interrupt).await {
                let _ = reason.send(error);
            }
        });
        Ok(Self {
            port,
            interrupt: Interrupt {
                notify,
                task: task.abort_handle(),
            },
            failure,
        })
    }

    pub fn interrupt(&self) -> Interrupt {
        self.interrupt.clone()
    }

    /// Why the relay stopped, when that explains a lost connection.
    pub async fn failure(&mut self) -> Option<DbError> {
        let reason = tokio::time::timeout(Duration::from_secs(1), &mut self.failure).await;
        Some(DbError::Oracle(reason.ok()?.ok()?.to_string()))
    }
}

pub(super) fn tls_error(error: io::Error) -> DbError {
    DbError::Oracle(format!(
        "TLS failed: {error}. Oracle servers use a separate port for TLS, often 2484 or 1522."
    ))
}

enum Server {
    Plain(TcpStream),
    Tls(Box<TlsStream<TcpStream>>, Tls),
}

async fn serve(listener: TcpListener, server: Server, interrupt: &Notify) -> io::Result<()> {
    let (client, _) = listener.accept().await?;
    drop(listener);
    client.set_nodelay(true)?;
    let mut client = BufReader::with_capacity(64 * 1024, client);
    match server {
        Server::Plain(socket) => pump(&mut client, &mut buffered(socket), interrupt, false)
            .await
            .map(drop),
        Server::Tls(mut stream, tls) => loop {
            let mut server = buffered(stream);
            let Some(resend) = pump(&mut client, &mut server, interrupt, true).await? else {
                return Ok(());
            };
            let (socket, _) = server.into_inner().into_inner();
            stream = Box::new(tls.start(socket).await?);
            client.write_all(&resend).await?;
        },
    }
}

fn buffered<S: AsyncRead>(stream: S) -> BufReader<S> {
    BufReader::with_capacity(64 * 1024, stream)
}

/// Copies both ways until a side closes. Returns the RESEND packet to forward
/// when the server asks to start TLS again.
async fn pump<S: AsyncRead + AsyncWrite + Unpin>(
    client: &mut BufReader<TcpStream>,
    server: &mut BufReader<S>,
    interrupt: &Notify,
    tls: bool,
) -> io::Result<Option<Vec<u8>>> {
    let mut accepted = false;
    loop {
        tokio::select! {
            data = client.fill_buf() => {
                if data?.is_empty() {
                    return Ok(None);
                }
                // Whole packets, so an interrupt never lands inside one.
                let packet = packet(client, accepted).await?;
                server.write_all(&packet).await?;
                server.flush().await?;
            }
            data = server.fill_buf() => {
                let data = data?;
                if data.is_empty() {
                    return Ok(None);
                }
                if accepted {
                    let read = data.len();
                    client.write_all(data).await?;
                    server.consume(read);
                    continue;
                }
                let mut packet = packet(server, false).await?;
                match packet[4] {
                    ACCEPT => accepted = true,
                    RESEND if tls && packet[5] & TLS_AGAIN != 0 => {
                        packet[5] &= !TLS_AGAIN;
                        return Ok(Some(packet));
                    }
                    // shortcut: after a redirect (Oracle RAC) the driver connects straight to
                    // the new address, without this relay: cancelling only stops waiting. Rewrite
                    // the address here if RAC users need more. Never leave TLS that way.
                    REDIRECT if tls => {
                        return Err(io::Error::other(
                            "This server redirects to another address, which CastorDB does not follow over TLS. Connect to that address directly",
                        ));
                    }
                    _ => {}
                }
                client.write_all(&packet).await?;
            }
            () = interrupt.notified() => {
                if accepted {
                    server.write_all(&INTERRUPT).await?;
                    server.flush().await?;
                }
            }
        }
    }
}

/// Reads one packet. Lengths grow from two to four bytes once connected.
async fn packet<S: AsyncRead + Unpin>(stream: &mut BufReader<S>, accepted: bool) -> io::Result<Vec<u8>> {
    let mut packet = vec![0; HEADER];
    stream.read_exact(&mut packet).await?;
    let length = if accepted {
        u32::from_be_bytes([packet[0], packet[1], packet[2], packet[3]]) as usize
    } else {
        usize::from(u16::from_be_bytes([packet[0], packet[1]]))
    };
    if length < HEADER {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            "This port does not speak Oracle's protocol",
        ));
    }
    packet.resize(length, 0);
    stream.read_exact(&mut packet[HEADER..]).await?;
    Ok(packet)
}
