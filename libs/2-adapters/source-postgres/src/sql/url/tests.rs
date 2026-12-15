#![allow(clippy::unwrap_used, clippy::indexing_slicing)]

use std::collections::HashMap;
use std::path::PathBuf;
use std::str::FromStr;

use sqlx::postgres::{PgConnectOptions, PgSslMode};
use tokio_postgres::config::SslMode;

use super::*;
use crate::sql::tests::Scratch;
use crate::{SslMode as ConfigSslMode, Tls};

fn spec(url: &str) -> ConnectSpec {
    ConnectSpec::parse_probing(url, &[]).unwrap()
}

fn tcp(host: &str, port: u16) -> Target {
    Target::Tcp {
        host: host.to_owned(),
        address: None,
        port,
    }
}

#[test]
fn every_key_sqlx_read_is_read_the_same_way() {
    let read = spec(
        "postgres://al%40ice:p%2Fss@db.example:6543/shop?application_name=flusso\
         &options=-c%20search_path%3Dapp&options[statement_timeout]=5s%20x\
         &statement-cache-capacity=7",
    );
    assert_eq!(read.target(), &tcp("db.example", 6543));
    let config = read.config();
    assert_eq!(config.get_user(), Some("al@ice"));
    assert_eq!(config.get_password(), Some(&b"p/ss"[..]));
    assert_eq!(config.get_dbname(), Some("shop"));
    assert_eq!(config.get_application_name(), Some("flusso"));
    assert_eq!(
        config.get_options(),
        Some("-c search_path=app -c statement_timeout=5s\\ x")
    );
    assert_eq!(read.statement_capacity(), 7);
    assert_eq!(config.get_ssl_mode(), SslMode::Prefer);

    let keys =
        spec("postgres://ignored/?host=db&port=7000&dbname=d&user=u&password=pw&hostaddr=10.0.0.9");
    assert_eq!(
        keys.target(),
        &Target::Tcp {
            host: "db".to_owned(),
            address: Some("10.0.0.9".parse().unwrap()),
            port: 7000,
        }
    );
    let config = keys.config();
    assert_eq!(config.get_user(), Some("u"));
    assert_eq!(config.get_password(), Some(&b"pw"[..]));
    assert_eq!(config.get_dbname(), Some("d"));

    assert_eq!(
        spec("postgres://[::1]:5433/d").target(),
        &tcp("[::1]", 5433)
    );
    assert_eq!(
        spec("postgres://[::1]:5433/d").target().server_name(),
        "::1"
    );
    assert_eq!(
        spec("postgres://%2Fvar%2Frun%2Fpostgresql/d").target(),
        &Target::Unix {
            directory: PathBuf::from("/var/run/postgresql"),
            port: 5432,
        }
    );
}

#[test]
fn the_last_of_repeated_or_aliased_keys_wins() {
    let read = spec("postgres://h/d?sslmode=disable&ssl-mode=require&sslrootcert=/a&ssl-ca=/b");
    assert_eq!(read.tls().mode, SqlSslMode::Require);
    assert_eq!(read.tls().root_cert, Some(PathBuf::from("/b")));
    let read = spec("postgres://h/d?sslcert=/c&ssl-cert=/d&ssl-key=/e&sslkey=/f");
    assert_eq!(read.tls().client_cert, Some(PathBuf::from("/d")));
    assert_eq!(read.tls().client_key, Some(PathBuf::from("/f")));
}

#[test]
fn sslmode_is_read_case_insensitively_and_an_unknown_one_is_named() {
    assert_eq!(
        spec("postgres://h/d?sslmode=VERIFY-FULL").tls().mode,
        SqlSslMode::VerifyFull
    );
    let error = ConnectSpec::parse_probing("postgres://h/d?sslmode=sometimes", &[]).unwrap_err();
    assert!(error.to_string().contains("\"sometimes\""), "{error}");
}

