//! The golden lock: pins the exact text `flusso.lock` serializes to.
//!
//! `tests/fixtures/golden/` holds a maximal config — every field type tag,
//! join kind, aggregate op, and config knob — plus the committed lock it
//! compiles to. Any change to the serialized shape of `Config` shows up here
//! as a failing byte diff, so a format break is a conscious decision instead
//! of an accident. Re-bless with `FLUSSO_BLESS=1` after reviewing the diff —
//! and remember the compatibility rule: within the major, additive only.

#![allow(unused_crate_dependencies, clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};

fn golden_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/golden")
}

#[test]
fn golden_lock_matches_the_committed_bytes() {
    let compiled = config::compile(golden_dir().join("flusso.toml")).unwrap();
    let actual = config::to_bytes(&compiled).unwrap();

    let golden_path = golden_dir().join("flusso.lock");
    let expected = std::fs::read(&golden_path).unwrap_or_default();

    if actual != expected {
        if std::env::var_os("FLUSSO_BLESS").is_some() {
            std::fs::write(&golden_path, &actual).unwrap();
            panic!(
                "golden lock re-blessed at {} — review the diff before committing; \
                 a shape change must stay readable by every earlier release of the major",
                golden_path.display()
            );
        }
        panic!(
            "the serialized lock no longer matches the golden fixture at {} — \
             this is a lock format change. If it is intentional (and additive!), \
             re-run with FLUSSO_BLESS=1 and review the diff",
            golden_path.display()
        );
    }
}

#[test]
fn serialization_is_deterministic_and_roundtrips() {
    let compiled = config::compile(golden_dir().join("flusso.toml")).unwrap();

    let first = config::to_bytes(&compiled).unwrap();
    let second = config::to_bytes(&compiled).unwrap();
    assert_eq!(first, second, "same envelope must yield identical bytes");

    // Full identity through the codec: decode, re-wrap, re-encode, compare.
    let config = config::from_bytes(&first).unwrap();
    let rewrapped = config::Compiled {
        format_version: config::FORMAT_VERSION,
        config,
    };
    let third = config::to_bytes(&rewrapped).unwrap();
    assert_eq!(first, third, "decode → encode must be the identity");
}

#[test]
fn legacy_binary_lock_is_diagnosed() {
    // A MessagePack map header — the first bytes of every pre-freeze lock.
    let legacy = [0x83u8, 0xae, 0x66, 0x6f, 0x72, 0xff];
    let err = config::from_bytes(&legacy).unwrap_err();
    assert!(matches!(err, config::CompileError::LegacyFormat));
    assert!(err.to_string().contains("older flusso"));
}

#[test]
fn future_format_version_is_rejected() {
    let golden = std::fs::read_to_string(golden_dir().join("flusso.lock")).unwrap();
    let text = golden.replace("format_version = 3", "format_version = 200");
    let err = config::from_bytes(text.as_bytes()).unwrap_err();
    match err {
        config::CompileError::VersionMismatch { got, expected } => {
            assert_eq!(got, 200);
            assert_eq!(expected, config::FORMAT_VERSION);
        }
        other => panic!("expected VersionMismatch, got {other:?}"),
    }
}

