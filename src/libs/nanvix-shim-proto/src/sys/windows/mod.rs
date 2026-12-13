// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Windows-specific shim protocol implementation.
//!
//! On Windows, containerd communicates with shims via named pipes instead of
//! Unix domain sockets. The address format is `\\.\pipe\containerd-shim-{hash}-pipe`.

use std::io;

use containerd_shim_protos::ttrpc::asynchronous::transport::Listener;
use sha2::{
    Digest,
    Sha256,
};
use tokio::signal::windows::{
    ctrl_c,
    CtrlC,
};
use windows_sys::Win32::{
    Foundation::{
        CloseHandle,
        SetHandleInformation,
        HANDLE,
        HANDLE_FLAG_INHERIT,
        INVALID_HANDLE_VALUE,
    },
    System::Console::{
        GetStdHandle,
        SetStdHandle,
        STD_ERROR_HANDLE,
        STD_INPUT_HANDLE,
        STD_OUTPUT_HANDLE,
    },
};

/// Compute a deterministic named pipe address from containerd address, namespace, and id.
pub fn socket_address(address: &str, namespace: &str, id: &str) -> String {
    let data: String = format!("{}\\{}\\{}", address, namespace, id);
    let hash = Sha256::digest(data.as_bytes());
    let hex: String = hash.iter().map(|b| format!("{b:02x}")).collect();
    format!(r"\\.\pipe\containerd-shim-{}-pipe", hex)
}

/// Create the named pipe at `address` (`\\.\pipe\<name>`), on which the ttrpc server listens.
///
/// # Errors
///
/// Fails if the pipe cannot be created, for example if a pipe with that name already exists: the
/// shim must not share it with another server.
pub fn create_listener(address: &str) -> anyhow::Result<Listener> {
    Listener::bind_named_pipe(address)
        .map_err(|e| anyhow::anyhow!("failed to create named pipe {address}: {e}"))
}

/// Remove what a ttrpc server that no longer listens left at `address`: nothing, as a named pipe
/// disappears once its last instance is closed.
pub fn remove_socket(_address: &str) {}

/// Keep the processes that this process spawns from inheriting its standard handles.
///
/// A process inherits every inheritable handle of the process that spawns it, not only its own
/// standard handles. containerd reads the output of the `start` action to its end, so the server
/// that `start` spawns, which outlives it, must not inherit that output: containerd would then wait
/// for the server to exit.
pub fn disinherit_stdio() {
    for id in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        // SAFETY: `GetStdHandle()` has no preconditions, and `SetHandleInformation()` gets a valid
        // handle.
        unsafe {
            let handle: HANDLE = GetStdHandle(id);
            if is_valid(handle) && SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0) == 0 {
                log::warn!(
                    "failed to keep standard handle {id} from being inherited: {}",
                    io::Error::last_os_error()
                );
            }
        }
    }
}

/// Signal the parent process that the ttrpc server is ready.
///
/// The `start` action reads the standard output of this process to its end. So point the standard
/// output at the standard error, as `dup2()` does on Unix, and close the pipe that it was.
pub fn signal_server_started() {
    // SAFETY: these functions have no preconditions, and `CloseHandle()` gets a valid handle, which
    // nothing uses afterwards, as the standard output no longer refers to it.
    unsafe {
        let stdout: HANDLE = GetStdHandle(STD_OUTPUT_HANDLE);
        let stderr: HANDLE = GetStdHandle(STD_ERROR_HANDLE);
        if SetStdHandle(STD_OUTPUT_HANDLE, stderr) == 0 {
            log::error!("failed to redirect the standard output: {}", io::Error::last_os_error());
            return;
        }
        if is_valid(stdout) && stdout != stderr && CloseHandle(stdout) == 0 {
            log::error!("failed to close the standard output: {}", io::Error::last_os_error());
        }
    }
}

/// Tell whether `handle`, a standard handle, refers to an object.
fn is_valid(handle: HANDLE) -> bool {
    !handle.is_null() && handle != INVALID_HANDLE_VALUE
}

/// Signals that ask the shim to exit: Ctrl+C.
pub struct ExitSignals {
    ctrl_c: CtrlC,
}

impl ExitSignals {
    /// Start listening for the signals, which no longer terminate the process.
    pub fn new() -> std::io::Result<Self> {
        Ok(Self { ctrl_c: ctrl_c()? })
    }

    /// Wait for one of the signals and return its name.
    pub async fn recv(&mut self) -> &'static str {
        self.ctrl_c.recv().await;
        "Ctrl+C"
    }
}