#[test]
fn a_key_flusso_does_not_read_is_ignored_and_cannot_turn_keepalive_off() {
    let plain = spec("postgres://u@h/d");
    let tuned =
        spec("postgres://u@h/d?keepalives=0&tcp_user_timeout=1&target_session_attrs=read-write");
    assert_eq!(format!("{plain:?}"), format!("{tuned:?}"));
}

#[test]
fn the_config_keys_sql_connection_url_writes_are_read_back() {
    let tls = Tls {
        mode: Some(ConfigSslMode::VerifyFull),
        root_cert: Some(PathBuf::from("/etc/ca.crt")),
        client_cert: Some(PathBuf::from("/etc/client.crt")),
        client_key: Some(PathBuf::from("/etc/client.key")),
        sni_hostname: None,
    };
    let url = crate::tls::sql_connection_url("postgres://u@db/d?sslmode=disable", &tls).unwrap();
    assert_eq!(
        spec(&url).tls(),
        &TlsSettings {
            mode: SqlSslMode::VerifyFull,
            root_cert: Some(PathBuf::from("/etc/ca.crt")),
            client_cert: Some(PathBuf::from("/etc/client.crt")),
            client_key: Some(PathBuf::from("/etc/client.key")),
        }
    );
}

#[test]
fn a_socket_directory_wins_over_any_tcp_host_and_hostaddr() {
    let unix = |directory: &str| Target::Unix {
        directory: PathBuf::from(directory),
        port: 5432,
    };
    assert_eq!(spec("postgres://%2Ftmp/d?host=db").target(), &unix("/tmp"));
    assert_eq!(
        spec("postgres:///d?host=/tmp&host=db").target(),
        &unix("/tmp")
    );
    assert_eq!(
        spec("postgres:///d?host=/tmp&hostaddr=10.0.0.1").target(),
        &unix("/tmp")
    );
}

#[test]
fn a_tcp_host_is_kept_raw() {
    assert_eq!(
        spec("postgres://Db.Example/d").target(),
        &tcp("Db.Example", 5432)
    );
    assert_eq!(
        spec("postgres:///d?host=Db%20X").target(),
        &tcp("Db X", 5432)
    );
}

#[test]
fn a_malformed_options_key_is_skipped() {
    assert_eq!(
        spec("postgres://h/d?options[a=b").config().get_options(),
        None
    );
}

#[test]
fn a_plus_in_a_query_value_is_a_space() {
    assert_eq!(
        spec("postgres://h/d?application_name=a+b")
            .config()
            .get_application_name(),
        Some("a b")
    );
}

/// Set in the child process the differential runs in.
const DIFFERENTIAL_CHILD: &str = "FLUSSO_URL_DIFFERENTIAL_CHILD";

// sqlx fills every key a URL leaves out from the PG* variables, and a missing
// password from a password file, so the comparison runs in a child process
// with an empty environment and a home holding no password file.
#[test]
fn every_url_sqlx_parses_parses_the_same() {
    if std::env::var_os(DIFFERENTIAL_CHILD).is_some() {
        compare_with_sqlx();
        return;
    }
    let home = Scratch::new();

    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "sql::url::tests::every_url_sqlx_parses_parses_the_same",
            "--exact",
            "--test-threads=1",
        ])
        .env_clear()
        .env(DIFFERENTIAL_CHILD, "1")
        .env("HOME", home.path())
        .output()
        .unwrap();

    let stdout = String::from_utf8_lossy(&child.stdout);
    assert!(
        child.status.success() && stdout.contains("1 passed"),
        "{stdout}\n{}",
        String::from_utf8_lossy(&child.stderr)
    );
}

