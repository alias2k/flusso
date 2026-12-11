#![allow(unused_crate_dependencies, clippy::unwrap_used, clippy::expect_used)]

//! `PGHOSTADDR` in the environment of the real binary, no database: sqlx would
//! send its queries there while the replication stream goes to the URL's host.

use std::path::Path;
use std::process::{Command, Stdio};

const REFUSAL: &str = "PGHOSTADDR is set to 127.0.0.2";

/// Everything `flusso <args>` prints with `PGHOSTADDR=127.0.0.2` and a
/// connection URL naming 127.0.0.1, once it failed.
fn refused(project: &str, args: &[&str]) -> String {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("host_address")
        .join(project);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("t.schema.yml"),
        "version: 1\ntable: t\nprimary_key: id\nfields:\n  - integer: id\n    required: true\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("flusso.toml"),
        "[source]\ntype = \"postgres\"\nconnection_url = \"postgres://nobody:hunter2@127.0.0.1:1/none\"\n\n\
         [sinks.out]\ntype = \"stdout\"\n\n[[index]]\nname = \"t\"\nschema = \"t.schema.yml\"\n\
         enabled = true\n",
    )
    .unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_flusso"))
        .current_dir(dir)
        .args(args)
        .env("PGHOSTADDR", "127.0.0.2")
        .stdin(Stdio::null())
        .output()
        .unwrap();

    let printed = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!output.status.success(), "{args:?}: {printed}");
    printed
}

// Regression: #594.
#[test]
fn run_refuses_a_postgres_address_other_than_the_urls_host() {
    let printed = refused(
        "run",
        &[
            "run",
            "--public-address",
            "127.0.0.1:0",
            "--private-address",
            "127.0.0.1:0",
        ],
    );

    assert!(printed.contains(REFUSAL), "{printed}");
}

// Regression: #594.
#[test]
fn check_refuses_a_postgres_address_other_than_the_urls_host() {
    let printed = refused("check", &["check"]);

    assert!(printed.contains(REFUSAL), "{printed}");
}
