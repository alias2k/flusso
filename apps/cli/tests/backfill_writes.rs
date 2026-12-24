#![allow(unused_crate_dependencies, clippy::unwrap_used, clippy::expect_used)]

//! `[concurrency] backfill_writes` through the real binary, no database:
//! `check`, `build` and `run` judge it with the one function, a refused value
//! says where it came from, and it never reaches the lock. Each command runs
//! as a child process with its own environment, so setting
//! `FLUSSO_BACKFILL_WRITES` here races with nothing.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

/// A project whose `flusso.toml` ends with `tail` (a `[concurrency]` table
/// or nothing).
fn project(name: &str, tail: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("backfill_writes")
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
        .env_remove("FLUSSO_WRITES")
        .env_remove("FLUSSO_BACKFILL_WRITES")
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

/// A number below `writes`, which `run` refuses, `check` and `build` refuse
/// with the same words, naming the file.
#[test]
fn check_build_and_run_refuse_a_number_below_writes_alike() {
    let dir = project("below", "[concurrency]\nwrites = 4\nbackfill_writes = 2\n");
    let said = "[concurrency] backfill_writes = 2 (set in flusso.toml's [concurrency] \
                backfill_writes) is below the 4 writes at once live changes take";
    for args in [&["check", "--offline"][..], &["build"][..], RUN] {
        let output = flusso(&dir, args, &[]);
        assert!(!output.status.success(), "{args:?}: {}", text(&output));
        assert!(text(&output).contains(said), "{args:?}: {}", text(&output));
    }
}

/// A number in range checks and builds, and never reaches the lock.
#[test]
fn a_number_in_range_checks_and_builds_and_stays_out_of_the_lock() {
    let dir = project("set", "[concurrency]\nwrites = 4\nbackfill_writes = 8\n");
    for args in [&["check", "--offline"][..], &["build"][..]] {
        let output = flusso(&dir, args, &[]);
        assert!(output.status.success(), "{args:?}: {}", text(&output));
    }
    let lock = std::fs::read_to_string(dir.join("flusso.lock")).unwrap();
    assert!(!lock.contains("backfill_writes"), "{lock}");
}

/// `run` refuses a variable and a flag below `writes`, each named as where
/// the number came from.
#[test]
fn run_refuses_the_variable_and_the_flag_naming_each() {
    let dir = project("origins", "[concurrency]\nwrites = 4\n");

    let output = flusso(&dir, RUN, &[("FLUSSO_BACKFILL_WRITES", "2")]);
    assert!(!output.status.success(), "{}", text(&output));
    assert!(
        text(&output).contains("backfill_writes = 2 (set by FLUSSO_BACKFILL_WRITES) is below"),
        "{}",
        text(&output)
    );

    let mut args = RUN.to_vec();
    args.extend(["--backfill-writes", "3"]);
    let output = flusso(&dir, &args, &[]);
    assert!(!output.status.success(), "{}", text(&output));
    assert!(
        text(&output).contains("backfill_writes = 3 (set by --backfill-writes) is below"),
        "{}",
        text(&output)
    );
}

/// The variable wins over the file, the flag over the variable: the file's
/// number and then the variable's are in range, and the refusal names the
/// one that won.
#[test]
fn the_variable_beats_the_file_and_the_flag_beats_the_variable() {
    let dir = project("layers", "[concurrency]\nwrites = 4\nbackfill_writes = 8\n");

    let output = flusso(&dir, RUN, &[("FLUSSO_BACKFILL_WRITES", "2")]);
    assert!(!output.status.success(), "{}", text(&output));
    assert!(
        text(&output).contains("backfill_writes = 2 (set by FLUSSO_BACKFILL_WRITES)"),
        "{}",
        text(&output)
    );

    let mut args = RUN.to_vec();
    args.extend(["--backfill-writes", "3"]);
    let output = flusso(&dir, &args, &[("FLUSSO_BACKFILL_WRITES", "8")]);
    assert!(!output.status.success(), "{}", text(&output));
    assert!(
        text(&output).contains("backfill_writes = 3 (set by --backfill-writes)"),
        "{}",
        text(&output)
    );

    let mut args = RUN.to_vec();
    args.extend(["--backfill-writes", "many"]);
    let output = flusso(&dir, &args, &[]);
    assert!(!output.status.success(), "{}", text(&output));
    assert!(
        text(&output).contains("`many` is not a whole number of writes"),
        "{}",
        text(&output)
    );
}

/// `writes` counts as set, which is what turns the automatic number off
/// (`daemon::writes_set`), in each of its three forms: the refusal of a
/// backfill number below it says whether `writes` was set or defaulted.
#[test]
fn writes_counts_as_set_from_the_file_the_variable_and_the_flag() {
    const SET: &str = "is below the 4 writes at once live changes take ([concurrency] writes, \
                       --writes or FLUSSO_WRITES)";
    const DEFAULTED: &str = "is below the 4 writes at once live changes take (the default of \
                             [concurrency] writes)";
    let mut refused = RUN.to_vec();
    refused.extend(["--backfill-writes", "2"]);

    let unset = project("writes_unset", "");
    let output = flusso(&unset, &refused, &[]);
    assert!(text(&output).contains(DEFAULTED), "{}", text(&output));

    let file = project("writes_file", "[concurrency]\nwrites = 4\n");
    let output = flusso(&file, &refused, &[]);
    assert!(text(&output).contains(SET), "file: {}", text(&output));

    let output = flusso(&unset, &refused, &[("FLUSSO_WRITES", "4")]);
    assert!(text(&output).contains(SET), "variable: {}", text(&output));

    let mut flag = refused.clone();
    flag.extend(["--writes", "4"]);
    let output = flusso(&unset, &flag, &[]);
    assert!(text(&output).contains(SET), "flag: {}", text(&output));
}
