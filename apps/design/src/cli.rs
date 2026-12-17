//! The `flusso-design` binary: flags, logging, the stop, and the adapters the
//! designer knows.
//!
//! # Not here
//!
//! What is served is `crate::server`'s, who may ask for it `crate::access`'s.

use std::convert::Infallible;
use std::fmt;
use std::io::IsTerminal;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::str::FromStr;
use std::time::Duration;

use anyhow::Context;
use clap::Parser;
use stop_signals::Signals;
use tracing_subscriber::EnvFilter;

use crate::access::Login;
use crate::server::{self, ConfigValidator, DesignOptions};

/// The login's user when none is given.
const DEFAULT_USER: &str = "admin";

/// How long the open connections may take to finish after a stop signal.
const CLOSE_WITHIN: Duration = Duration::from_secs(5);

/// How long the runtime waits for a blocking task (a save) once the server
/// has closed. A save cut short is recovered on the next start.
const RUNTIME_SHUTDOWN: Duration = Duration::from_secs(1);

/// The visual schema designer for flusso: a local web UI over a `flusso.toml`
/// and its `*.schema.yml` files.
#[derive(Debug, Parser)]
#[command(name = "flusso-design", version)]
struct Args {
    /// Path to the configuration file to edit. Created on first save if it does
    /// not exist yet.
    #[arg(short, long, env = "FLUSSO_CONFIG", default_value = "flusso.toml")]
    config: PathBuf,

    /// The address to serve the designer's UI + API on. Any but a loopback
    /// one needs a password.
    #[arg(long, env = "FLUSSO_DESIGN_ADDRESS", default_value = "127.0.0.1:7700")]
    address: SocketAddr,

    /// Don't open the designer in a browser on start (it opens by default).
    #[arg(long, env = "FLUSSO_DESIGN_NO_OPEN")]
    no_open: bool,

    /// The password to ask for (HTTP Basic). An empty one counts as unset.
    #[arg(long, env = "FLUSSO_DESIGN_PASSWORD", hide_env_values = true)]
    password: Option<Password>,

    /// The user to ask for, beside the password [default: admin].
    #[arg(long, env = "FLUSSO_DESIGN_USER")]
    user: Option<String>,
}

impl Args {
    /// The login to ask for, when a password is set.
    fn login(&self) -> anyhow::Result<Option<Login>> {
        let Some(Password(password)) = &self.password else {
            return Ok(None);
        };
        if password.is_empty() {
            return Ok(None);
        }
        let user = self.user.as_deref().filter(|user| !user.is_empty());
        Login::new(user.unwrap_or(DEFAULT_USER), password).map(Some)
    }
}

/// A password as it was typed, which no `Debug` output shows.
#[derive(Clone)]
struct Password(String);

impl FromStr for Password {
    type Err = Infallible;

    fn from_str(typed: &str) -> Result<Self, Infallible> {
        Ok(Self(typed.to_owned()))
    }
}

impl fmt::Debug for Password {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

/// Runs the binary with the process's arguments until a stop signal.
///
/// # Errors
///
/// When the designer can't start: a wrong login, an address that needs a
/// password and has none, or one that can't be listened on.
pub fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    log_to_stderr();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("starting the async runtime")?;
    let ran = runtime.block_on(run(args));
    runtime.shutdown_timeout(RUNTIME_SHUTDOWN);
    ran
}

/// Log to stderr at `RUST_LOG`'s level (`info` when unset), as JSON lines
/// with `FLUSSO_LOG_FORMAT=json`, as `flusso` does.
fn log_to_stderr() {
    let json = std::env::var("FLUSSO_LOG_FORMAT").is_ok_and(|f| f.eq_ignore_ascii_case("json"));
    let colored = std::io::stderr().is_terminal() && std::env::var_os("NO_COLOR").is_none();
    let log = tracing_subscriber::fmt()
        .with_env_filter(log_filter(
            std::env::var(EnvFilter::DEFAULT_ENV).ok().as_deref(),
        ))
        .with_writer(std::io::stderr)
        .with_ansi(colored);
    if json {
        log.json().init();
    } else {
        log.init();
    }
}

