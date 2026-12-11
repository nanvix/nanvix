// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Unix process management for nanvixd.

use tokio::process::Child;

/// Represents a running nanvixd process on Unix.
pub struct NanvixProcess {
    /// ID of the process, or 0 if there is no process to kill.
    pid_val: u32,
}

impl NanvixProcess {
    /// Record the identity of a process that was just spawned: its ID.
    ///
    /// # Errors
    ///
    /// Never fails on Unix. It fails on Windows if the identity of the process cannot be read.
    pub fn new(child: &Child) -> anyhow::Result<Self> {
        Ok(Self {
            pid_val: child.id().unwrap_or(0),
        })
    }

    pub fn pid(&self) -> u32 {
        self.pid_val
    }

    pub async fn kill(&mut self, signal: u32) -> anyhow::Result<()> {
        let pid = self.pid_val;
        if pid == 0 {
            return Ok(());
        }

        let nix_pid = nix::unistd::Pid::from_raw(pid as i32);
        let nix_signal = nix::sys::signal::Signal::try_from(signal as i32)
            .unwrap_or(nix::sys::signal::Signal::SIGKILL);

        match nix::sys::signal::kill(nix_pid, nix_signal) {
            Ok(_) => Ok(()),
            Err(nix::errno::Errno::ESRCH) => Ok(()),
            Err(e) => {
                Err(anyhow::anyhow!("failed to send signal {} to pid {}: {}", signal, pid, e))
            },
        }
    }
}
