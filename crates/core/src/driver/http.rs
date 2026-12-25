//! HTTP connections for the engines that speak it, with the app's TLS settings.

use std::path::Path;

use http_body_util::Full;
use hyper::body::Bytes;
use hyper::client::conn::http1::{self, SendRequest};
use hyper_util::rt::TokioIo;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio::task::JoinSet;
use tokio_rustls::rustls::{self, pki_types::ServerName};
use tokio_rustls::TlsConnector;

use super::tls;
use crate::config::SslMode;
use crate::error::DbError;

trait Socket: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> Socket for T {}

/// Where a server listens and how to reach it.
#[derive(Clone)]
pub(super) struct Endpoint {
    host: String,
    port: u16,
    /// The local port of the SSH tunnel to the server.
    tunnel: Option<u16>,
    tls: Option<TlsConnector>,
    /// What to try when the port has no TLS.
    hint: &'static str,
}

/// An open connection. Dropping it closes the socket.
pub(super) struct Connection {
    pub sender: SendRequest<Full<Bytes>>,
    pub task: JoinSet<()>,
}

impl Endpoint {
    pub async fn open(
        (host, port): (&str, u16),
        (ssl_mode, ca_file): (SslMode, Option<&Path>),
        tunnel: Option<u16>,
        hint: &'static str,
    ) -> Result<Self, DbError> {
        let mut endpoint = Self {
            host: host.to_owned(),
            port,
            tunnel,
            tls: match ssl_mode {
                SslMode::Disable => None,
                mode => Some(tls::connector(mode, ca_file).await?),
            },
            hint,
        };
        // HTTP and HTTPS use different ports: find out once which one this is.
        if ssl_mode == SslMode::Prefer && matches!(endpoint.dial().await, Err(DialError::NotTls)) {
            endpoint.tls = None;
        }
        Ok(endpoint)
    }

    /// For the `Host` header.
    pub fn authority(&self) -> String {
        match self.host.contains(':') {
            true => format!("[{}]:{}", self.host, self.port),
            false => format!("{}:{}", self.host, self.port),
        }
    }

    pub async fn connect(&self) -> Result<Connection, DbError> {
        let socket = self.dial().await.map_err(|error| match error {
            DialError::NotTls => {
                DbError::InvalidConfig(format!("The server does not use TLS on this port. {}", self.hint))
            }
            DialError::Io(error) => DbError::Io(error),
        })?;
        let (sender, connection) = http1::handshake(TokioIo::new(socket))
            .await
            .map_err(std::io::Error::other)?;
        let mut task = JoinSet::new();
        task.spawn(async move {
            let _ = connection.await;
        });
        Ok(Connection { sender, task })
    }

    async fn dial(&self) -> Result<Box<dyn Socket>, DialError> {
        let address = self
            .tunnel
            .map_or((self.host.as_str(), self.port), |port| ("127.0.0.1", port));
        let socket = TcpStream::connect(address).await?;
        socket.set_nodelay(true)?;
        let Some(tls) = &self.tls else {
            return Ok(Box::new(socket));
        };
        let name = ServerName::try_from(self.host.clone()).map_err(std::io::Error::other)?;
        match tls.connect(name, socket).await {
            Ok(socket) => Ok(Box::new(socket)),
            Err(error) => {
                let cause = error.get_ref().and_then(|e| e.downcast_ref::<rustls::Error>());
                // A plain HTTP server answers the TLS greeting with text.
                if matches!(cause, Some(rustls::Error::InvalidMessage(_))) {
                    return Err(DialError::NotTls);
                }
                Err(error.into())
            }
        }
    }
}

enum DialError {
    NotTls,
    Io(std::io::Error),
}

impl From<std::io::Error> for DialError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}
