// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//!
//! Thread that runs the vCPU of a virtual machine, and requests to stop the vCPU.
//!

//==================================================================================================
// Imports
//==================================================================================================

use ::anyhow::Result;
use ::log::{
    debug,
    error,
};
use ::std::{
    any::Any,
    error::Error,
    fmt::{
        self,
        Display,
        Formatter,
    },
    io,
    panic::{
        self,
        AssertUnwindSafe,
    },
    sync::{
        Arc,
        atomic::{
            AtomicBool,
            Ordering,
        },
    },
    thread::{
        self,
        JoinHandle,
    },
};
use ::tokio::{
    runtime::{
        EnterGuard,
        Handle,
    },
    select,
    sync::oneshot::{
        self,
        error::{
            RecvError,
            TryRecvError,
        },
    },
};

//==================================================================================================
// Constants
//==================================================================================================

/// Name of the thread that runs the vCPU of a virtual machine.
const VCPU_THREAD_NAME: &str = "vcpu";

//==================================================================================================
// Types
//==================================================================================================

/// Function that asks the vCPU of a virtual machine to stop.
type ShutdownFn = dyn FnOnce() + Send + 'static;

//==================================================================================================
// Structures
//==================================================================================================

///
/// # Description
///
/// Thread that runs the vCPU of a virtual machine.
///
/// The vCPU runs for the whole life of the virtual machine, mostly blocked in the hypervisor, so it
/// runs on a thread of its own rather than on the blocking thread pool of the Tokio runtime: a
/// blocking task cannot be aborted once it runs, the runtime waits for it when it shuts down, and
/// it holds a thread of the pool for as long as the virtual machine runs. The thread enters the
/// runtime, so that the vCPU can still wait for asynchronous operations, for instance through
/// `Handle::current().block_on()` or `blocking_lock()`.
///
/// The exit status of the vCPU is reported through a oneshot channel. If this handle is dropped
/// before the vCPU reports its exit status, for instance because the task that supervises the
/// virtual machine was aborted, the vCPU is asked to stop, so that it does not keep running the
/// guest unsupervised.
///
#[must_use = "dropping the handle asks the vCPU to stop"]
pub struct VcpuThread {
    /// Receives the exit status of the vCPU.
    exit_rx: oneshot::Receiver<Result<u16>>,
    /// Asks the vCPU to stop. Cleared once the vCPU reports its exit status.
    shutdown: Option<Box<ShutdownFn>>,
}

///
/// # Description
///
/// Request to stop the vCPU of a virtual machine, which the vCPU can wait for.
///
/// The request is sticky, so the vCPU observes it even if it checks or waits for it later. A paused
/// vCPU waits for it besides a command of the orchestrator, and a vCPU that forwards I/O of the
/// guest waits for it besides room in, or a frame from, an I/O channel. Either may never come, for
/// instance once the task that supervises the virtual machine was aborted.
///
#[derive(Clone, Default)]
pub struct ShutdownRequest {
    /// State of the request, which all clones share.
    state: Arc<ShutdownRequestState>,
}

/// State of a [`ShutdownRequest`].
#[derive(Default)]
struct ShutdownRequestState {
    /// Whether the vCPU was asked to stop.
    requested: AtomicBool,
    /// Wakes the tasks that wait for the request.
    waiters: ::tokio::sync::Notify,
}

///
/// # Description
///
/// Error of an operation of the vCPU that stopped waiting because the vCPU was asked to stop (see
/// [`ShutdownRequest`]).
///
/// The run loops of the VMM handle it as the shutdown request it stems from, not as a failure.
///
#[derive(Debug)]
pub struct ShutdownRequested;

//==================================================================================================
// Implementations
//==================================================================================================

