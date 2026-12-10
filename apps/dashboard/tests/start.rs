//! The binary's start: what its flags and `FLUSSO_DASHBOARD_*` variables make
//! of it, and what it answers when they make nothing.

#![allow(
    clippy::expect_used,
    unused_crate_dependencies,
    reason = "a test fails on the step it names, and uses none of the crate's dependencies"
)]

use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Command, Stdio};

const PUBLIC: &str = "http://127.0.0.1:9464";
const PRIVATE: &str = "http://127.0.0.1:9465";

/// The config path the image sets, holding no file.
const NO_FILE: &str = "/no-such-folder/dashboard.toml";

/// Runs the binary with only `variables` set, until it listens or stops, and
/// returns its log, ending with its exit code when it stopped by itself.
fn start(variables: &[(&str, &str)], flags: &[&str]) -> String {
    let mut dashboard = Command::new(env!("CARGO_BIN_EXE_flusso-dashboard"))
        .env_clear()
        .env("FLUSSO_DASHBOARD_LISTEN", "127.0.0.1:0")
        .env("FLUSSO_DASHBOARD_CONFIG", NO_FILE)
        .envs(variables.iter().copied())
        .args(flags)
        .current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests"))
        .stderr(Stdio::piped())
        .spawn()
        .expect("start the binary");
    let stderr = dashboard.stderr.take().expect("its log");
    let mut log = String::new();
    for line in BufReader::new(stderr).lines() {
        let line = line.expect("read its log");
        log.push_str(&line);
        log.push('\n');
        if line.contains("dashboard listening") {
            dashboard.kill().expect("stop the binary");
            dashboard.wait().expect("the binary's end");
            return log;
        }
    }
    let end = dashboard.wait().expect("the binary's end");
    log.push_str(&format!("exit code {:?}", end.code()));
    log
}

fn assert_listens(log: &str, instances: &str) {
    assert!(
        log.contains("dashboard listening") && log.contains(&format!("instances=[{instances}]")),
        "{log}"
    );
}

fn assert_refuses(log: &str, parts: &[&str]) {
    assert!(log.ends_with("exit code Some(1)"), "{log}");
    for part in parts {
        assert!(log.contains(part), "no {part:?} in: {log}");
    }
}

#[test]
fn the_two_url_variables_start_one_instance_past_a_config_path_holding_no_file() {
    let urls = [
        ("FLUSSO_DASHBOARD_PUBLIC_URL", PUBLIC),
        ("FLUSSO_DASHBOARD_PRIVATE_URL", PRIVATE),
    ];
    let named = [
        ("FLUSSO_DASHBOARD_PUBLIC_URL", PUBLIC),
        ("FLUSSO_DASHBOARD_PRIVATE_URL", PRIVATE),
        ("FLUSSO_DASHBOARD_NAME", "prod"),
    ];

    assert_listens(&start(&urls, &[]), "\"flusso\"");
    assert_listens(&start(&named, &[]), "\"prod\"");
}

#[test]
fn the_flags_start_one_instance() {
    let log = start(
        &[],
        &[
            "--public-url",
            PUBLIC,
            "--private-url",
            PRIVATE,
            "--name",
            "prod",
        ],
    );

    assert_listens(&log, "\"prod\"");
}

#[test]
fn an_empty_variable_counts_as_unset() {
    let log = start(
        &[
            ("FLUSSO_DASHBOARD_PUBLIC_URL", PUBLIC),
            ("FLUSSO_DASHBOARD_PRIVATE_URL", PRIVATE),
            ("FLUSSO_DASHBOARD_NAME", ""),
            ("FLUSSO_DASHBOARD_CA_FILE", ""),
            ("FLUSSO_DASHBOARD_ASSETS", ""),
            ("FLUSSO_DASHBOARD_CONFIG", ""),
        ],
        &[],
    );
    assert_listens(&log, "\"flusso\"");

    let log = start(
        &[
            ("FLUSSO_DASHBOARD_PUBLIC_URL", PUBLIC),
            ("FLUSSO_DASHBOARD_PRIVATE_URL", ""),
        ],
        &[],
    );
    assert_refuses(
        &log,
        &["FLUSSO_DASHBOARD_PRIVATE_URL (--private-url) is not"],
    );

    let log = start(
        &[
            ("FLUSSO_DASHBOARD_PUBLIC_URL", ""),
            ("FLUSSO_DASHBOARD_PRIVATE_URL", ""),
            ("FLUSSO_DASHBOARD_CONFIG", "../dashboard.example.toml"),
        ],
        &[],
    );
    assert_listens(&log, "\"dev\"");
}

#[test]
fn both_urls_and_a_config_file_stop_the_start() {
    let log = start(
        &[
            ("FLUSSO_DASHBOARD_PUBLIC_URL", PUBLIC),
            ("FLUSSO_DASHBOARD_PRIVATE_URL", PRIVATE),
            ("FLUSSO_DASHBOARD_CONFIG", "../dashboard.example.toml"),
        ],
        &[],
    );

    assert_refuses(&log, &["../dashboard.example.toml", "remove one"]);
}

#[test]
fn nothing_configured_stops_the_start_naming_both_ways() {
    assert_refuses(
        &start(&[], &[]),
        &[
            NO_FILE,
            "FLUSSO_DASHBOARD_PUBLIC_URL",
            "FLUSSO_DASHBOARD_PRIVATE_URL",
        ],
    );
}

#[test]
fn the_ca_file_variable_is_read_from_the_working_directory_with_the_urls_and_over_a_config_files() {
    let urls = [
        ("FLUSSO_DASHBOARD_PUBLIC_URL", "https://127.0.0.1:9464"),
        ("FLUSSO_DASHBOARD_PRIVATE_URL", "https://127.0.0.1:9465"),
    ];
    let file = [("FLUSSO_DASHBOARD_CONFIG", "../dashboard.example.toml")];

    for with in [urls.as_slice(), &file] {
        let ca_file = |path| {
            let mut variables = with.to_vec();
            variables.push(("FLUSSO_DASHBOARD_CA_FILE", path));
            start(&variables, &[])
        };

        assert!(ca_file("fixtures/tls/ca.crt").contains("dashboard listening"));
        assert_refuses(&ca_file("fixtures/tls/missing.crt"), &["missing.crt"]);
        let mut variables = with.to_vec();
        variables.push(("FLUSSO_DASHBOARD_CA_FILE", "fixtures/tls/missing.crt"));
        let flag = start(&variables, &["--ca-file", "fixtures/tls/ca.crt"]);
        assert!(flag.contains("dashboard listening"), "{flag}");
    }
}

#[test]
fn no_password_in_a_url_reaches_the_log_or_the_help() {
    let urls = [
        ("FLUSSO_DASHBOARD_PUBLIC_URL", PUBLIC),
        (
            "FLUSSO_DASHBOARD_PRIVATE_URL",
            "http://admin:s3cret@127.0.0.1:9465",
        ),
    ];

    let log = start(&urls, &[]);
    assert_refuses(&log, &["FLUSSO_DASHBOARD_PRIVATE_URL", "credentials"]);
    assert!(!log.contains("s3cret"), "{log}");

    let help = Command::new(env!("CARGO_BIN_EXE_flusso-dashboard"))
        .envs(urls)
        .arg("--help")
        .output()
        .expect("run --help");
    let help = String::from_utf8_lossy(&help.stdout);
    assert!(
        help.contains("FLUSSO_DASHBOARD_PRIVATE_URL") && !help.contains("s3cret"),
        "{help}"
    );
}