#[test]
fn the_deepest_expression_survives_a_lock_round_trip() {
    let dir = std::env::temp_dir().join(format!("flusso-deep-expression-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("flusso.toml"),
        "[source]\ntype = \"postgres\"\n\n[[index]]\nname = \"orders\"\nschema = \"orders.schema.yml\"\nenabled = true\n",
    )
    .unwrap();
    let column = format!("{}amount", "-".repeat(kernel::MAX_DEPTH));
    std::fs::write(
        dir.join("orders.schema.yml"),
        format!(
            "version: 1\ntable: orders\nfields:\n  - long: id\n    required: true\n  - sum: total\n    table: order_lines\n    foreign_key: order_id\n    column: \"{column}\"\n    value_type: double\n"
        ),
    )
    .unwrap();

    let compiled = config::compile(dir.join("flusso.toml")).unwrap();
    let bytes = config::to_bytes(&compiled).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();

    let text = String::from_utf8(bytes.clone()).unwrap();
    assert!(text.contains("- - -amount"), "{text}");
    assert!(!text.contains("--"), "{text}");
    let config = config::from_bytes(&bytes).unwrap();
    let rewrapped = config::Compiled {
        format_version: config::FORMAT_VERSION,
        config,
    };
    assert_eq!(config::to_bytes(&rewrapped).unwrap(), bytes);
}

/// `[concurrency] backfill_writes` belongs to the machine too: the golden
/// config sets it, the golden lock never names it, and the same config
/// without it compiles to the same bytes.
#[test]
fn backfill_writes_never_reaches_the_lock() {
    let golden = std::fs::read_to_string(golden_dir().join("flusso.toml")).unwrap();
    let without = golden.replace("backfill_writes = 12\n", "");
    assert_ne!(without, golden, "the golden config sets it");

    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("golden-without-backfill-writes");
    std::fs::create_dir_all(&dir).unwrap();
    for entry in std::fs::read_dir(golden_dir()).unwrap() {
        let path = entry.unwrap().path();
        std::fs::copy(&path, dir.join(path.file_name().unwrap())).unwrap();
    }
    std::fs::write(dir.join("flusso.toml"), without).unwrap();

    let with = config::to_bytes(&config::compile(golden_dir().join("flusso.toml")).unwrap());
    let without = config::to_bytes(&config::compile(dir.join("flusso.toml")).unwrap());
    let with = with.unwrap();
    assert_eq!(with, without.unwrap());
    assert!(!String::from_utf8(with).unwrap().contains("backfill_writes"));
}

/// `[concurrency] backfill_write_mib` belongs to the machine too: the golden
/// config sets it, the golden lock never names it, and the same config
/// without it compiles to the same bytes.
#[test]
fn backfill_write_mib_never_reaches_the_lock() {
    let golden = std::fs::read_to_string(golden_dir().join("flusso.toml")).unwrap();
    let without = golden.replace("backfill_write_mib = 6\n", "");
    assert_ne!(without, golden, "the golden config sets it");

    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("golden-without-backfill-write-mib");
    std::fs::create_dir_all(&dir).unwrap();
    for entry in std::fs::read_dir(golden_dir()).unwrap() {
        let path = entry.unwrap().path();
        std::fs::copy(&path, dir.join(path.file_name().unwrap())).unwrap();
    }
    std::fs::write(dir.join("flusso.toml"), without).unwrap();

    let with = config::to_bytes(&config::compile(golden_dir().join("flusso.toml")).unwrap());
    let without = config::to_bytes(&config::compile(dir.join("flusso.toml")).unwrap());
    let with = with.unwrap();
    assert_eq!(with, without.unwrap());
    assert!(
        !String::from_utf8(with)
            .unwrap()
            .contains("backfill_write_mib")
    );
}

/// `[backoff]` belongs to the machine that runs flusso: the golden config
/// sets it, and the same config without it compiles to the same bytes.
#[test]
fn backoff_never_reaches_the_lock() {
    let golden = std::fs::read_to_string(golden_dir().join("flusso.toml")).unwrap();
    assert!(golden.contains("[backoff]"), "the golden config sets it");
    let without = golden.replace("[backoff]\ninitial_ms = 200\nmax_ms = 800\n", "");
    assert_ne!(without, golden);

    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("golden-without-backoff");
    std::fs::create_dir_all(&dir).unwrap();
    for entry in std::fs::read_dir(golden_dir()).unwrap() {
        let path = entry.unwrap().path();
        std::fs::copy(&path, dir.join(path.file_name().unwrap())).unwrap();
    }
    std::fs::write(dir.join("flusso.toml"), without).unwrap();

    let with = config::to_bytes(&config::compile(golden_dir().join("flusso.toml")).unwrap());
    let without = config::to_bytes(&config::compile(dir.join("flusso.toml")).unwrap());
    assert_eq!(with.unwrap(), without.unwrap());
}
