#![allow(unused_crate_dependencies, clippy::unwrap_used, clippy::expect_used)]

//! `[concurrency] backfill_write_mib` through the real binary, no database:
//! `check`, `build` and `run` judge it with the one function, a refused value
//! says where it came from, and it never reaches the lock. Each command runs
//! as a child process with its own environment, so setting
//! `FLUSSO_BACKFILL_WRITE_MIB` here races with nothing.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

/// A project whose `flusso.toml` ends with `tail` (a `[concurrency]` table
/// or nothing).
fn project(name: &str, tail: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("backfill_write_mib")
        .join(name);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("t.schema.yml"),
        "version: 1\ntable: t\nprimary_key: id\nfields:\n  - integer: id\n    required: true\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("flusso.toml"),
        format!(
            "[source]\ntype = \"postgres\"\nconnection_url = \"postgres://nobody@127.0.0.1:1/none\"\n\n\
             [sinks.out]\ntype = \"stdout\"\n\n[[index]]\nname = \"t\"\nschema = \"t.schema.yml\"\n\
             enabled = true\n\n{tail}"
        ),
    )
    .unwrap();
    dir
}

fn flusso(dir: &Path, args: &[&str], env: &[(&str, &str)]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_flusso"));
    command
        .current_dir(dir)
        .args(args)
        .env_remove("FLUSSO_BACKFILL_WRITE_MIB")
        .stdin(Stdio::null());
    for (var, value) in env {
        command.env(var, value);
    }
    command.output().unwrap()
}

fn text(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

const RUN: &[&str] = &[
    "run",
    "--public-address",
    "127.0.0.1:0",
    "--private-address",
    "127.0.0.1:0",
];

/// A size past the cap, which `run` refuses, `check` and `build` refuse with
/// the same words, naming the file.
#[test]
fn check_build_and_run_refuse_a_size_past_the_cap_alike() {
    let dir = project("past", "[concurrency]\nbackfill_write_mib = 1025\n");
    let said = "[concurrency] backfill_write_mib = 1025 (set in flusso.toml's [concurrency] \
                backfill_write_mib) is past the cap of 1024 MiB a write";
    for args in [&["check", "--offline"][..], &["build"][..], RUN] {
        let output = flusso(&dir, args, &[]);
        assert!(!output.status.success(), "{args:?}: {}", text(&output));
        assert!(text(&output).contains(said), "{args:?}: {}", text(&output));
    }
}

/// A size in range, 0 included, checks and builds, and never reaches the
/// lock.
#[test]
fn a_size_in_range_checks_and_builds_and_stays_out_of_the_lock() {
    for (name, mib) in [("set", 8), ("zero", 0), ("most", 1024)] {
        let dir = project(
            name,
            &format!("[concurrency]\nbackfill_write_mib = {mib}\n"),
        );
        for args in [&["check", "--offline"][..], &["build"][..]] {
            let output = flusso(&dir, args, &[]);
            assert!(output.status.success(), "{args:?}: {}", text(&output));
        }
        let lock = std::fs::read_to_string(dir.join("flusso.lock")).unwrap();
        assert!(!lock.contains("backfill_write_mib"), "{lock}");
    }
}

/// The variable wins over the file, the flag over the variable: the refusal
/// names the one that won, and a word is no number.
#[test]
fn the_variable_beats_the_file_and_the_flag_beats_the_variable() {
    let dir = project("layers", "[concurrency]\nbackfill_write_mib = 8\n");

    let output = flusso(&dir, RUN, &[("FLUSSO_BACKFILL_WRITE_MIB", "2000")]);
    assert!(!output.status.success(), "{}", text(&output));
    assert!(
        text(&output).contains("backfill_write_mib = 2000 (set by FLUSSO_BACKFILL_WRITE_MIB)"),
        "{}",
        text(&output)
    );

    let mut args = RUN.to_vec();
    args.extend(["--backfill-write-mib", "3000"]);
    let output = flusso(&dir, &args, &[("FLUSSO_BACKFILL_WRITE_MIB", "8")]);
    assert!(!output.status.success(), "{}", text(&output));
    assert!(
        text(&output).contains("backfill_write_mib = 3000 (set by --backfill-write-mib)"),
        "{}",
        text(&output)
    );

    let mut args = RUN.to_vec();
    args.extend(["--backfill-write-mib", "big"]);
    let output = flusso(&dir, &args, &[]);
    assert!(!output.status.success(), "{}", text(&output));
    assert!(
        text(&output).contains("`big` is not a whole number of MiB"),
        "{}",
        text(&output)
    );
}
