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
