#![allow(clippy::unwrap_used, clippy::indexing_slicing)]

use std::sync::Arc;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::*;
use crate::sql::connection::Connection;
use crate::sql::session::Session;
use crate::sql::url::ConnectSpec;

/// The code an `SSLRequest` carries where a `StartupMessage` carries its
/// protocol version.
const SSL_REQUEST: u32 = 80_877_103;

async fn listener() -> (TcpListener, u16) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    (listener, port)
}

fn spec(port: u16, sslmode: &str) -> Arc<ConnectSpec> {
    Arc::new(
        ConnectSpec::parse(&format!(
            "postgres://u@127.0.0.1:{port}/d?sslmode={sslmode}"
        ))
        .unwrap(),
    )
}

/// The code of the first message a client sends: the protocol version of a
/// `StartupMessage`, or [`SSL_REQUEST`].
async fn first_code(sslmode: &str) -> u32 {
    let (listener, port) = listener().await;
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut head = [0; 8];
        socket.read_exact(&mut head).await.unwrap();
        u32::from_be_bytes([head[4], head[5], head[6], head[7]])
    });
    let _refused = Connection::open(&spec(port, sslmode), Session::Bare).await;
    server.await.unwrap()
}

#[tokio::test]
async fn a_tcp_socket_is_tuned_for_silent_peers() {
    let (listener, port) = listener().await;
    let target = Target::Tcp {
        host: "127.0.0.1".to_owned(),
        address: None,
        port,
    };
    let Socket::Tcp(stream) = open(&target).await.unwrap() else {
        panic!("a TCP target opens a TCP socket");
    };
    drop(listener);
    assert!(stream.nodelay().unwrap());
    let socket = SockRef::from(&stream);
    assert!(socket.keepalive().unwrap());
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        assert_eq!(socket.tcp_keepalive_time().unwrap(), KEEPALIVE_IDLE);
        assert_eq!(socket.tcp_keepalive_interval().unwrap(), KEEPALIVE_INTERVAL);
        assert_eq!(socket.tcp_keepalive_retries().unwrap(), KEEPALIVE_PROBES);
        assert_eq!(socket.tcp_user_timeout().unwrap(), Some(USER_TIMEOUT));
    }
}

#[tokio::test]
async fn allow_and_disable_send_no_ssl_request() {
    for sslmode in ["disable", "allow"] {
        assert_eq!(first_code(sslmode).await, 196_608, "{sslmode}");
    }
}

#[tokio::test]
async fn prefer_sends_one() {
    assert_eq!(first_code("prefer").await, SSL_REQUEST);
}

#[tokio::test]
async fn every_address_is_tried_in_turn() {
    let (closed, closed_port) = listener().await;
    drop(closed);
    let (open, open_port) = listener().await;
    let addresses = [
        SocketAddr::from(([127, 0, 0, 1], closed_port)),
        SocketAddr::from(([127, 0, 0, 1], open_port)),
    ];
    let stream = first_to_accept(&addresses).await.unwrap();
    assert_eq!(stream.peer_addr().unwrap().port(), open_port);
    drop(open);
}

/// A server that lets any startup in, then records every byte until the client
/// goes.
async fn accepting_server() -> (u16, tokio::task::JoinHandle<Vec<u8>>) {
    let (listener, port) = listener().await;
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut length = [0; 4];
        socket.read_exact(&mut length).await.unwrap();
        let mut startup = vec![0; usize::try_from(u32::from_be_bytes(length)).unwrap() - 4];
        socket.read_exact(&mut startup).await.unwrap();
        let mut answer = Vec::new();
        answer.extend_from_slice(&[b'R', 0, 0, 0, 8, 0, 0, 0, 0]);
        answer.extend_from_slice(&[b'K', 0, 0, 0, 12, 0, 0, 0, 42, 0, 0, 0, 7]);
        answer.extend_from_slice(&[b'Z', 0, 0, 0, 5, b'I']);
        socket.write_all(&answer).await.unwrap();
        let mut after = Vec::new();
        let _eof = socket.read_to_end(&mut after).await;
        after
    });
    (port, server)
}

#[tokio::test]
async fn a_graceful_close_sends_terminate() {
    let (port, server) = accepting_server().await;
    let connection = Connection::open(&spec(port, "disable"), Session::Bare)
        .await
        .unwrap();
    drop(connection);
    let after = tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(after, [b'X', 0, 0, 0, 4]);
}

#[tokio::test]
async fn a_cut_sends_nothing() {
    let (port, server) = accepting_server().await;
    let mut connection = Connection::open(&spec(port, "disable"), Session::Bare)
        .await
        .unwrap();
    connection.cut();
    drop(connection);
    let after = tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .unwrap()
        .unwrap();
    assert!(after.is_empty(), "{after:?}");
}