fn compare_with_sqlx() {
    let corpus = [
        "postgres://u:p@db.example:6543/shop",
        "postgres://u:p%2Fss@db/d?statement-cache-capacity=7",
        "postgres://u@db/d?password=pw&hostaddr=10.0.0.9",
        "postgres://u@db/d?sslmode=require&application_name=app",
        "postgres://u@db/d?sslmode=verify-full&sslrootcert=/a/ca.crt&sslcert=/a/c.crt&sslkey=/a/c.key",
        "postgres://u@db/d?ssl-ca=/b/ca.crt&ssl-cert=/b/c.crt&ssl-key=/b/c.key",
        "postgres://u@db/d?ssl-root-cert=/c/ca.crt",
        "postgres://u@db/d?options=-c%20a%3Db&options[c]=d%20e",
        "postgres://u@%2Fvar%2Frun%2Fpostgresql/d",
        "postgres://u@db/d?host=/tmp&port=6000",
        "postgres://u@[::1]:5433/d?sslmode=verify-ca",
        "postgres://u@db/d?dbname=other&user=v",
        "postgresql://u@h/d?SSLMODE=disable",
        "postgres://u@db/d?ssl-mode=VERIFY-FULL",
    ];
    for url in corpus {
        let ours = spec(url);
        let theirs = PgConnectOptions::from_str(url).unwrap();
        // `PgConnectOptions` has no getter for the password, `hostaddr`, the
        // TLS files or the statement capacity; its `Debug` prints each field.
        let their_fields = format!("{theirs:?}");
        let has = |field: String| {
            assert!(
                their_fields.contains(&field),
                "{url}: sqlx has no `{field}` in {their_fields}"
            );
        };
        match ours.target() {
            Target::Tcp {
                host,
                address,
                port,
            } => {
                assert_eq!(theirs.get_socket(), None, "{url}");
                assert_eq!(theirs.get_host(), host, "{url}");
                assert_eq!(theirs.get_port(), *port, "{url}");
                has(format!("hostaddr: {address:?}"));
            }
            Target::Unix { directory, port } => {
                assert_eq!(theirs.get_socket(), Some(directory), "{url}");
                assert_eq!(theirs.get_port(), *port, "{url}");
            }
        }
        let config = ours.config();
        assert_eq!(config.get_user(), Some(theirs.get_username()), "{url}");
        let password = config
            .get_password()
            .map(|bytes| String::from_utf8(bytes.to_vec()).unwrap());
        has(format!("password: {password:?}"));
        assert_eq!(config.get_dbname(), theirs.get_database(), "{url}");
        assert_eq!(
            config.get_application_name(),
            theirs.get_application_name(),
            "{url}"
        );
        assert_eq!(config.get_options(), theirs.get_options(), "{url}");
        let mode = match theirs.get_ssl_mode() {
            PgSslMode::Disable => SqlSslMode::Disable,
            PgSslMode::Allow => SqlSslMode::Allow,
            PgSslMode::Prefer => SqlSslMode::Prefer,
            PgSslMode::Require => SqlSslMode::Require,
            PgSslMode::VerifyCa => SqlSslMode::VerifyCa,
            PgSslMode::VerifyFull => SqlSslMode::VerifyFull,
        };
        assert_eq!(ours.tls().mode, mode, "{url}");
        let file = |path: &Option<PathBuf>| match path {
            Some(path) => format!("Some(File({path:?}))"),
            None => "None".to_owned(),
        };
        has(format!("ssl_root_cert: {}", file(&ours.tls().root_cert)));
        has(format!(
            "ssl_client_cert: {}",
            file(&ours.tls().client_cert)
        ));
        has(format!("ssl_client_key: {}", file(&ours.tls().client_key)));
        has(format!(
            "statement_cache_capacity: {}",
            ours.statement_capacity()
        ));
    }
}

#[test]
fn each_ignored_variable_is_named_with_its_url_key_only_when_the_url_leaves_it_out() {
    let home = Scratch::new();
    let password_file = home.path().join(".pgpass");
    std::fs::write(&password_file, "*:*:*:*:secret\n").unwrap();
    let environment: HashMap<&str, String> = [
        ("PGSSLMODE", "verify-full".to_owned()),
        ("PGHOST", "elsewhere".to_owned()),
        ("PGPORT", String::new()),
        ("PGUSER", "someone".to_owned()),
        ("PGPASSFILE", "/etc/flusso/pgpass".to_owned()),
    ]
    .into();
    let lookup = |name: &str| environment.get(name).cloned();
    let set = |variable, url_key| Ignored {
        variable,
        url_key,
        found: Found::Set,
    };

    let ignored = spec("postgres://h/d").ignored_environment(lookup, Some(password_file.clone()));

    assert_eq!(
        ignored,
        vec![
            set("PGSSLMODE", "sslmode"),
            set("PGUSER", "user"),
            set("PGPASSFILE", "password"),
            Ignored {
                variable: PASSWORD_FILE,
                url_key: "password",
                found: Found::Exists,
            },
        ]
    );
    let covered = spec("postgres://u:pw@h/d?sslmode=require")
        .ignored_environment(lookup, Some(password_file));
    assert!(covered.is_empty(), "{covered:?}");
}

