// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Cycle time of a process (`QueryProcessCycleTime()`).

use super::{
    Status,
    Value,
};
use ::std::{
    io,
    os::windows::io::{
        AsRawHandle,
        BorrowedHandle,
        OwnedHandle,
    },
};
use ::tokio::process::{
    Child,
    Command,
};
use ::windows::Win32::{
    Foundation::HANDLE,
    System::{
        Threading::GetCurrentProcess,
        WindowsProgramming::QueryProcessCycleTime,
    },
};

/// Name of the counter of the cycle time of a process.
const CYCLE_TIME: &str = "cycle-time";

/// Configuration of the cycle time, which needs none.
#[derive(Clone, Debug)]
pub(super) struct Config;

/// Process whose cycle time is read: a child process, or else the current process.
pub(super) struct Counters(Option<OwnedHandle>);

impl Counters {
    /// Counts the current process.
    pub(super) fn current_process(_config: &Config) -> Result<Self, String> {
        Ok(Self(None))
    }

    /// Reads the cycle time of the process.
    pub(super) fn read(&self) -> Result<Vec<Value>, String> {
        let process: HANDLE = match &self.0 {
            Some(handle) => HANDLE(handle.as_raw_handle()),
            // SAFETY: the function has no preconditions, and returns a pseudo handle.
            None => unsafe { GetCurrentProcess() },
        };
        let mut cycles: u64 = 0;
        // SAFETY: `process` is a valid process handle, and `cycles` a valid out pointer.
        unsafe { QueryProcessCycleTime(process, &raw mut cycles) }
            .map_err(|error| format!("QueryProcessCycleTime() failed: {error}"))?;
        Ok(vec![Value::new(cycles, 0, 0)])
    }
}

/// Finds out whether the host supports the cycle time.
pub(super) fn probe() -> super::Config {
    let status: Status = match Counters(None).read() {
        Ok(_) => {
            let detail: &str = "cycles of all threads at the TSC rate, user and kernel mode";
            Status(CYCLE_TIME, Ok(format!("{detail} (QueryProcessCycleTime())")))
        },
        Err(reason) => Status(CYCLE_TIME, Err((reason, None))),
    };
    super::Config {
        platform: Config,
        statuses: vec![status],
        mode: "cycle-time counts at the TSC rate",
    }
}

/// Spawns a command, and keeps a handle of its process to read its cycle time.
pub(super) fn spawn(
    _config: &Config,
    command: &mut Command,
) -> io::Result<(Child, Result<Counters, String>)> {
    let child: Child = command.spawn()?;
    // tokio closes its handle of the child once the child exits, but the cycle time of an exited
    // process stays readable through any other handle.
    let counters: Result<Counters, String> = child
        .raw_handle()
        .ok_or_else(|| "the child has no handle".to_string())
        .and_then(|handle| {
            // SAFETY: tokio closes the handle only once it sees the child exit, which needs an
            // await.
            unsafe { BorrowedHandle::borrow_raw(handle) }
                .try_clone_to_owned()
                .map(|handle| Counters(Some(handle)))
                .map_err(|error| format!("cannot duplicate the handle of the child: {error}"))
        });
    Ok((child, counters))
}

#[cfg(test)]
mod tests;
