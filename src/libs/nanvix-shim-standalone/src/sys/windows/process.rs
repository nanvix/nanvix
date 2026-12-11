// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Windows process management for nanvixd.
//!
//! nanvixd is killed by its process ID, which Windows reuses for a new process once nanvixd exits
//! and the last handle to it is closed. A process is thus identified by its ID and its creation
//! time, which tells it apart from a later process with the same ID, so that a process that took
//! over the ID of nanvixd is never killed.

//==================================================================================================
// Imports
//==================================================================================================

use std::{
    io,
    os::windows::io::{
        AsRawHandle,
        FromRawHandle,
        OwnedHandle,
        RawHandle,
    },
    time::Duration,
};

use tokio::{
    process::Child,
    time::Instant,
};
use windows_sys::Win32::{
    Foundation::{
        ERROR_INVALID_PARAMETER,
        FALSE,
        FILETIME,
        HANDLE,
        WAIT_OBJECT_0,
        WAIT_TIMEOUT,
    },
    System::Threading::{
        GetProcessTimes,
        OpenProcess,
        TerminateProcess,
        WaitForSingleObject,
        PROCESS_ACCESS_RIGHTS,
        PROCESS_QUERY_LIMITED_INFORMATION,
        PROCESS_SYNCHRONIZE,
        PROCESS_TERMINATE,
    },
};

//==================================================================================================
// Constants
//==================================================================================================

/// Access rights of [`NanvixProcess::kill()`] to the process that it kills: to check its identity,
/// terminate it, and wait for it to exit.
const KILL_ACCESS: PROCESS_ACCESS_RIGHTS =
    PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE | PROCESS_SYNCHRONIZE;

/// Exit code of a process that [`NanvixProcess::kill()`] terminates, which
/// `std::process::Child::kill()` also sets.
const KILLED_EXIT_CODE: u32 = 1;

/// Time for which [`NanvixProcess::kill()`] waits for the process that it terminates to exit.
const EXIT_TIMEOUT: Duration = Duration::from_secs(10);

/// Interval at which [`NanvixProcess::kill()`] checks whether the process that it terminates exited.
const EXIT_POLL_INTERVAL: Duration = Duration::from_millis(10);

//==================================================================================================
// Types
//==================================================================================================

/// Represents a running nanvixd process on Windows.
pub struct NanvixProcess {
    /// ID of the process, or 0 if there is no process to kill.
    pid: u32,
    /// Creation time of the process, which tells it apart from a later process with the same ID.
    creation_time: u64,
}

//==================================================================================================
// Implementations
//==================================================================================================

impl NanvixProcess {
    /// Record the identity of a process that was just spawned: its ID and its creation time.
    ///
    /// # Errors
    ///
    /// Fails if the creation time of the process cannot be read.
    pub fn new(child: &Child) -> anyhow::Result<Self> {
        // The handle that the child holds keeps the ID from being reused until the child is waited
        // for, so the creation time read through it is the one of the process with that ID.
        let (Some(pid), Some(handle)) = (child.id(), child.raw_handle()) else {
            // The child was already waited for: there is no process to kill.
            return Ok(Self {
                pid: 0,
                creation_time: 0,
            });
        };

        Ok(Self {
            pid,
            creation_time: creation_time(handle)?,
        })
    }

    /// Return the ID of the process.
    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// Terminate the process, and wait for it to exit.
    ///
    /// Windows has no signals: any `signal` terminates the process, as `SIGKILL` does on Unix. A
    /// process that already exited, or whose ID now identifies another process, is left alone.
    ///
    /// # Errors
    ///
    /// Fails if the process cannot be opened or terminated, or if it does not exit within
    /// [`EXIT_TIMEOUT`].
    pub async fn kill(&mut self, _signal: u32) -> anyhow::Result<()> {
        let Some(process) = self.open()? else {
            return Ok(());
        };

        // SAFETY: `process` is a valid process handle with `PROCESS_TERMINATE` access.
        if unsafe { TerminateProcess(process.as_raw_handle(), KILLED_EXIT_CODE) } == 0 {
            let error: io::Error = io::Error::last_os_error();
            // Terminating a process that already exited fails.
            if has_exited(&process)? {
                return Ok(());
            }
            anyhow::bail!("failed to terminate process {}: {}", self.pid, error);
        }

        // The process exits asynchronously. Wait for it, so that it no longer holds its resources
        // (for example, its User VM and its ramfs image) once this returns.
        let deadline: Instant = Instant::now() + EXIT_TIMEOUT;
        while !has_exited(&process)? {
            if Instant::now() >= deadline {
                anyhow::bail!("process {} did not exit within {:?}", self.pid, EXIT_TIMEOUT);
            }
            tokio::time::sleep(EXIT_POLL_INTERVAL).await;
        }

        Ok(())
    }

    /// Open the process, unless it is gone: no process has its ID, or a process with another
    /// creation time does.
    ///
    /// # Errors
    ///
    /// Fails if the process cannot be opened, or if its creation time cannot be read.
    fn open(&self) -> anyhow::Result<Option<OwnedHandle>> {
        if self.pid == 0 {
            return Ok(None);
        }

        // SAFETY: `OpenProcess()` has no preconditions.
        let handle: HANDLE = unsafe { OpenProcess(KILL_ACCESS, FALSE, self.pid) };
        if handle.is_null() {
            let error: io::Error = io::Error::last_os_error();
            // `OpenProcess()` fails with this error when no process has the ID.
            if error.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32) {
                return Ok(None);
            }
            anyhow::bail!("failed to open process {}: {}", self.pid, error);
        }
        // SAFETY: `handle` is a valid handle, which nothing else owns.
        let process: OwnedHandle = unsafe { OwnedHandle::from_raw_handle(handle) };

        // The handle keeps the ID from being reused, so the process that passes this check is the
        // one that the handle terminates.
        if creation_time(process.as_raw_handle())? != self.creation_time {
            log::info!("process {} is gone: its ID now identifies another process", self.pid);
            return Ok(None);
        }

        Ok(Some(process))
    }
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Return the creation time of `process`, which must have `PROCESS_QUERY_LIMITED_INFORMATION`
/// access.
///
/// # Errors
///
/// Fails if the creation time cannot be read.
fn creation_time(process: RawHandle) -> anyhow::Result<u64> {
    let mut times: [FILETIME; 4] = [FILETIME::default(); 4];
    let [creation, exit, kernel, user] = &mut times;
    // SAFETY: `process` is a valid process handle with the needed access, and the times are valid
    // for writes.
    if unsafe { GetProcessTimes(process, creation, exit, kernel, user) } == 0 {
        anyhow::bail!(
            "failed to read the creation time of a process: {}",
            io::Error::last_os_error()
        );
    }

    Ok((u64::from(times[0].dwHighDateTime) << 32) | u64::from(times[0].dwLowDateTime))
}

/// Tell whether `process`, which must have `SYNCHRONIZE` access, exited.
///
/// # Errors
///
/// Fails if the state of the process cannot be read.
fn has_exited(process: &OwnedHandle) -> anyhow::Result<bool> {
    // SAFETY: `process` is a valid process handle with the needed access.
    match unsafe { WaitForSingleObject(process.as_raw_handle(), 0) } {
        WAIT_OBJECT_0 => Ok(true),
        WAIT_TIMEOUT => Ok(false),
        _ => anyhow::bail!("failed to wait for a process: {}", io::Error::last_os_error()),
    }
}

//==================================================================================================
// Unit Tests
//==================================================================================================

#[cfg(test)]
#[path = "process/tests.rs"]
mod tests;
