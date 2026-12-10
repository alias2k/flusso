//! `flusso-dashboard`: see the `dashboard` library's docs.
#![cfg_attr(test, allow(unused_crate_dependencies))]

use std::process::ExitCode;

// Everything lives in the library, which uses these; the binary target sees
// the same dependencies and would otherwise report each one unused.
use axum as _;
use clap as _;
use reqwest as _;
use serde as _;
use serde_json as _;
use thiserror as _;
use tokio as _;
use toml as _;
use tower_http as _;
use tracing as _;
use tracing_subscriber as _;
use url as _;
use webpki_root_certs as _;

fn main() -> ExitCode {
    dashboard::main()
}
