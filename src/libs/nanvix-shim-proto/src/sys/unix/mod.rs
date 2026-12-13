// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Unix-specific shim protocol implementation.

use std::{
    os::unix::net::UnixListener,
    path::Path,
};

use containerd_shim_protos::ttrpc::asynchronous::transport::Listener;
use sha2::{
    Digest,
    Sha256,
};
use tokio::signal::unix::{
    signal,
    Signal,
    SignalKind,
};

/// Root directory for containerd shim sockets on Linux.
pub const SOCKET_ROOT: &str = "/run/containerd";

/// Compute a deterministic socket address from containerd address, namespace, and id.
pub fn socket_address(address: &str, namespace: &str, id: &str) -> String {
    let data: String = format!("{}/{}/{}", address, namespace, id);
    let hash = Sha256::digest(data.as_bytes());
    let hex: String = hash.iter().map(|b| format!("{b:02x}")).collect();
    format!("unix://{}/s/{}", SOCKET_ROOT, hex)
}

/// Strip the `unix://` prefix from a socket address to get the filesystem path.
fn parse_sockaddr(addr: &str) -> &str {
    if let Some(stripped) = addr.strip_prefix("unix://") {
        return stripped;
    }
    if let Some(stripped) = addr.strip_prefix("vsock://") {
        return stripped;
    }
    addr
}

/// Create a Unix domain socket listener at the given address, for the ttrpc server.
///
/// # Errors
///
/// Fails if the socket cannot be created.
pub fn create_listener(address: &str) -> anyhow::Result<Listener> {
    let socket_path: &str = parse_sockaddr(address);

    if let Some(parent) = Path::new(socket_path).parent() {
        std::fs::create_dir_all(parent)?;
    }

    // Remove stale socket if it exists
    if Path::new(socket_path).exists() {
        std::fs::remove_file(socket_path)?;
    }

    let listener: UnixListener = UnixListener::bind(socket_path)?;
    Ok(Listener::try_from(listener)?)
}

/// Remove the socket that a ttrpc server that no longer listens left at `address`, if any.
pub fn remove_socket(address: &str) {
    let socket_path: &Path = Path::new(parse_sockaddr(address));
    if socket_path.exists() {
        std::fs::remove_file(socket_path).ok();
    }
}

/// Keep the processes that this process spawns from inheriting its standard descriptors: nothing to
/// do, as a spawned process gets its own standard descriptors in place of the ones of this process,
/// and Rust opens the other descriptors close-on-exec.
pub fn disinherit_stdio() {}

/// Signal the parent process that the ttrpc server is ready.
///
/// On Unix, this redirects stdout to stderr via `dup2`. The parent is blocked
/// reading the child's stdout pipe; when stdout is redirected, the pipe closes
/// and the parent gets EOF.
pub fn signal_server_started() {
    unsafe {
        libc::dup2(libc::STDERR_FILENO, libc::STDOUT_FILENO);
    }
}

/// Signals that ask the shim to exit: SIGINT and SIGTERM.
pub struct ExitSignals {
    interrupt: Signal,
    terminate: Signal,
}

impl ExitSignals {
    /// Start listening for the signals, which no longer terminate the process.
    pub fn new() -> std::io::Result<Self> {
        Ok(Self {
            interrupt: signal(SignalKind::interrupt())?,
            terminate: signal(SignalKind::terminate())?,
        })
    }

    /// Wait for one of the signals and return its name.
    pub async fn recv(&mut self) -> &'static str {
        tokio::select! {
            _ = self.interrupt.recv() => "SIGINT",
            _ = self.terminate.recv() => "SIGTERM",
        }
    }
}
