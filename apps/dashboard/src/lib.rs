#![doc = include_str!("../README.md")]

mod cli;
mod config;
mod proxy;

pub use cli::main;
pub use config::{Config, ConfigError, DEFAULT_ASSETS, DEFAULT_LISTEN, Instance, Overrides};
pub use proxy::{
    DEFAULT_CALL_TIMEOUT, DEFAULT_REATTACH_TIMEOUT, RouterError, Timeouts, router, serve,
};
