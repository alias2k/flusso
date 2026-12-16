use super::*;

mod live;

#[test]
fn a_unix_socket_url_is_refused_by_name() {
    let config = Config::from_str("host=/var/run/postgresql dbname=app user=app").unwrap();

    let refused = tcp_address(&config);

    assert!(matches!(refused, Err(ConnectError::NotTcp)), "{refused:?}");
}

#[test]
fn a_url_without_a_port_connects_to_the_default_one() {
    let config = Config::from_str("postgres://app@db.internal/app").unwrap();

    assert_eq!(
        tcp_address(&config).unwrap(),
        ("db.internal".to_owned(), 5432)
    );
}

#[test]
fn an_ipv6_host_is_read_without_its_brackets() {
    let config = Config::from_str("postgres://app@[::1]:6543/app").unwrap();

    assert_eq!(tcp_address(&config).unwrap(), ("::1".to_owned(), 6543));
}

#[tokio::test]
async fn a_url_requiring_tls_is_refused_before_connecting() {
    let refused = connect("postgres://app@127.0.0.1:1/app?sslmode=require").await;

    assert!(
        matches!(refused, Err(ConnectError::TlsRequired)),
        "{:?}",
        refused.err()
    );
}

/// A server on a local port that answers every startup with a `FATAL` of
/// `code`, then closes the connection.
async fn refusing_server(code: &'static str) -> String {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let mut startup = [0_u8; 512];
            let _ = socket.read(&mut startup).await;
            let mut fields = Vec::new();
            for (tag, value) in [
                (b'S', "FATAL"),
                (b'V', "FATAL"),
                (b'C', code),
                (b'M', "refused by the test"),
            ] {
                fields.push(tag);
                fields.extend_from_slice(value.as_bytes());
                fields.push(0);
            }
            fields.push(0);
            let mut message = vec![b'E'];
            message.extend_from_slice(&(u32::try_from(fields.len()).unwrap() + 4).to_be_bytes());
            message.extend_from_slice(&fields);
            let _ = socket.write_all(&message).await;
        }
    });
    format!("postgres://u@127.0.0.1:{port}/d")
}

fn refused() -> ConnectError {
    ConnectError::Socket {
        host: "127.0.0.1".to_owned(),
        port: 1,
        source: io::Error::from(io::ErrorKind::ConnectionRefused),
    }
}

#[tokio::test]
async fn only_a_refusal_or_a_starting_server_is_retried() {
    let mut verdicts = Vec::new();
    for code in ["53300", "57P03", "28P01", "28000", "3D000"] {
        let error = connect(&refusing_server(code).await).await.unwrap_err();
        assert!(
            matches!(error, ConnectError::Startup(_)),
            "{code}: {error:?}"
        );
        verdicts.push((code, transient(&error)));
    }
    let socket = connect("postgres://u@127.0.0.1:1/d").await.unwrap_err();
    let tls = connect("postgres://u@127.0.0.1:1/d?sslmode=require")
        .await
        .unwrap_err();
    let unix = connect("host=/var/run/postgresql dbname=d user=u")
        .await
        .unwrap_err();
    let url = connect("postgres://u@127.0.0.1:notaport/d")
        .await
        .unwrap_err();

    assert_eq!(
        verdicts,
        [
            ("53300", true),
            ("57P03", true),
            ("28P01", false),
            ("28000", false),
            ("3D000", false)
        ]
    );
    assert!(transient(&socket), "{socket:?}");
    for error in [tls, unix, url] {
        assert!(!transient(&error), "{error:?}");
    }
}

#[test]
fn each_rust_type_binds_as_sqlx_declared_it() {
    let declared = [
        (<bool as Bind>::TYPE, Type::BOOL),
        (<i16 as Bind>::TYPE, Type::INT2),
        (<i32 as Bind>::TYPE, Type::INT4),
        (<i64 as Bind>::TYPE, Type::INT8),
        (<f32 as Bind>::TYPE, Type::FLOAT4),
        (<f64 as Bind>::TYPE, Type::FLOAT8),
        (<&str as Bind>::TYPE, Type::TEXT),
        (<String as Bind>::TYPE, Type::TEXT),
        (<&String as Bind>::TYPE, Type::TEXT),
        (<Box<str> as Bind>::TYPE, Type::TEXT),
        (<Vec<u8> as Bind>::TYPE, Type::BYTEA),
        (<&[u8] as Bind>::TYPE, Type::BYTEA),
        (<Option<i32> as Bind>::TYPE, Type::INT4),
        (<Option<String> as Bind>::TYPE, Type::TEXT),
        (<&i64 as Bind>::TYPE, Type::INT8),
    ];

    for (bound, sqlx) in declared {
        assert_eq!(bound, sqlx);
    }
}

#[tokio::test(start_paused = true)]
async fn the_retry_schedule_is_sqlxs() {
    let start = tokio::time::Instant::now();
    let mut attempts = Vec::new();

    let outcome = tokio::time::timeout(
        Duration::from_secs(1),
        retry_transient(
            || {
                attempts.push(start.elapsed().as_millis());
                async { Err::<(), _>(refused()) }
            },
            Duration::from_millis(200),
        ),
    )
    .await;
    let mut once = 0;
    let not_transient = retry_transient(
        || {
            once += 1;
            async { Err::<(), _>(ConnectError::NotTcp) }
        },
        Duration::from_millis(200),
    )
    .await;

    assert!(outcome.is_err(), "the outer timeout ends the retries");
    assert_eq!(attempts, [0, 10, 30, 70, 150, 310, 510, 710, 910]);
    assert!(matches!(not_transient, Err(ConnectError::NotTcp)));
    assert_eq!(once, 1);
}

#[tokio::test]
async fn a_refused_connect_is_retried_until_the_acquire_timeout() {
    let start = std::time::Instant::now();

    let refused = PoolOptions::new()
        .acquire_timeout(Duration::from_millis(500))
        .connect("postgres://u@127.0.0.1:1/d")
        .await;

    assert!(
        matches!(refused, Err(Error::TimedOut(_))),
        "{:?}",
        refused.err()
    );
    assert!(start.elapsed() >= Duration::from_millis(500));
}

#[tokio::test]
async fn a_lend_from_a_server_that_never_answers_times_out() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let silent = tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((socket, _)) = listener.accept().await {
            held.push(socket);
        }
    });
    let start = std::time::Instant::now();

    let silence = PoolOptions::new()
        .acquire_timeout(Duration::from_millis(300))
        .connect(&format!("postgres://u@127.0.0.1:{port}/d"))
        .await;

    assert!(
        matches!(silence, Err(Error::TimedOut(_))),
        "{:?}",
        silence.err()
    );
    assert!(start.elapsed() < Duration::from_millis(300) + Duration::from_secs(2));
    silent.abort();
}
