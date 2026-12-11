#![doc = include_str!("../README.md")]

use std::collections::VecDeque;
use std::time::Duration;

/// A signal flusso stops on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopSignal {
    /// `SIGINT`: Ctrl-C.
    Interrupt,
    /// `SIGTERM`.
    Terminate,
    /// `SIGHUP`: the terminal closed.
    Hangup,
}

impl StopSignal {
    /// The signal's name, as `kill -l` lists it.
    pub fn name(self) -> &'static str {
        match self {
            Self::Interrupt => "SIGINT",
            Self::Terminate => "SIGTERM",
            Self::Hangup => "SIGHUP",
        }
    }

    /// The shell's code for a process ended by this signal (`128 + n`).
    pub fn exit_code(self) -> i32 {
        128 + match self {
            Self::Hangup => 1,
            Self::Interrupt => 2,
            Self::Terminate => 15,
        }
    }
}

/// Who sent a stop signal, when the platform says: the sending process's
/// id, `0` for a sender outside this pid namespace (`docker stop`, a
/// Kubernetes termination), or `-1` for the kernel (a terminal's Ctrl-C
/// or hang-up). `None` when it can't be known.
///
/// The process, not its user: a user signalling a process group that holds
/// both a forwarding task runner and flusso reaches flusso twice at once,
/// once from their shell and once from the runner, both as that user. Those
/// are two senders, one request.
pub type Sender = Option<i64>;

/// The [`Sender`] of a signal the kernel raised.
#[cfg(unix)]
const KERNEL: i64 = -1;

/// How close two signals from one sender must be to force the exit: a
/// person pressing Ctrl-C twice. A stop loop re-sending `SIGTERM` every
/// second is slower and never forces.
const SAME_SENDER_WINDOW: Duration = Duration::from_millis(500);

/// How many stop signals inside [`BURST_WINDOW`] force the exit, whoever
/// sent them: the rule where senders are unknown, and the way to force with
/// `/bin/kill` or `pkill`, a new process each time. One Ctrl-C under a
/// forwarding task runner is two signals, so it takes three.
const BURST: usize = 3;

/// The window [`BURST`] signals must fall in.
const BURST_WINDOW: Duration = Duration::from_secs(1);

/// What a stop signal after the first means.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verdict {
    /// The same request again: the drain carries on.
    Repeat,
    /// Exit now.
    Forced,
}

/// The stop signals seen so far, to tell a repeat from a request to force.
///
/// The same known sender twice inside [`SAME_SENDER_WINDOW`] forces, and so
/// do [`BURST`] signals inside [`BURST_WINDOW`] from anyone. Two signals from
/// different senders are one request (a terminal's Ctrl-C and a task
/// runner's forwarded copy).
#[derive(Debug)]
struct Repeats {
    seen: VecDeque<(tokio::time::Instant, Sender)>,
}

impl Repeats {
    /// After the first stop signal, at `at` from `sender`.
    fn new(at: tokio::time::Instant, sender: Sender) -> Self {
        Self {
            seen: VecDeque::from([(at, sender)]),
        }
    }

    /// Another stop signal, at `at` from `sender`.
    fn record(&mut self, at: tokio::time::Instant, sender: Sender) -> Verdict {
        while self
            .seen
            .front()
            .is_some_and(|(seen, _)| at.saturating_duration_since(*seen) > BURST_WINDOW)
        {
            self.seen.pop_front();
        }
        let same_sender = sender.is_some_and(|sender| {
            self.seen.iter().any(|(seen, from)| {
                *from == Some(sender) && at.saturating_duration_since(*seen) <= SAME_SENDER_WINDOW
            })
        });
        let forced = same_sender || self.seen.len() + 1 >= BURST;
        self.seen.push_back((at, sender));
        if forced {
            Verdict::Forced
        } else {
            Verdict::Repeat
        }
    }
}

/// The process's stop signals, caught from [`install`](Signals::install) on,
/// each with its [`Sender`].
///
/// On Unix they are read with `signal-hook`'s origin-carrying iterator on a
/// thread of their own (tokio's signals don't say who sent one) and handed
/// over a channel. The kernel keeps one pending signal of a kind, so two of
/// a kind sent at the same instant can arrive as one, from either sender.
#[derive(Debug)]
pub struct Signals {
    received: tokio::sync::mpsc::UnboundedReceiver<(StopSignal, Sender)>,
    #[cfg(unix)]
    handle: signal_hook::iterator::Handle,
}

#[cfg(unix)]
impl Drop for Signals {
    fn drop(&mut self) {
        self.handle.close();
    }
}

#[cfg(unix)]
/// Whether flusso should catch `SIGHUP` as a stop. Not when it started with
/// `SIGHUP` ignored (`nohup`, `trap '' HUP`): catching it would replace the
/// ignore, and a run meant to outlive its terminal would stop with it. Linux
/// reports the ignored set in `/proc/self/status` (`SigIgn`); where that
/// can't be read (macOS has no `/proc`), `SIGHUP` keeps its default action,
/// which ends the process, as before 0.18, and `nohup` keeps working.
fn catch_hangup() -> bool {
    match std::fs::read_to_string("/proc/self/status") {
        Ok(status) => !hangup_ignored(&status),
        Err(_) => false,
    }
}

