// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use ::sys::{
    error::Error,
    ipc::Message,
    pm::ProcessIdentifier,
};

//==================================================================================================
// Traits
//==================================================================================================

///
/// # Description
///
/// Side effects that the process-management core requests from the runtime that hosts it.
///
/// The core decides every state transition, and the runtime carries out the side effects: the
/// process manager daemon makes kernel calls, and unit tests record the effects on the host. Each
/// effect reports its outcome synchronously, because some transitions depend on it: a reply that
/// cannot reach its requester leaves the child to the next waiter, a request that cannot be relayed
/// to the filesystem daemon fails the operation that awaits it, and the outcome of posting a signal
/// is the outcome of `kill()`.
///
pub(crate) trait Runtime {
    ///
    /// # Description
    ///
    /// Sends a message to the process and thread named by its destination.
    ///
    /// # Parameters
    ///
    /// - `message`: Message to send.
    ///
    /// # Returns
    ///
    /// Upon successful completion, empty is returned. Upon failure, an error is returned instead.
    ///
    fn send(&self, message: &Message) -> Result<(), Error>;

    ///
    /// # Description
    ///
    /// Posts a signal to a process.
    ///
    /// # Parameters
    ///
    /// - `pid`: Process identifier of the target process.
    /// - `signum`: Number of the signal to post.
    ///
    /// # Returns
    ///
    /// Upon successful completion, empty is returned. Upon failure, an error is returned instead.
    ///
    fn kill(&self, pid: ProcessIdentifier, signum: i32) -> Result<(), Error>;

    ///
    /// # Description
    ///
    /// Adds the CPU time of a terminated child to the CPU time of the terminated children of the
    /// process that waited for it.
    ///
    /// # Parameters
    ///
    /// - `pid`: Process identifier of the process that waited for the child.
    /// - `cpu_time_ns`: CPU time of the child, in nanoseconds.
    ///
    /// # Returns
    ///
    /// Upon successful completion, empty is returned. Upon failure, an error is returned instead.
    ///
    fn add_children_cpu_time(&self, pid: ProcessIdentifier, cpu_time_ns: u64) -> Result<(), Error>;
}
