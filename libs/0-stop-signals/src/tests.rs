use super::StopSignal;

#[test]
fn a_signal_exits_with_the_shells_code_for_it() {
    assert_eq!(StopSignal::Hangup.exit_code(), 129);
    assert_eq!(StopSignal::Interrupt.exit_code(), 130);
    assert_eq!(StopSignal::Terminate.exit_code(), 143);
}

#[cfg(unix)]
#[test]
fn hangup_is_left_alone_when_the_process_started_with_it_ignored() {
    let status = |mask: &str| {
        format!("Name:\tflusso\nSigBlk:\t0000000000000000\nSigIgn:\t{mask}\nSigCgt:\t0\n")
    };

    assert!(
        super::hangup_ignored(&status("0000000000001001")),
        "nohup: SIGHUP and SIGPIPE ignored"
    );
    assert!(
        !super::hangup_ignored(&status("0000000000001000")),
        "only SIGPIPE ignored"
    );
    assert!(
        !super::hangup_ignored("Name:\tflusso\n"),
        "no mask: not ignored"
    );
}

mod repeats {
    use std::time::Duration;

    use tokio::time::Instant;

    use super::super::{Repeats, Verdict};

    /// Feed `signals` (offset from the first, sender) after a first signal
    /// at 0 from `first`; the verdict of each.
    fn verdicts(first: Option<i64>, signals: &[(u64, Option<i64>)]) -> Vec<Verdict> {
        let start = Instant::now();
        let mut repeats = Repeats::new(start, first);
        signals
            .iter()
            .map(|(ms, sender)| repeats.record(start + Duration::from_millis(*ms), *sender))
            .collect()
    }

    const KERNEL: Option<i64> = Some(-1);
    const RUNNER: Option<i64> = Some(4242);
    const UNKNOWN: Option<i64> = None;
    use Verdict::{Forced, Repeat};

    #[test]
    fn one_press_under_a_forwarding_runner_is_one_request_however_late_the_copy() {
        for ms in [0, 1, 20, 300, 900] {
            assert_eq!(
                verdicts(KERNEL, &[(ms, RUNNER)]),
                vec![Repeat],
                "copy {ms} ms late"
            );
            assert_eq!(verdicts(RUNNER, &[(ms, KERNEL)]), vec![Repeat]);
        }
    }

    #[test]
    fn the_same_sender_twice_quickly_forces() {
        assert_eq!(
            verdicts(KERNEL, &[(150, KERNEL)]),
            vec![Forced],
            "two presses, run directly"
        );
        assert_eq!(
            verdicts(KERNEL, &[(5, RUNNER), (150, KERNEL)]),
            vec![Repeat, Forced],
            "two presses under a runner"
        );
        assert_eq!(
            verdicts(KERNEL, &[(150, RUNNER), (155, RUNNER)]),
            vec![Repeat, Forced],
            "the terminal's second signal coalesced away: the runner's copies repeat"
        );
    }

    #[test]
    fn the_same_sender_again_after_the_window_never_forces() {
        let loop_every_second: Vec<_> = (1..=10).map(|n| (n * 1_000, RUNNER)).collect();
        assert!(
            verdicts(RUNNER, &loop_every_second)
                .iter()
                .all(|v| *v == Repeat)
        );
        assert_eq!(verdicts(KERNEL, &[(600, KERNEL)]), vec![Repeat]);
    }

    #[test]
    fn two_senders_are_one_request() {
        assert_eq!(
            verdicts(Some(0), &[(10, KERNEL)]),
            vec![Repeat],
            "a SIGTERM from docker stop, then Ctrl-C"
        );
        assert_eq!(
            verdicts(Some(9001), &[(0, RUNNER)]),
            vec![Repeat],
            "a user's kill on the process group, and the runner's forwarded copy"
        );
    }

    #[test]
    fn three_from_three_senders_inside_a_second_force() {
        assert_eq!(
            verdicts(Some(11), &[(100, Some(12)), (200, Some(13))]),
            vec![Repeat, Forced],
            "/bin/kill three times"
        );
        assert_eq!(
            verdicts(Some(11), &[(600, Some(12)), (1_200, Some(13))]),
            vec![Repeat, Repeat],
        );
    }

    #[test]
    fn without_senders_three_inside_a_second_force_and_two_never_do() {
        for ms in [0, 1, 20, 500, 999] {
            assert_eq!(
                verdicts(UNKNOWN, &[(ms, UNKNOWN)]),
                vec![Repeat],
                "two, {ms} ms apart"
            );
        }
        assert_eq!(
            verdicts(UNKNOWN, &[(300, UNKNOWN), (600, UNKNOWN)]),
            vec![Repeat, Forced]
        );
        assert_eq!(
            verdicts(
                UNKNOWN,
                &[(600, UNKNOWN), (1_200, UNKNOWN), (1_800, UNKNOWN)]
            ),
            vec![Repeat, Repeat, Repeat],
            "spread wider than the window"
        );
        let slow: Vec<_> = (1..=5).map(|n| (n * 2_000, UNKNOWN)).collect();
        assert!(verdicts(UNKNOWN, &slow).iter().all(|v| *v == Repeat));
    }

    #[test]
    fn a_burst_late_in_a_long_drain_still_forces() {
        assert_eq!(
            verdicts(
                UNKNOWN,
                &[(20_000, UNKNOWN), (20_100, UNKNOWN), (20_200, UNKNOWN)]
            ),
            vec![Repeat, Repeat, Forced]
        );
        assert_eq!(
            verdicts(KERNEL, &[(20_000, KERNEL), (20_150, KERNEL)]),
            vec![Repeat, Forced]
        );
    }
}