#[cfg(unix)]
/// Whether a `/proc/<pid>/status` text lists `SIGHUP` (signal 1, the lowest
/// bit of the hex `SigIgn` mask) as ignored.
fn hangup_ignored(status: &str) -> bool {
    status
        .lines()
        .find_map(|line| line.strip_prefix("SigIgn:"))
        .and_then(|mask| u64::from_str_radix(mask.trim(), 16).ok())
        .is_some_and(|mask| mask & 1 == 1)
}

impl Signals {
    /// Catch the stop signals. Until this runs, each one ends the process
    /// the default way, at once.
    ///
    /// # Errors
    ///
    /// When the system refuses to hand the signals over.
    pub fn install() -> anyhow::Result<Self> {
        let (sent, received) = tokio::sync::mpsc::unbounded_channel();
        #[cfg(unix)]
        {
            use anyhow::Context;
            use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
            use signal_hook::iterator::SignalsInfo;
            use signal_hook::iterator::exfiltrator::WithOrigin;

            let mut kinds = vec![SIGINT, SIGTERM];
            if catch_hangup() {
                kinds.push(SIGHUP);
            } else {
                tracing::debug!("SIGHUP is ignored or can't be checked; leaving it alone");
            }
            let mut signals =
                SignalsInfo::<WithOrigin>::new(kinds).context("catching the stop signals")?;
            let handle = signals.handle();
            std::thread::Builder::new()
                .name("flusso-signals".to_owned())
                .spawn(move || {
                    for origin in signals.forever() {
                        let signal = match origin.signal {
                            SIGHUP => StopSignal::Hangup,
                            SIGINT => StopSignal::Interrupt,
                            _ => StopSignal::Terminate,
                        };
                        if sent.send((signal, sender_of(&origin))).is_err() {
                            return;
                        }
                    }
                })
                .context("starting the signal thread")?;
            Ok(Self { received, handle })
        }
        #[cfg(windows)]
        {
            use anyhow::Context;
            use tokio::signal::windows::{ctrl_break, ctrl_c, ctrl_close, ctrl_shutdown};

            let mut interrupt = ctrl_c().context("catching Ctrl-C")?;
            let mut interrupt_break = ctrl_break().context("catching Ctrl-Break")?;
            let mut close = ctrl_close().context("catching the console closing")?;
            let mut shutdown = ctrl_shutdown().context("catching the system shutting down")?;
            tokio::spawn(async move {
                loop {
                    let signal = tokio::select! {
                        Some(()) = interrupt.recv() => StopSignal::Interrupt,
                        Some(()) = interrupt_break.recv() => StopSignal::Interrupt,
                        Some(()) = close.recv() => StopSignal::Hangup,
                        Some(()) = shutdown.recv() => StopSignal::Terminate,
                        else => return,
                    };
                    if sent.send((signal, None)).is_err() {
                        return;
                    }
                }
            });
            Ok(Self { received })
        }
        #[cfg(not(any(unix, windows)))]
        {
            tokio::spawn(async move {
                while tokio::signal::ctrl_c().await.is_ok() {
                    if sent.send((StopSignal::Interrupt, None)).is_err() {
                        return;
                    }
                }
            });
            Ok(Self { received })
        }
    }

    /// The next stop signal and who sent it.
    pub async fn next(&mut self) -> (StopSignal, Sender) {
        match self.received.recv().await {
            Some(received) => received,
            None => std::future::pending().await,
        }
    }
}

/// Who sent a signal (see [`Sender`]). macOS fills in no `si_code`, and
/// `signal-hook` reports a sender with pid and uid `0` there as none (a
/// terminal's Ctrl-C): only the three-rapid rule applies to that signal.
#[cfg(unix)]
fn sender_of(origin: &signal_hook::low_level::siginfo::Origin) -> Sender {
    match (origin.process, origin.cause) {
        (Some(process), _) => Some(i64::from(process.pid)),
        (None, signal_hook::low_level::siginfo::Cause::Kernel) => Some(KERNEL),
        (None, _) => None,
    }
}

/// The stop signal that forces the exit, by `Repeats`: `first` is when and
/// from whom the stop came (no sender: it wasn't a signal). Every other
/// repeat is handed to `repeated`, to tell the sender the stop goes on.
pub async fn forced(
    signals: &mut Signals,
    first: (tokio::time::Instant, Sender),
    mut repeated: impl FnMut(StopSignal),
) -> StopSignal {
    let mut repeats = Repeats::new(first.0, first.1);
    loop {
        let (signal, sender) = signals.next().await;
        tracing::debug!(
            signal = signal.name(),
            ?sender,
            rule = if sender.is_some() {
                "same sender twice within 500 ms"
            } else {
                "three within 1 s"
            },
            "stop signal during a stop"
        );
        match repeats.record(tokio::time::Instant::now(), sender) {
            Verdict::Forced => return signal,
            Verdict::Repeat => repeated(signal),
        }
    }
}

#[cfg(test)]
mod tests;
