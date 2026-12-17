//! The socket to the server, opened and tuned by flusso.
//!
//! A path a middlebox dropped answers nothing and closes nothing. TCP
//! keepalive probes an idle connection after [`KEEPALIVE_IDLE`] and gives up
//! after [`KEEPALIVE_PROBES`] unanswered probes; on Linux
//! [`USER_TIMEOUT`] gives up on data sent and never acknowledged. Either way
//! the kernel closes the socket, and the query waiting on it fails with the
//! reason, about [`USER_TIMEOUT`] after the path died.

use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use socket2::{SockRef, TcpKeepalive};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;
#[cfg(unix)]
use tokio::net::UnixStream;
use tokio::time::timeout;

use super::error::SqlError;
use super::url::Target;

/// How long a connection may be idle before the first probe.
const KEEPALIVE_IDLE: Duration = Duration::from_secs(10);

/// The pause between two probes.
const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(5);

/// Probes unanswered before the kernel declares the peer gone.
const KEEPALIVE_PROBES: u32 = 3;

/// How long sent data may stay unacknowledged (Linux): idle + interval ×
/// probes, so a peer gone mid-write is found when one gone mid-wait is.
pub(crate) const USER_TIMEOUT: Duration = Duration::from_secs(25);

const _: () = assert!(
    USER_TIMEOUT.as_secs() == KEEPALIVE_IDLE.as_secs() + KEEPALIVE_INTERVAL.as_secs() * 3
        && KEEPALIVE_PROBES == 3
);

/// How long one address may take to accept a connection.
pub(super) const CONNECT_WITHIN: Duration = Duration::from_secs(10);

/// A socket to the server.
#[derive(Debug)]
pub(crate) enum Socket {
    Tcp(TcpStream),
    #[cfg(unix)]
    Unix(UnixStream),
}

/// A socket to `target`, tuned for a path that goes silent.
///
/// # Errors
///
/// `SqlError::Connect` naming the target: the name does not resolve, every
/// address refused or stayed silent for [`CONNECT_WITHIN`], or the OS refused a
/// socket option. `SqlError::Setup` for a socket directory where there are no
/// Unix sockets.
pub(crate) async fn open(target: &Target) -> Result<Socket, SqlError> {
    match target {
        Target::Tcp {
            host,
            address,
            port,
        } => {
            let failed = |source| SqlError::Connect {
                target: target.to_string(),
                source,
            };
            let addresses: Vec<SocketAddr> = match address {
                Some(address) => vec![SocketAddr::new(*address, *port)],
                None => tokio::net::lookup_host((host.trim_matches(['[', ']']), *port))
                    .await
                    .map_err(failed)?
                    .collect(),
            };
            let stream = first_to_accept(&addresses).await.map_err(failed)?;
            tune(&stream).map_err(failed)?;
            Ok(Socket::Tcp(stream))
        }
        #[cfg(unix)]
        Target::Unix { directory, port } => {
            let path = directory.join(format!(".s.PGSQL.{port}"));
            let connected = timeout(CONNECT_WITHIN, UnixStream::connect(&path))
                .await
                .unwrap_or_else(|_| Err(no_answer()));
            connected
                .map(Socket::Unix)
                .map_err(|source| SqlError::Connect {
                    target: target.to_string(),
                    source,
                })
        }
        #[cfg(not(unix))]
        Target::Unix { .. } => Err(SqlError::Setup(format!(
            "{target} is a Unix socket, which this platform has none of"
        ))),
    }
}

/// The first of `addresses`, in order, that accepts within [`CONNECT_WITHIN`].
async fn first_to_accept(addresses: &[SocketAddr]) -> io::Result<TcpStream> {
    let mut last = io::Error::new(io::ErrorKind::NotFound, "the name has no address");
    for address in addresses {
        match timeout(CONNECT_WITHIN, TcpStream::connect(address)).await {
            Ok(Ok(stream)) => return Ok(stream),
            Ok(Err(error)) => last = error,
            Err(_) => last = no_answer(),
        }
    }
    Err(last)
}

fn no_answer() -> io::Error {
    io::Error::new(
        io::ErrorKind::TimedOut,
        format!("no answer within {CONNECT_WITHIN:?}"),
    )
}

/// No delay, keepalive and, on Linux, the user timeout.
fn tune(stream: &TcpStream) -> io::Result<()> {
    stream.set_nodelay(true)?;
    let socket = SockRef::from(stream);
    let keepalive = TcpKeepalive::new().with_time(KEEPALIVE_IDLE);
    #[cfg(any(
        target_os = "linux",
        target_os = "android",
        target_os = "macos",
        target_os = "windows"
    ))]
    let keepalive = keepalive
        .with_interval(KEEPALIVE_INTERVAL)
        .with_retries(KEEPALIVE_PROBES);
    socket.set_tcp_keepalive(&keepalive)?;
    #[cfg(any(target_os = "linux", target_os = "android"))]
    socket.set_tcp_user_timeout(Some(USER_TIMEOUT))?;
    Ok(())
}

impl AsyncRead for Socket {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Tcp(stream) => Pin::new(stream).poll_read(cx, buf),
            #[cfg(unix)]
            Self::Unix(stream) => Pin::new(stream).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for Socket {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            Self::Tcp(stream) => Pin::new(stream).poll_write(cx, buf),
            #[cfg(unix)]
            Self::Unix(stream) => Pin::new(stream).poll_write(cx, buf),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Tcp(stream) => Pin::new(stream).poll_flush(cx),
            #[cfg(unix)]
            Self::Unix(stream) => Pin::new(stream).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Tcp(stream) => Pin::new(stream).poll_shutdown(cx),
            #[cfg(unix)]
            Self::Unix(stream) => Pin::new(stream).poll_shutdown(cx),
        }
    }
}

#[cfg(test)]
mod tests;
