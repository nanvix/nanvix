// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//!
//! Teardown of a User VM: waits for the tasks of the VM once its guest exited, and reports a VM
//! that did not shut down cleanly.
//!

//==================================================================================================
// Imports
//==================================================================================================

use ::anyhow::Result;
use ::log::{
    error,
    warn,
};
use ::std::{
    error::Error,
    fmt::{
        self,
        Display,
        Formatter,
    },
    time::Duration,
};
use ::tokio::{
    task::JoinHandle,
    time::timeout,
};

//==================================================================================================
// Constants
//==================================================================================================

/// Time that a task has to end once it is aborted. A task that waits ends as soon as the runtime
/// schedules it, so one that takes longer most likely blocks in a call to the host, which an abort
/// does not interrupt.
pub(crate) const ABORT_GRACE: Duration = Duration::from_millis(100);

//==================================================================================================
// Structures
//==================================================================================================

/// How a task of a User VM ended, from the best to the worst.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum TaskEnd {
    /// The task ended by itself.
    Clean,
    /// The task failed, or ended only once it was aborted.
    Failed,
    /// The task may still run: it did not end even once it was aborted, or nobody waited for it.
    Running,
}

///
/// # Description
///
/// Error of a User VM that ended, but did not shut down cleanly, which the exit status of its guest
/// alone would hide.
///
/// A caller that takes any error for a failed run needs nothing else. One that reports the exit
/// status of the guest anyway gets it from [`Self::tolerate`]. Two conditions call for more:
///
/// - The output of the guest may be incomplete ([`Self::output_incomplete`]), even if its channel
///   closed, as it does after the last output.
/// - A task of the VM may still run ([`Self::task_running`]), and hold a thread of the runtime, and
///   the channel of the output. Dropping the runtime would wait for it: shut the runtime down in
///   the background, or with a timeout, instead.
///
#[derive(Debug)]
pub struct UncleanShutdown {
    /// How the guest ended: its exit status, or the error that stopped the VM.
    guest: Result<u16>,
    /// How the I/O handler, which forwards the output of the guest, ended.
    io_handler: TaskEnd,
    /// How the workers of the VMM ended: the worst of them, if they differ.
    workers: TaskEnd,
}

//==================================================================================================
// Implementations
//==================================================================================================

impl UncleanShutdown {
    ///
    /// # Description
    ///
    /// Checks that a VM shut down cleanly.
    ///
    /// # Parameters
    ///
    /// - `result`: How the guest ended, or the result of an earlier check of the same VM, whose
    ///   findings the new one keeps.
    /// - `io_handler`: How the I/O handler of the VM ended.
    /// - `workers`: How the workers of the VMM ended: the worst of them, if they differ.
    ///
    /// # Returns
    ///
    /// How the guest ended, if the VM shut down cleanly. Otherwise, an [`UncleanShutdown`].
    ///
    pub fn check(result: Result<u16>, io_handler: TaskEnd, workers: TaskEnd) -> Result<u16> {
        let (guest, io_handler, workers): (Result<u16>, TaskEnd, TaskEnd) = match result
            .map_err(|error| error.downcast::<Self>())
        {
            Ok(status) => (Ok(status), io_handler, workers),
            Err(Ok(unclean)) => {
                (unclean.guest, unclean.io_handler.max(io_handler), unclean.workers.max(workers))
            },
            Err(Err(error)) => (Err(error), io_handler, workers),
        };
        if io_handler.max(workers) == TaskEnd::Clean {
            return guest;
        }
        Err(Self {
            guest,
            io_handler,
            workers,
        }
        .into())
    }

