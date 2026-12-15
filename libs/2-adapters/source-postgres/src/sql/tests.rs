#![allow(clippy::unwrap_used)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use super::names_the_driver;

mod live;

/// A directory of its own under the system's temporary one, removed on drop.
#[derive(Debug)]
pub(crate) struct Scratch(PathBuf);

impl Scratch {
    pub(crate) fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "flusso-sql-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn a_directive_names_the_driver_only_by_its_target() {
    let table = [
        ("tokio_postgres=debug", true),
        ("warn,tokio_postgres::query=trace", true),
        (" tokio_postgres = debug", true),
        ("tokio_postgres[span]=debug", true),
        ("tokio_postgres", true),
        ("my_tokio_postgres_wrapper=debug", false),
        ("tokio_postgres_extra=debug", false),
        ("debug", false),
        ("", false),
        ("info,sqlx=warn", false),
    ];
    for (rust_log, named) in table {
        assert_eq!(names_the_driver(rust_log), named, "{rust_log:?}");
    }
}
