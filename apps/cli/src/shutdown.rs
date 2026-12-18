//! How `flusso run` stops: the signals it honours, the parent it may follow,
//! and the deadline on the stop (issue #371).
//!
//! - **What stops it.** `SIGINT`, `SIGTERM` and `SIGHUP` ([`Signals`], of the
//!   `stop_signals` crate), and,
//!   with `--exit-with-parent`, the parent process exiting ([`parent_exited`]).
//!   [`requested`] resolves on the first of them.
//! - **What a stop does.** A graceful drain, owned by the daemon: nothing new
//!   is read, the batch in flight is published, every sink flushes and
//!   acknowledges its lane, the final position is confirmed to the source and
//!   the replication stream closed. Then the HTTP surfaces close and telemetry
//!   is flushed. The whole of it runs under [`within`]: a deadline, and a
//!   forced exit ([`stop_signals::forced`]: the same sender twice within 500 ms,
//!   or any three signals within 1 s). At-least-once delivery makes giving up safe:
//!   whatever was not acknowledged is read again on the next start.
//!
//! ```text
//! first signal ─▶ drain the pipeline ─▶ close HTTP ─▶ flush telemetry ─▶ exit 0
//!                 └──────────── at most --shutdown-timeout-secs ─────┘
//!                     deadline passed ─▶ log the step and the sinks ─▶ cancel ─▶ exit 1
//!                     forced          ─▶ exit 128 + n, at once
//! ```
//!
//! - **What giving up leaves on the source.** Postgres keeps running a query
//!   whose client is gone until it next writes to the socket, holding its
//!   snapshot and `xmin`. So a stop that gives up at its deadline, or a
//!   `--shutdown-timeout-secs 0` stop, closes the source's SQL pools, so no
//!   statement starts on them again, and asks the server to cancel every
//!   statement still running on them ([`cancel_source_queries`]), all at
//!   once, waiting at most [`CANCEL_WITHIN`]. A forced exit cancels nothing: it was asked for at
//!   once. The replication stream needs nothing: its walsender ends when it
//!   next writes to the closed socket.

use std::future::Future;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use source_postgres::SourceHealth;
use stop_signals::{Sender, Signals, StopSignal};

/// How long a stop may take when `--shutdown-timeout-secs` isn't given. A
/// supervisor's grace period must be longer (the Helm chart sets 45 s).
pub(crate) const DEFAULT_TIMEOUT_SECS: u64 = 30;

/// The step of a stop that lands what is in flight.
pub(crate) const DRAINING: &str = "draining the pipeline";

/// The most closing the HTTP surfaces, or flushing telemetry, may take of
/// what is left of the deadline. Neither is the data path: giving up on one
/// is logged and the stop still ends with exit 0.
pub(crate) const SIDE_STEP: Duration = Duration::from_secs(5);

/// How long a stop that gives up waits for its cancel requests to reach the
/// source: one round trip to a server that answers, short beside the deadline
/// a supervisor allows past `--shutdown-timeout-secs`.
pub(crate) const CANCEL_WITHIN: Duration = Duration::from_millis(500);

/// How often `--exit-with-parent` checks the parent process.
const PARENT_POLL: Duration = Duration::from_millis(500);

/// Why the run is stopping.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Cause {
    Signal(StopSignal, Sender),
    /// `--exit-with-parent`: the process that started flusso is gone.
    ParentExited {
        parent: u32,
    },
}

/// The first stop: a signal, or the exit of `parent` (the pid
/// [`parent`] returned when flusso started) when one is followed.
pub(crate) async fn requested(signals: &mut Signals, parent: Option<u32>) -> Cause {
    let exited = async {
        match parent {
            Some(parent) => parent_exited(parent, PARENT_POLL).await,
            None => std::future::pending().await,
        }
    };
    tokio::select! {
        (signal, sender) = signals.next() => Cause::Signal(signal, sender),
        parent = exited => Cause::ParentExited { parent },
    }
}

/// flusso's parent process, to follow with `--exit-with-parent`. `None` where
/// there is nothing to follow: a parent that is already `init` (a
/// container's PID 1 has none), or a platform without `getppid`.
pub(crate) fn parent() -> Option<u32> {
    #[cfg(unix)]
    {
        let parent = std::os::unix::process::parent_id();
        if parent > 1 {
            return Some(parent);
        }
        tracing::info!(
            parent,
            "--exit-with-parent: flusso was started by init, so there is no parent to follow"
        );
        None
    }
    #[cfg(not(unix))]
    {
        tracing::warn!("--exit-with-parent is not supported on this platform; ignoring it");
        None
    }
}

/// Resolves with `parent` once flusso's parent process is no longer it: the
/// process that started flusso exited and flusso was re-parented.
pub(crate) async fn parent_exited(parent: u32, poll: Duration) -> u32 {
    let mut tick = tokio::time::interval(poll);
    loop {
        tick.tick().await;
        if current_parent() != Some(parent) {
            return parent;
        }
    }
}

fn current_parent() -> Option<u32> {
    #[cfg(unix)]
    {
        Some(std::os::unix::process::parent_id())
    }
    #[cfg(not(unix))]
    {
        None
    }
}

