//! The `flusso-dashboard` binary: flags, logging, signals.
//!
//! Every flag also reads a `FLUSSO_DASHBOARD_*` variable, the flag winning,
//! and both win over the config file.
//!
//! # Not here
//!
//! The routes are `crate::proxy`'s, the file `crate::config`'s.

use std::io::IsTerminal;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::Parser;
use tokio::net::TcpListener;
use tracing_subscriber::EnvFilter;

use crate::config::{Config, ConfigError, Overrides};
use crate::proxy::{self, RouterError, Timeouts};

/// The dashboard server for flusso: serves the dashboard page and passes its
/// calls through to each configured flusso instance.
#[derive(Debug, Parser)]
#[command(name = "flusso-dashboard", version)]
pub(crate) struct Args {
    /// The dashboard config file.
    #[arg(
        long,
        env = "FLUSSO_DASHBOARD_CONFIG",
        default_value = "dashboard.toml"
    )]
    config: PathBuf,

    /// The address to listen on, over the file's `listen`.
    #[arg(long, env = "FLUSSO_DASHBOARD_LISTEN")]
    listen: Option<SocketAddr>,

    /// The folder of the built page, over the file's `assets`.
    #[arg(long, env = "FLUSSO_DASHBOARD_ASSETS")]
    assets: Option<PathBuf>,
}

#[derive(Debug, thiserror::Error)]
enum RunError {
    #[error(transparent)]
    Config(#[from] ConfigError),
    #[error(transparent)]
    Router(#[from] RouterError),
    #[error("listening on {address}")]
    Bind {
        address: SocketAddr,
        #[source]
        source: std::io::Error,
    },
    #[error("serving")]
    Serve(#[source] std::io::Error),
    #[error("starting the async runtime")]
    Runtime(#[source] std::io::Error),
}

/// Runs the binary with the process's arguments until a stop signal, and
/// says how it ended.
#[must_use]
pub fn main() -> ExitCode {
    let args = Args::parse();
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .with_writer(std::io::stderr)
        .with_ansi(std::io::stderr().is_terminal() && std::env::var_os("NO_COLOR").is_none())
        .init();
    let ran = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(RunError::Runtime)
        .and_then(|runtime| runtime.block_on(run(args)));
    match ran {
        Ok(()) => ExitCode::SUCCESS,
        Err(failure) => {
            tracing::error!(error = proxy::cause_chain(&failure), "dashboard stopped");
            ExitCode::FAILURE
        }
    }
}

async fn run(args: Args) -> Result<(), RunError> {
    let overrides = Overrides {
        listen: args.listen,
        assets: args.assets,
    };
    let config = Config::load(&args.config, overrides)?;
    let router = proxy::router(&config, Timeouts::default())?;
    let listener = TcpListener::bind(config.listen)
        .await
        .map_err(|source| RunError::Bind {
            address: config.listen,
            source,
        })?;
    if !config.assets.join("index.html").is_file() {
        tracing::warn!(
            assets = %config.assets.display(),
            "no index.html in the assets folder: only the API answers"
        );
    }
    let names: Vec<&str> = config.instances.iter().map(|i| i.name.as_str()).collect();
    tracing::info!(address = %config.listen, instances = ?names, "dashboard listening");
    proxy::serve(listener, router, stop_signal())
        .await
        .map_err(RunError::Serve)?;
    tracing::info!("dashboard stopped");
    Ok(())
}

/// Resolves on SIGINT, or on SIGTERM where there is one.
async fn stop_signal() {
    let interrupt = async {
        if let Err(failure) = tokio::signal::ctrl_c().await {
            tracing::warn!(error = %failure, "can't listen for SIGINT");
            std::future::pending::<()>().await;
        }
    };
    tokio::select! {
        () = interrupt => {}
        () = terminate() => {}
    }
    tracing::info!("stop requested: answering the open requests");
}

#[cfg(unix)]
async fn terminate() {
    use tokio::signal::unix::{SignalKind, signal};
    match signal(SignalKind::terminate()) {
        Ok(mut terminate) => {
            terminate.recv().await;
        }
        Err(failure) => {
            tracing::warn!(error = %failure, "can't listen for SIGTERM");
            std::future::pending::<()>().await;
        }
    }
}

#[cfg(not(unix))]
async fn terminate() {
    std::future::pending::<()>().await;
}
