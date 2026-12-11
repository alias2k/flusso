//! The `flusso-design` binary: what it refuses to start with, what it never
//! prints, and how it stops.

#![allow(
    clippy::unwrap_used,
    unused_crate_dependencies,
    reason = "a test fails on the step it names, and uses none of the crate's dependencies"
)]

use std::io::{BufRead, BufReader, Read, Write};
#[cfg(unix)]
use std::net::TcpListener;
use std::net::TcpStream;
use std::path::Path;
#[cfg(unix)]
use std::process::{Child, ChildStderr};
use std::process::{Command, Output, Stdio};
use std::time::Duration;

const PASSWORD: &str = "ünsaid:pässword";

/// The binary, with only `variables` set.
fn designer(variables: &[(&str, &str)]) -> Command {
    let scratch = Path::new(env!("CARGO_TARGET_TMPDIR"));
    std::fs::create_dir_all(scratch.join("start-project")).unwrap();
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

#[test]
fn it_refuses_a_project_folder_that_is_not_there() {
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join("not-there");
    let config = folder.join("flusso.toml");

    let output = designer(&[("FLUSSO_CONFIG", config.to_str().unwrap())])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(1), "{}", shown(&output));
    assert!(
        shown(&output).contains(folder.to_str().unwrap()),
        "{}",
        shown(&output)
    );
}

/// A designer that is listening.
#[cfg(unix)]
struct Running {
    process: Child,
    log: BufReader<ChildStderr>,
    logged: String,
    address: String,
}

#[cfg(unix)]
impl Running {
    /// Started with `variables`, on a free port of 127.0.0.1.
    fn start(variables: &[(&str, &str)]) -> Self {
        let mut process = designer(variables)
            .env("FLUSSO_DESIGN_ADDRESS", "127.0.0.1:0")
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut log = BufReader::new(process.stderr.take().unwrap());
        let mut logged = String::new();
        let address = loop {
            let start = logged.len();
            assert_ne!(log.read_line(&mut logged).unwrap(), 0, "{logged}");
            if let Some((_, url)) = logged[start..].split_once("open http://") {
                break url.split_whitespace().next().unwrap().to_owned();
            }
        };
        Self {
            process,
            log,
            logged,
            address,
        }
    }

    /// An idle connection the designer has accepted.
    fn connect(&self) -> TcpStream {
        let mut idle = TcpStream::connect(&self.address).unwrap();
        write!(idle, "GET /healthz HTTP/1.1\r\nhost: localhost\r\n\r\n").unwrap();
        let mut first = [0];
        idle.read_exact(&mut first).unwrap();
        idle
    }

    fn signal(&self, name: &str) {
        let told = Command::new("kill")
            .args([&format!("-{name}"), &self.process.id().to_string()])
            .status()
            .unwrap();
        assert!(told.success());
    }

    /// The exit code, with everything logged.
    fn ended(mut self) -> (Option<i32>, String) {
        self.log.read_to_string(&mut self.logged).unwrap();
        (self.process.wait().unwrap().code(), self.logged)
    }
}

/// Started, asked over a socket with no login, then stopped by `SIGTERM`
/// with an idle connection still open.
#[cfg(unix)]
#[test]
fn it_asks_for_the_password_never_logs_it_and_stops_on_sigterm() {
    let running = Running::start(&[("FLUSSO_DESIGN_PASSWORD", PASSWORD), ("RUST_LOG", "trace")]);
    let idle = running.connect();
    let mut asking = TcpStream::connect(&running.address).unwrap();
    write!(
        asking,
        "GET /api/adapters HTTP/1.1\r\nhost: {}\r\nconnection: close\r\n\r\n",
        running.address
    )
    .unwrap();
    let mut answer = String::new();
    asking.read_to_string(&mut answer).unwrap();
    assert!(answer.starts_with("HTTP/1.1 401"), "{answer}");

    running.signal("TERM");
    let (code, logged) = running.ended();

    drop(idle);
    assert_eq!(code, Some(0), "{logged}");
    assert!(!logged.contains(PASSWORD), "{logged}");
}

/// Every `kill` is its own sender, as a terminal and a task runner are.
#[cfg(unix)]
#[test]
fn a_stop_delivered_twice_is_one_stop_and_a_third_forces() {
    for (signals, code) in [
        (&["INT", "TERM"][..], 0),
        (&["HUP"], 0),
        (&["INT", "INT", "TERM"], 143),
    ] {
        let running = Running::start(&[]);
        // A request whose body is missing holds the stop open, so every signal
        // lands in it. The designer gives up on it after five seconds.
        let mut open = running.connect();
        write!(
            open,
            "POST /api/parse HTTP/1.1\r\nhost: localhost\r\n\
             content-type: application/json\r\ncontent-length: 9\r\n\r\n"
        )
        .unwrap();
        for signal in signals {
            running.signal(signal);
            std::thread::sleep(Duration::from_millis(100));
        }

        let (ended, logged) = running.ended();

        assert_eq!(ended, Some(code), "{signals:?}: {logged}");
    }
}

/// A new project's tables come from the database its environment names.
#[cfg(unix)]
#[test]
fn a_folder_with_no_config_reads_its_tables_from_the_environments_database() {
    let database = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("postgres://me@{}/shop", database.local_addr().unwrap());
    let running = Running::start(&[("SOURCE_POSTGRES_CONNECTION_URL", &url)]);
    let mut asking = TcpStream::connect(&running.address).unwrap();
    write!(
        asking,
        "GET /api/catalog HTTP/1.1\r\nhost: localhost\r\nconnection: close\r\n\r\n"
    )
    .unwrap();

    database.set_nonblocking(true).unwrap();
    let asked = (0..100).any(|_| {
        std::thread::sleep(Duration::from_millis(100));
        database.accept().is_ok()
    });

    running.signal("KILL");
    let (_, logged) = running.ended();
    assert!(asked, "the database was never asked: {logged}");
}