impl VcpuThread {
    ///
    /// # Description
    ///
    /// Spawns a thread that runs the vCPU of a virtual machine.
    ///
    /// The thread enters the Tokio runtime within which this function is called.
    ///
    /// # Parameters
    ///
    /// - `run`: Runs the vCPU until the virtual machine exits, and returns its exit status.
    /// - `shutdown`: Asks the vCPU to stop. It may be called from another thread at any time, even
    ///   before `run` starts or after it returns.
    ///
    /// # Returns
    ///
    /// On success, returns a handle to the thread. On failure, returns an error: this function was
    /// not called within a Tokio runtime, or the thread could not be spawned.
    ///
    pub fn spawn<R, S>(run: R, shutdown: S) -> Result<Self>
    where
        R: FnOnce() -> Result<u16> + Send + 'static,
        S: FnOnce() + Send + 'static,
    {
        let runtime: Handle = match Handle::try_current() {
            Ok(runtime) => runtime,
            Err(error) => {
                let reason: String = format!("no runtime for the vCPU thread to enter ({error})");
                error!("spawn(): {reason}");
                anyhow::bail!(reason)
            },
        };
        let (exit_tx, exit_rx): (oneshot::Sender<Result<u16>>, oneshot::Receiver<Result<u16>>) =
            oneshot::channel();
        let spawned: io::Result<JoinHandle<()>> = thread::Builder::new()
            .name(VCPU_THREAD_NAME.to_string())
            .spawn(move || {
                let _runtime: EnterGuard<'_> = runtime.enter();
                let exit_status: Result<u16> = match panic::catch_unwind(AssertUnwindSafe(run)) {
                    Ok(exit_status) => exit_status,
                    Err(payload) => {
                        let reason: String =
                            format!("vCPU panicked: {}", panic_message(payload.as_ref()));
                        error!("spawn(): {reason}");
                        Err(anyhow::anyhow!(reason))
                    },
                };
                // Nobody waits for the exit status if the virtual machine was torn down.
                if exit_tx.send(exit_status).is_err() {
                    debug!("spawn(): vCPU exited after its virtual machine was torn down");
                }
            });
        match spawned {
            // The exit status is reported through the channel, so the thread is detached.
            Ok(_thread) => Ok(Self {
                exit_rx,
                shutdown: Some(Box::new(shutdown)),
            }),
            Err(error) => {
                let reason: String = format!("failed to spawn the vCPU thread ({error})");
                error!("spawn(): {reason}");
                anyhow::bail!(reason)
            },
        }
    }

    ///
    /// # Description
    ///
    /// Waits for the vCPU to exit.
    ///
    /// If the returned future is dropped before the vCPU exits, for instance because the task that
    /// awaits it was aborted, the vCPU is asked to stop, as when the handle is dropped.
    ///
    /// # Returns
    ///
    /// On success, returns the exit status of the virtual machine. On failure, returns the error
    /// that stopped the vCPU, or an error if the vCPU thread exited without reporting an exit
    /// status.
    ///
    pub async fn wait(mut self) -> Result<u16> {
        let received: ::std::result::Result<Result<u16>, RecvError> = (&mut self.exit_rx).await;
        // The vCPU no longer runs, so there is nothing left to stop.
        self.shutdown = None;
        match received {
            Ok(exit_status) => exit_status,
            Err(_closed) => {
                let reason: &str = "vCPU thread exited without reporting an exit status";
                error!("wait(): {reason}");
                anyhow::bail!(reason)
            },
        }
    }
}

impl ShutdownRequest {
    ///
    /// # Description
    ///
    /// Asks the vCPU to stop, and wakes the tasks that wait for the request.
    ///
    pub fn request(&self) {
        self.state.requested.store(true, Ordering::SeqCst);
        self.state.waiters.notify_waiters();
    }

    ///
    /// # Description
    ///
    /// Checks whether the vCPU was asked to stop.
    ///
    pub fn is_requested(&self) -> bool {
        self.state.requested.load(Ordering::SeqCst)
    }

    ///
    /// # Description
    ///
    /// Waits until the vCPU is asked to stop, which it may already be.
    ///
    pub async fn requested(&self) {
        // Created before the check, so that it is woken by a request made right after the check.
        let notified: ::tokio::sync::futures::Notified<'_> = self.state.waiters.notified();
        if !self.is_requested() {
            notified.await;
        }
    }

    ///
    /// # Description
    ///
    /// Runs a future until it completes, unless the vCPU is asked to stop first.
    ///
    /// # Returns
    ///
    /// The output of the future, or `None` if the vCPU was asked to stop first.
    ///
    pub async fn unless_requested<F: Future>(&self, future: F) -> Option<F::Output> {
        select! {
            biased;
            () = self.requested() => None,
            output = future => Some(output),
        }
    }
}

impl Display for ShutdownRequested {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str("shutdown requested")
    }
}

impl Error for ShutdownRequested {}

impl Drop for VcpuThread {
    fn drop(&mut self) {
        let Some(shutdown) = self.shutdown.take() else {
            return;
        };
        // The vCPU may have exited without anyone waiting for its exit status.
        if let Err(TryRecvError::Empty) = self.exit_rx.try_recv() {
            debug!("drop(): asking the unsupervised vCPU to stop");
            shutdown();
        }
    }
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Returns the message of a panic.
///
/// # Parameters
///
/// - `payload`: Payload of the panic.
///
/// # Returns
///
/// The message of the panic, or a placeholder if the panic has no message.
///
fn panic_message(payload: &(dyn Any + Send)) -> &str {
    if let Some(message) = payload.downcast_ref::<&str>() {
        message
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.as_str()
    } else {
        "no message"
    }
}

//==================================================================================================
// Tests
//==================================================================================================

#[cfg(test)]
mod tests;
