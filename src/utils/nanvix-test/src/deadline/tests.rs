// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use ::tokio::{
    runtime::Builder,
    time::timeout,
};

/// Time limit that expires during a test.
const SHORT_TIME_LIMIT: Duration = Duration::from_millis(50);
/// Upper bound on the time that an expired deadline takes to cancel its test.
const CANCEL_TIMEOUT: Duration = Duration::from_secs(10);

/// Runs `future` to completion on a fresh Tokio runtime.
fn block_on<F: Future>(future: F) -> F::Output {
    Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("failed to build tokio runtime")
        .block_on(future)
}

#[test]
fn expired_deadline_cancels_the_test_and_reports_a_timeout() {
    block_on(async {
        let run_token: CancellationToken = CancellationToken::new();
        let deadline: TestDeadline = TestDeadline::start(&run_token, SHORT_TIME_LIMIT);

        timeout(CANCEL_TIMEOUT, deadline.token().cancelled())
            .await
            .expect("the deadline did not cancel the test");

        assert!(!run_token.is_cancelled(), "the deadline of a test cancelled the run");
        assert!(
            matches!(deadline.outcome(Err(::anyhow::anyhow!("cancelled"))), TestOutcome::TimedOut),
            "a test that failed after its deadline did not time out"
        );
        assert!(
            matches!(deadline.outcome(Ok(())), TestOutcome::Passed),
            "a test that passed right at its deadline did not pass"
        );
    });
}

#[test]
fn cancelled_run_is_not_a_timeout_even_if_its_test_stops_after_the_deadline() {
    block_on(async {
        let run_token: CancellationToken = CancellationToken::new();
        let deadline: TestDeadline = TestDeadline::start(&run_token, SHORT_TIME_LIMIT);

        run_token.cancel();
        assert!(deadline.token().is_cancelled(), "cancelling the run did not cancel its test");
        // The executor of the test takes longer than the time limit to stop it.
        sleep(SHORT_TIME_LIMIT * 4).await;

        assert!(
            matches!(deadline.outcome(Err(::anyhow::anyhow!("cancelled"))), TestOutcome::Failed(_)),
            "a cancelled run was reported as a timeout"
        );
    });
}
