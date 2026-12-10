#![doc = include_str!("../README.md")]
// The dev-dependencies serve the integration tests only.
#![cfg_attr(test, allow(unused_crate_dependencies))]

mod cli;
mod config;
mod proxy;

pub use cli::main;
pub use config::{
    Config, ConfigError, DEFAULT_ASSETS, DEFAULT_LISTEN, DEFAULT_NAME, GivenInstance, Instance,
    Overrides,
};
pub use proxy::{
    DEFAULT_CALL_TIMEOUT, DEFAULT_REATTACH_TIMEOUT, RouterError, Timeouts, router, serve,
};
