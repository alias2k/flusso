# flusso-stop-signals

The signals [flusso](https://github.com/alias2k/flusso)'s programs (`flusso run`, `flusso-design`) stop on, and which repeat of one forces the exit.

- **What stops a program:** `SIGINT`, `SIGTERM` and `SIGHUP`. A program started with `SIGHUP` ignored (`nohup`) leaves it alone.
- **What forces the exit:** the same sender twice within 500 ms (a person pressing Ctrl-C twice), or any three signals within a second. Two signals from two senders are one request: a terminal's Ctrl-C and a task runner's forwarded copy of it.

```rust,no_run
use stop_signals::{Signals, forced};

# async fn run() -> anyhow::Result<()> {
let mut signals = Signals::install()?;
let (signal, sender) = signals.next().await;
let began = tokio::time::Instant::now();
tracing::info!(signal = signal.name(), "stopping");

tokio::select! {
    () = async { /* finish what is open */ } => {}
    signal = forced(&mut signals, (began, sender), |_| tracing::info!("already stopping")) => {
        std::process::exit(signal.exit_code());
    }
}
# Ok(())
# }
```

How long a stop may take and what it finishes is each program's own.
