//! The `flusso-design` binary: what it refuses to start with, what it never
//! prints, and how it stops.

#![allow(
    clippy::unwrap_used,
    unused_crate_dependencies,
    reason = "a test fails on the step it names, and uses none of the crate's dependencies"
)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::process::{Command, Output, Stdio};

const PASSWORD: &str = "ünsaid:pässword";

/// The binary, with only `variables` set.
fn designer(variables: &[(&str, &str)]) -> Command {
    let scratch = Path::new(env!("CARGO_TARGET_TMPDIR"));
    let mut designer = Command::new(env!("CARGO_BIN_EXE_flusso-design"));
    designer
        .env_clear()
        .env("FLUSSO_DESIGN_NO_OPEN", "true")
        .env("XDG_STATE_HOME", scratch.join("start-state"))
        .env("FLUSSO_CONFIG", scratch.join("start-project/flusso.toml"))
        .envs(variables.iter().copied());
    designer
}

fn shown(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

#[test]
fn it_refuses_to_start_without_a_password_where_others_could_reach_it() {
    for address in ["0.0.0.0:0", "[::]:0"] {
        for password in [&[][..], &[("FLUSSO_DESIGN_PASSWORD", "")][..]] {
            let mut variables = vec![("FLUSSO_DESIGN_ADDRESS", address)];
            variables.extend_from_slice(password);

            let output = designer(&variables).output().unwrap();

            assert_eq!(output.status.code(), Some(1), "{}", shown(&output));
            assert!(shown(&output).contains("--password"), "{}", shown(&output));
            assert!(!shown(&output).contains("ready"), "{}", shown(&output));
        }
    }
}

#[test]
fn it_refuses_a_user_http_basic_cannot_carry() {
    let output = designer(&[
        ("FLUSSO_DESIGN_USER", "ad:min"),
        ("FLUSSO_DESIGN_PASSWORD", PASSWORD),
    ])
    .output()
    .unwrap();

    assert_eq!(output.status.code(), Some(1));
    assert!(shown(&output).contains("user"), "{}", shown(&output));
    assert!(!shown(&output).contains(PASSWORD));
}

#[test]
fn help_hides_the_password_the_environment_holds() {
    let output = designer(&[("FLUSSO_DESIGN_PASSWORD", PASSWORD)])
        .arg("--help")
        .output()
        .unwrap();

    assert!(shown(&output).contains("FLUSSO_DESIGN_PASSWORD"));
    assert!(!shown(&output).contains(PASSWORD), "{}", shown(&output));
}

/// Started, asked over a socket with no login, then stopped by `SIGTERM`
/// with an idle connection still open.
#[cfg(unix)]
#[test]
fn it_asks_for_the_password_never_logs_it_and_stops_on_sigterm() {
    let mut running = designer(&[
        ("FLUSSO_DESIGN_ADDRESS", "127.0.0.1:0"),
        ("FLUSSO_DESIGN_PASSWORD", PASSWORD),
        ("RUST_LOG", "trace"),
    ])
    .stderr(Stdio::piped())
    .spawn()
    .unwrap();
    let mut log = BufReader::new(running.stderr.take().unwrap());
    let mut logged = String::new();
    let address = loop {
        let start = logged.len();
        assert_ne!(log.read_line(&mut logged).unwrap(), 0, "{logged}");
        if let Some((_, url)) = logged[start..].split_once("open http://") {
            break url.split_whitespace().next().unwrap().to_owned();
        }
    };

    let idle = TcpStream::connect(&address).unwrap();
    let mut asking = TcpStream::connect(&address).unwrap();
    write!(
        asking,
        "GET /api/adapters HTTP/1.1\r\nhost: {address}\r\nconnection: close\r\n\r\n"
    )
    .unwrap();
    let mut answer = String::new();
    asking.read_to_string(&mut answer).unwrap();
    assert!(answer.starts_with("HTTP/1.1 401"), "{answer}");

    let told = Command::new("kill")
        .args(["-TERM", &running.id().to_string()])
        .status()
        .unwrap();
    assert!(told.success());
    log.read_to_string(&mut logged).unwrap();
    let ended = running.wait().unwrap();
    drop(idle);
    assert_eq!(ended.code(), Some(0), "{logged}");
    assert!(!logged.contains(PASSWORD), "{logged}");
}