#[test]
fn the_default_password_file_is_named_wherever_the_platform_keeps_it() {
    let app_data = Scratch::new();
    let windows_style = app_data.path().join("postgresql").join("pgpass.conf");
    std::fs::create_dir_all(windows_style.parent().unwrap()).unwrap();
    std::fs::write(&windows_style, "*:*:*:*:secret\n").unwrap();
    let no_variables = |_: &str| None;

    let found = spec("postgres://h/d").ignored_environment(no_variables, Some(windows_style));
    let missing = spec("postgres://h/d")
        .ignored_environment(no_variables, Some(app_data.path().join("absent")));
    let unknown = spec("postgres://h/d").ignored_environment(no_variables, None);

    assert_eq!(
        found,
        vec![Ignored {
            variable: PASSWORD_FILE,
            url_key: "password",
            found: Found::Exists,
        }]
    );
    assert!(missing.is_empty(), "{missing:?}");
    assert!(unknown.is_empty(), "{unknown:?}");
}

#[test]
fn percent_encoded_parts_are_decoded() {
    let read = spec("postgres://%C3%A9l%C3%A8ve:a%25b@h/caf%C3%A9");
    let config = read.config();
    assert_eq!(config.get_user(), Some("élève"));
    assert_eq!(config.get_password(), Some("a%b".as_bytes()));
    assert_eq!(config.get_dbname(), Some("café"));
    assert!(ConnectSpec::parse_probing("postgres://%FF@h/d", &[]).is_err());
}

#[test]
fn a_url_without_a_host_takes_the_first_socket_directory_or_localhost() {
    let empty = Scratch::new();
    let holding = Scratch::new();
    std::fs::write(holding.path().join(".s.PGSQL.5432"), "").unwrap();
    let empty_path = empty.path().display().to_string();
    let holding_path = holding.path().display().to_string();

    let found =
        ConnectSpec::parse_probing("postgres:///d?port=6000", &[&empty_path, &holding_path])
            .unwrap();
    assert_eq!(
        found.target(),
        &Target::Unix {
            directory: holding.path().to_path_buf(),
            port: 6000,
        }
    );
    let none = ConnectSpec::parse_probing("postgres:///d", &[&empty_path]).unwrap();
    assert_eq!(none.target(), &tcp("localhost", 5432));
}

#[test]
fn the_password_never_prints() {
    let printed = format!("{:?}", spec("postgres://u:hunter2@h/d?password=swordfish"));
    assert!(
        !printed.contains("hunter2") && !printed.contains("swordfish"),
        "{printed}"
    );
    assert!(printed.contains("<redacted>"), "{printed}");
}

#[test]
fn every_mode_negotiates_and_verifies_as_sqlx_did() {
    let table = [
        (SqlSslMode::Disable, SslMode::Disable, Verification::Nothing),
        (SqlSslMode::Allow, SslMode::Disable, Verification::Nothing),
        (SqlSslMode::Prefer, SslMode::Prefer, Verification::Nothing),
        (SqlSslMode::Require, SslMode::Require, Verification::Nothing),
        (SqlSslMode::VerifyCa, SslMode::Require, Verification::Chain),
        (
            SqlSslMode::VerifyFull,
            SslMode::Require,
            Verification::ChainAndName,
        ),
    ];
    for (mode, negotiation, verification) in table {
        assert_eq!(mode.negotiation(), negotiation, "{mode:?}");
        assert_eq!(mode.verification(), verification, "{mode:?}");
    }
}