/// Serve until the first stop signal, then for at most [`CLOSE_WITHIN`] while
/// the open connections finish. A repeat that forces ([`stop_signals::forced`])
/// exits at once.
async fn run(args: Args) -> anyhow::Result<()> {
    let mut signals = Signals::install()?;
    let login = args.login()?;
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let serve = server::serve(
        DesignOptions {
            config_path: args.config,
            address: args.address,
            login,
            open_browser: !args.no_open,
            adapters: adapters::descriptions().to_vec(),
            validate: ConfigValidator::new(adapters::validate_draft),
        },
        async {
            let _ = stopped.await;
        },
    );
    tokio::pin!(serve);
    let sender = tokio::select! {
        served = &mut serve => return served,
        (signal, sender) = signals.next() => {
            tracing::info!(signal = signal.name(), "flusso designer shutting down");
            sender
        }
    };
    let _ = stop.send(());
    let began = tokio::time::Instant::now();
    let forced = stop_signals::forced(&mut signals, (began, sender), |signal| {
        tracing::info!(
            signal = signal.name(),
            "already shutting down; send the signal twice quickly to exit now"
        );
    });
    tokio::select! {
        biased;
        served = &mut serve => served,
        () = tokio::time::sleep(CLOSE_WITHIN) => {
            tracing::warn!("an open connection did not close in time; leaving it");
            Ok(())
        }
        signal = forced => {
            tracing::warn!(signal = signal.name(), "forced: exiting at once");
            std::process::exit(signal.exit_code());
        }
    }
}

/// `RUST_LOG`'s filter, `info` when it is unset or unreadable, with
/// tokio-postgres kept at `info` unless a directive names it: at `debug` it
/// logs every bound parameter, and those are row values.
fn log_filter(rust_log: Option<&str>) -> EnvFilter {
    let filter = rust_log
        .and_then(|directives| EnvFilter::try_new(directives).ok())
        .unwrap_or_else(|| EnvFilter::new("info"));
    let named = rust_log.is_some_and(source_postgres::names_the_driver);
    match source_postgres::QUIET_DRIVER_LOGS.parse() {
        Ok(quiet) if !named => filter.add_directive(quiet),
        _ => filter,
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    #[test]
    fn debug_keeps_the_driver_at_info() {
        let filter = log_filter(Some("debug")).to_string();
        assert!(filter.contains("tokio_postgres=info"), "{filter}");
    }

    #[test]
    fn naming_the_driver_overrides_it() {
        let filter = log_filter(Some("tokio_postgres::query=trace")).to_string();
        assert!(!filter.contains("tokio_postgres=info"), "{filter}");
    }

    #[test]
    fn an_invalid_rust_log_falls_back_to_info() {
        let filter = log_filter(Some("info,=[=")).to_string();
        assert!(filter.contains("tokio_postgres=info"), "{filter}");
        assert!(
            filter.split(',').any(|directive| directive == "info"),
            "{filter}"
        );
    }

    use config::ParseFrom;
    use config::toml::ConfigToml;

    use super::*;
    use crate::api::{self, ValidateRequest};

    async fn validate(index_sinks: &str) -> String {
        let draft = ConfigToml::try_parse(&format!(
            r#"
            [source]
            type = "postgres"

            [sinks.primary]
            type = "opensearch"
            url = "https://search:9200"

            [[index]]
            name = "orders"
            schema = "orders.schema.yml"
            enabled = true

            {index_sinks}
            "#
        ))
        .unwrap();
        let request = ValidateRequest {
            config: draft,
            indexes: Vec::new(),
        };
        let validator = ConfigValidator::new(adapters::validate_draft);
        let response = api::validate(request, &validator).await;
        assert!(!response.db_reachable);
        response.error.unwrap()
    }

    #[tokio::test]
    async fn validate_rejects_an_owned_per_index_setting() {
        let error =
            validate("[index.sinks.primary]\nindex_settings = { refresh_interval = \"1s\" }").await;
        assert!(error.starts_with("invalid configuration"), "{error}");
        assert!(error.contains("index.refresh_interval"), "{error}");
    }

    #[tokio::test]
    async fn validate_rejects_per_index_options_for_an_undeclared_sink() {
        let error = validate("[index.sinks.audit]\nindex_settings = { x = 1 }").await;
        assert!(error.starts_with("invalid configuration"), "{error}");
        assert!(error.contains("no sink is named \"audit\""), "{error}");
    }
}
