//! Notices a replication connection that died without a word.
//!
//! A connection a middlebox dropped, or whose server froze, delivers no event
//! and no error, so waiting on it looks the same as a database with nothing to
//! say. Postgres offers the difference: a walsender that has heard nothing for
//! half its `wal_sender_timeout` pings the client. The session therefore asks
//! for a short timeout ([`ping_setting`]) and the client sends nothing while
//! it has nothing new to report, so a live connection always speaks within
//! half of [`SILENT_AFTER`], and [`Attentive`] ends the stream once nothing
//! arrived for all of it.
//!
//! ```text
//! last event or report ──── 15 s ──── server pings ──── 15 s ──── silent
//! ```
//!
//! The same timeout makes the server end a walsender whose client vanished,
//! which frees the slot for the next connection just as fast.

use std::future::Future;
use std::io;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use pgwire_replication::{FeedbackObserver, Lsn, PgWireError, ReplicationEvent};
use tokio::time::{Instant, sleep_until};

use super::stream::Replication;

/// How long a connection stays quiet before it counts as dead: the server's
/// `wal_sender_timeout` for the session, so two of its pings. Half of
/// Postgres's default, which keeps noticing under half a minute and still
/// leaves fifteen seconds for a ping to cross a slow link.
pub(super) const SILENT_AFTER: Duration = Duration::from_secs(30);

/// The session setting that makes the server ping every half of
/// [`SILENT_AFTER`], whatever the server or role sets.
pub(super) fn ping_setting() -> String {
    format!("SET wal_sender_timeout = '{}s'", SILENT_AFTER.as_secs())
}

/// When the client last told the server a new position. Each report puts off
/// the server's next ping, so the quiet is measured from there.
#[derive(Debug, Clone, Default)]
pub(super) struct LastReport(Arc<Mutex<Option<Instant>>>);

impl LastReport {
    /// What the replication client calls after each such report.
    pub(super) fn observer(&self) -> FeedbackObserver {
        let last = self.clone();
        FeedbackObserver::new(move |_| last.made())
    }

    fn made(&self) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(Instant::now());
    }

    fn at(&self) -> Option<Instant> {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A replication connection whose [`recv`](Replication::recv) fails once the
/// server has been silent for [`SILENT_AFTER`].
pub(super) struct Attentive<C> {
    client: C,
    heard: Instant,
    reports: LastReport,
}

impl<C> Attentive<C> {
    /// `client`, which just started streaming and whose reports `reports`
    /// records.
    pub(super) fn new(client: C, reports: LastReport) -> Self {
        Self {
            client,
            heard: Instant::now(),
            reports,
        }
    }

    fn silent_at(&self) -> Instant {
        self.reports
            .at()
            .max(Some(self.heard))
            .unwrap_or(self.heard)
            + SILENT_AFTER
    }
}

impl<C: Replication> Replication for Attentive<C> {
    /// Cancel-safe as the client's own `recv` is: what was heard is kept on
    /// `self`. Events queued while nobody polled count as heard when they are
    /// taken, so a stream the engine left alone for a while is not silent.
    async fn recv(&mut self) -> Result<Option<ReplicationEvent>, PgWireError> {
        loop {
            let silent_at = self.silent_at();
            tokio::select! {
                biased;
                received = self.client.recv() => {
                    self.heard = Instant::now();
                    return received;
                }
                // A report made while this waited moves the deadline.
                () = sleep_until(silent_at) => if self.silent_at() <= Instant::now() {
                    return Err(PgWireError::from(io::Error::new(
                        io::ErrorKind::TimedOut,
                        format!(
                            "the replication stream went silent: Postgres sent nothing for \
                             {SILENT_AFTER:?}, not even the ping it owes a quiet connection"
                        ),
                    )));
                }
            }
        }
    }

    fn update_applied_lsn(&self, lsn: Lsn) {
        self.client.update_applied_lsn(lsn);
    }

    fn close(&mut self, report: Option<Lsn>) -> impl Future<Output = bool> + Send {
        self.client.close(report)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::collections::VecDeque;

    use super::*;

    /// A connection that delivers a ping at each of `pings`, then nothing.
    struct Pinging {
        pings: VecDeque<Instant>,
    }

    impl Replication for Pinging {
        async fn recv(&mut self) -> Result<Option<ReplicationEvent>, PgWireError> {
            let Some(at) = self.pings.front().copied() else {
                return std::future::pending().await;
            };
            sleep_until(at).await;
            self.pings.pop_front();
            Ok(Some(ReplicationEvent::KeepAlive {
                wal_end: Lsn::ZERO,
                reply_requested: true,
                server_time_micros: 0,
            }))
        }

        fn update_applied_lsn(&self, _: Lsn) {}
    }

    fn pinging(after: &[u64], reports: &LastReport) -> Attentive<Pinging> {
        let now = Instant::now();
        let pings = after
            .iter()
            .map(|seconds| now + Duration::from_secs(*seconds))
            .collect();
        Attentive::new(Pinging { pings }, reports.clone())
    }

    #[tokio::test(start_paused = true)]
    async fn a_quiet_connection_that_pings_is_never_silent() {
        let started = Instant::now();
        let mut connection = pinging(&[15, 30, 45, 60, 75], &LastReport::default());

        for _ in 0..5 {
            connection.recv().await.unwrap();
        }

        assert_eq!(started.elapsed(), Duration::from_secs(75));
    }

    #[tokio::test(start_paused = true)]
    async fn a_connection_that_stops_pinging_fails_after_the_silence() {
        let started = Instant::now();
        let mut connection = pinging(&[15], &LastReport::default());
        connection.recv().await.unwrap();

        let error = connection.recv().await.unwrap_err();

        assert!(error.to_string().contains("went silent"), "{error}");
        assert!(error.is_transient());
        assert_eq!(started.elapsed(), Duration::from_secs(15) + SILENT_AFTER);
    }

    #[tokio::test(start_paused = true)]
    async fn a_report_puts_the_silence_off_as_it_puts_off_the_servers_ping() {
        let started = Instant::now();
        let reports = LastReport::default();
        let mut connection = pinging(&[], &reports);

        let reporting = async {
            tokio::time::sleep(Duration::from_secs(20)).await;
            reports.made();
        };
        let (received, ()) = tokio::join!(connection.recv(), reporting);

        received.unwrap_err();
        assert_eq!(started.elapsed(), Duration::from_secs(20) + SILENT_AFTER);
    }

    #[tokio::test(start_paused = true)]
    async fn a_wait_dropped_and_taken_up_again_keeps_its_deadline() {
        let started = Instant::now();
        let mut connection = pinging(&[], &LastReport::default());

        let mut dropped = 0;
        let error = loop {
            match tokio::time::timeout(Duration::from_secs(7), connection.recv()).await {
                Ok(received) => break received.unwrap_err(),
                Err(_) => dropped += 1,
            }
        };

        assert!(error.to_string().contains("went silent"), "{error}");
        assert_eq!(dropped, 4);
        assert_eq!(started.elapsed(), SILENT_AFTER);
    }

    #[tokio::test(start_paused = true)]
    async fn events_queued_while_nobody_polled_count_as_heard() {
        let mut connection = pinging(&[15, 30, 45], &LastReport::default());
        tokio::time::sleep(Duration::from_secs(300)).await;

        for _ in 0..3 {
            connection.recv().await.unwrap();
        }
    }

    #[test]
    fn the_server_is_asked_to_ping_twice_within_the_silence() {
        assert_eq!(ping_setting(), "SET wal_sender_timeout = '30s'");
    }
}
