// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use ::anyhow::Result;
use ::std::{
    sync::{
        Arc,
        atomic::{
            AtomicBool,
            Ordering,
        },
    },
    time::Duration,
};
use ::tokio::{
    task::JoinHandle,
    time::sleep,
};
use ::tokio_util::sync::CancellationToken;

//==================================================================================================
// Structures
//==================================================================================================

///
/// # Description
///
/// Outcome of a test that ran.
///
pub(crate) enum TestOutcome {
    /// The test passed.
    Passed,
    /// The test failed, with the error that it reported.
    Failed(::anyhow::Error),
    /// The test ran out of time, and its executor stopped it.
    TimedOut,
}

///
/// # Description
///
/// Error of a test that its time limit does not make a timeout, which its executor may still be
/// stopping once the limit expires: the test failed before the limit expired, or in its teardown,
/// which the limit does not cover. [`TestDeadline::outcome()`] reports it as a failure. It reads as
/// the error that it holds.
///
#[derive(Debug)]
pub(crate) struct DeadlineExempt(pub(crate) ::anyhow::Error);

impl ::std::fmt::Display for DeadlineExempt {
    fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        ::std::fmt::Display::fmt(&self.0, formatter)
    }
}

impl ::std::error::Error for DeadlineExempt {
    fn source(&self) -> Option<&(dyn ::std::error::Error + 'static)> {
        self.0.source()
    }
}

///
/// # Description
///
/// Time limit of a running test.
///
/// The deadline hands a cancellation token to the executor of the test, and cancels it once the
/// time limit expires. The executor then stops the test as it does when the run is cancelled: it
/// drops the test, which stops and reaps the Nanvix Daemon of the test, and with it the User VM.
///
pub(crate) struct TestDeadline {
    /// Token of the test, cancelled once the time limit expires or the run is cancelled.
    token: CancellationToken,
    /// Flag set once the time limit expires.
    expired: Arc<AtomicBool>,
    /// Task that cancels the token once the time limit expires.
    timer: JoinHandle<()>,
}

impl TestDeadline {
    ///
    /// # Description
    ///
    /// Starts the time limit of a test.
    ///
    /// # Parameters
    ///
    /// - `run_token`: Token of the run, whose cancellation also cancels the test.
    /// - `time_limit`: Maximum time that the test may take.
    ///
    /// # Return Value
    ///
    /// Returns the deadline of the test, which stops counting once dropped, or once the run is
    /// cancelled.
    ///
    pub(crate) fn start(run_token: &CancellationToken, time_limit: Duration) -> Self {
        let token: CancellationToken = run_token.child_token();
        let expired: Arc<AtomicBool> = Arc::new(AtomicBool::new(false));
        let timer_run_token: CancellationToken = run_token.clone();
        let (timer_token, timer_expired): (CancellationToken, Arc<AtomicBool>) =
            (token.clone(), Arc::clone(&expired));
        let timer: JoinHandle<()> = ::tokio::spawn(async move {
            // A test of a cancelled run may take longer than its time limit to stop, and must not
            // be reported as timed out then.
            if timer_run_token
                .run_until_cancelled(sleep(time_limit))
                .await
                .is_some()
            {
                // Set the flag first, so that the cancellation is told apart from that of the run.
                timer_expired.store(true, Ordering::SeqCst);
                timer_token.cancel();
            }
        });
        Self {
            token,
            expired,
            timer,
        }
    }

    ///
    /// # Description
    ///
    /// Returns the cancellation token that the executor of the test must honor.
    ///
    /// # Return Value
    ///
    /// Returns a clone of the token of the test.
    ///
    pub(crate) fn token(&self) -> CancellationToken {
        self.token.clone()
    }

    ///
    /// # Description
    ///
    /// Classifies the result that the executor of the test returned.
    ///
    /// # Parameters
    ///
    /// - `result`: Result of the test.
    ///
    /// # Return Value
    ///
    /// Returns [`TestOutcome::TimedOut`] when the test failed after its time limit expired, which
    /// makes its executor stop it, unless its error is exempt from the limit ([`DeadlineExempt`]),
    /// and the result of the test otherwise.
    ///
    pub(crate) fn outcome(&self, result: Result<()>) -> TestOutcome {
        match result {
            Ok(()) => TestOutcome::Passed,
            Err(error) if self.expired.load(Ordering::SeqCst) && !error.is::<DeadlineExempt>() => {
                TestOutcome::TimedOut
            },
            Err(error) => TestOutcome::Failed(error),
        }
    }
}

impl Drop for TestDeadline {
    ///
    /// # Description
    ///
    /// Stops counting the time of the test, so that the deadline of a test that ended never
    /// expires.
    ///
    fn drop(&mut self) {
        self.timer.abort();
    }
}

//==================================================================================================
// Unit Tests
//==================================================================================================

#[cfg(test)]
mod tests;