/// The step a stop is on, for the line that says what it gave up on.
#[derive(Debug, Clone)]
pub(crate) struct Progress(Arc<Mutex<&'static str>>);

impl Default for Progress {
    fn default() -> Self {
        Self(Arc::new(Mutex::new("stopping the deployment")))
    }
}

impl Progress {
    pub(crate) fn set(&self, step: &'static str) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = step;
    }

    pub(crate) fn current(&self) -> &'static str {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// How a bounded stop ended.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Drained<T> {
    /// Everything finished in time.
    Done(T),
    /// The deadline passed during `step`.
    TimedOut { step: &'static str },
    /// Another stop signal arrived first.
    Forced(StopSignal),
}

/// Run `step`, giving up after [`SIDE_STEP`] or just before `deadline`,
/// whichever is sooner; `false` when it was given up on. Ending before the
/// deadline keeps a side step from turning a finished drain into exit 1.
pub(crate) async fn side_step(
    deadline: tokio::time::Instant,
    step: impl Future<Output = ()>,
) -> bool {
    let before_deadline = deadline
        .checked_sub(Duration::from_millis(100))
        .unwrap_or(deadline);
    let until = before_deadline.min(tokio::time::Instant::now() + SIDE_STEP);
    tokio::time::timeout_at(until, step).await.is_ok()
}

/// Close the source's SQL pools, so no statement starts on them again, then
/// ask the source to cancel every statement still running on them, waiting at
/// most [`CANCEL_WITHIN`], and say how many when one was. Nothing when the
/// source was never built.
pub(crate) async fn cancel_source_queries(health: Option<SourceHealth>) {
    let Some(health) = health else {
        return;
    };
    let cancelled = health.close(CANCEL_WITHIN).await;
    if cancelled.running == 0 {
        return;
    }
    tracing::info!(
        running = cancelled.running,
        sent = cancelled.sent,
        "asked the source to cancel {} of {} queries still running",
        cancelled.sent,
        cancelled.running,
    );
}

/// Lets a message through at most once a second.
#[derive(Debug, Default)]
pub(crate) struct Throttle {
    last: Option<tokio::time::Instant>,
}

impl Throttle {
    /// Whether to show the message now.
    pub(crate) fn allow(&mut self, at: tokio::time::Instant) -> bool {
        let allowed = self
            .last
            .is_none_or(|last| at.saturating_duration_since(last) >= Duration::from_secs(1));
        if allowed {
            self.last = Some(at);
        }
        allowed
    }
}

/// Run `drain` for at most `timeout`, or until `interrupt` (the next signal)
/// resolves, whichever comes first.
pub(crate) async fn within<T>(
    timeout: Duration,
    progress: &Progress,
    interrupt: impl Future<Output = StopSignal>,
    drain: impl Future<Output = T>,
) -> Drained<T> {
    tokio::select! {
        // Finished work wins a tie with the deadline or a signal.
        biased;
        done = drain => Drained::Done(done),
        () = tokio::time::sleep(timeout) => Drained::TimedOut { step: progress.current() },
        signal = interrupt => Drained::Forced(signal),
    }
}

/// The sinks a drain cut short was still waiting on, for the log line:
/// `primary: 120 changes in flight, failed`, and each lane of it that is not
/// written: `primary: 3 changes in flight, lane users blocked since
/// 2026-11-19T12:03:11Z (blocked: index [users] blocked by: …)`. Empty when
/// every sink is done.
pub(crate) fn unfinished_sinks(status: &daemon::StatusSnapshot) -> String {
    status
        .sinks
        .iter()
        .filter_map(|(name, sink)| {
            let failed = sink.phase == daemon::SinkPhase::Failed;
            let lanes: Vec<String> = sink
                .lanes
                .iter()
                .filter_map(|(index, lane)| lane_note(index, lane))
                .collect();
            (sink.changes_in_flight > 0 || failed || !lanes.is_empty()).then(|| {
                let mut said = format!("{name}: {} changes in flight", sink.changes_in_flight);
                if failed {
                    said.push_str(", failed");
                }
                for lane in lanes {
                    said.push_str(", ");
                    said.push_str(&lane);
                }
                said
            })
        })
        .collect::<Vec<_>>()
        .join("; ")
}

/// The indexes a stop cut short leaves documents read and not built on, for
/// the log line: `orders: 1200 documents read and not built`. Empty when
/// every document read was built (ADR 0012 stage 8a, O3).
pub(crate) fn unbuilt_indexes(waiting: &[(kernel::IndexName, usize)]) -> String {
    waiting
        .iter()
        .map(|(index, count)| format!("{index}: {count} documents read and not built"))
        .collect::<Vec<_>>()
        .join("; ")
}

/// `lane users refused since … (refused: id 42 …)` for a lane that is not
/// written; `None` for an open one.
fn lane_note(index: &str, lane: &daemon::LaneSnapshot) -> Option<String> {
    if lane.health == daemon::LaneHealthState::Open {
        return None;
    }
    let mut note = format!("lane {index} {}", lane.health.name());
    if let Some(since) = &lane.parked_since {
        note.push_str(&format!(" since {since}"));
    }
    if let Some(reason) = &lane.reason {
        note.push_str(&format!(" ({reason})"));
    }
    Some(note)
}

#[cfg(test)]
mod tests;