    ///
    /// # Description
    ///
    /// Returns how the guest of a VM ended, whether or not the VM shut down cleanly, for a caller
    /// that reports the exit status of the guest either way.
    ///
    /// # Parameters
    ///
    /// - `result`: Result of the VM. An unclean shutdown that an exit status would hide is logged.
    ///
    pub fn tolerate(result: Result<u16>) -> Result<u16> {
        match result.map_err(|error| error.downcast::<Self>()) {
            Ok(status) => Ok(status),
            Err(Ok(unclean)) => {
                if unclean.guest.is_ok() {
                    warn!("tolerate(): {unclean}");
                }
                unclean.guest
            },
            Err(Err(error)) => Err(error),
        }
    }

    /// Returns whether output of the guest may be missing, as the I/O handler of the VM, which
    /// forwards it, failed or was aborted.
    pub fn output_incomplete(&self) -> bool {
        self.io_handler != TaskEnd::Clean
    }

    /// Returns whether a task of the VM may still run, and hold a thread of the runtime.
    pub fn task_running(&self) -> bool {
        self.io_handler.max(self.workers) == TaskEnd::Running
    }
}

impl Display for UncleanShutdown {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match &self.guest {
            Ok(status) => write!(formatter, "the guest exited with status {status}, but its VM")?,
            Err(_) => formatter.write_str("the VM failed, and")?,
        }
        formatter.write_str(" did not shut down cleanly")?;
        formatter.write_str(match (self.output_incomplete(), self.task_running()) {
            (true, true) => " (its output may be incomplete, and a task of it may still run)",
            (true, false) => " (its output may be incomplete)",
            (false, true) => " (a task of it may still run)",
            (false, false) => " (a worker failed, or had to be aborted)",
        })
    }
}

impl Error for UncleanShutdown {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        self.guest.as_ref().err().map(AsRef::as_ref)
    }
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Waits for the workers of a VM whose vCPU exited to end.
///
/// The workers should observe the shutdown signal and unwind promptly, but one that does not must
/// not keep the task of the VM, and therefore the uservm or `nanvixd` process, alive forever. So
/// each wait is bounded, and a worker that exceeds it is aborted: the guest is already gone, so the
/// only work left to it is cleanup that is safe to drop.
///
/// # Parameters
///
/// - `guest`: How the guest ended.
/// - `orchestrator`: Orchestrator of the VM. An error that it returns is not propagated.
/// - `memory_thread`: Memory thread of the VM.
/// - `grace`: Time that each worker has to end by itself.
///
/// # Returns
///
/// How the guest ended, or an [`UncleanShutdown`] if a worker did not end by itself.
///
pub(crate) async fn join_workers(
    guest: Result<u16>,
    orchestrator: JoinHandle<Result<()>>,
    memory_thread: JoinHandle<()>,
    grace: Duration,
) -> Result<u16> {
    let orchestrator: TaskEnd = join_worker("orchestrator", orchestrator, grace).await;
    let memory_thread: TaskEnd = join_worker("memory", memory_thread, grace).await;
    UncleanShutdown::check(guest, TaskEnd::Clean, orchestrator.max(memory_thread))
}

/// Waits for the worker `name` to end by itself for at most `grace`, and then aborts it.
async fn join_worker<T>(name: &str, mut worker: JoinHandle<T>, grace: Duration) -> TaskEnd {
    match timeout(grace, &mut worker).await {
        Ok(Ok(_)) => return TaskEnd::Clean,
        Ok(Err(error)) => {
            error!("join_worker(): failed to join {name} thread (error={error:?})");
            return TaskEnd::Failed;
        },
        Err(_elapsed) => {
            warn!(
                "join_worker(): {name} thread did not terminate within {grace:?} after guest \
                 exit; aborting to avoid wedging VM teardown"
            );
            worker.abort();
        },
    }
    if timeout(ABORT_GRACE, worker).await.is_ok() {
        return TaskEnd::Failed;
    }
    error!("join_worker(): {name} thread still runs, as it blocks in the host; leaving it behind");
    TaskEnd::Running
}

//==================================================================================================
// Tests
//==================================================================================================

#[cfg(test)]
#[allow(clippy::expect_used)]
pub(crate) mod tests;
