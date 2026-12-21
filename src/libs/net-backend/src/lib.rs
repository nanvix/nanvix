// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Modules
//==================================================================================================

pub mod cancel;
pub mod error;
pub mod filter;
pub mod ingress;
pub mod io;
pub(crate) mod platform;
pub mod query;
pub mod socket;
pub mod sockopt;
pub mod table;
mod types;

pub use filter::{
    HostAction,
    HostFilter,
    HostRule,
    HostTarget,
    InvalidHostRule,
    Ipv4Cidr,
    Transport,
};
pub use ingress::HostIngress;

//==================================================================================================
// NetBackend
//==================================================================================================

/// Platform-agnostic networking backend.
///
/// This struct encapsulates all platform-specific networking logic and provides a clean Rust API
/// for socket operations. On Linux, it calls libc directly. On Windows, it uses the Winsock2 API.
///
/// `NetBackend` centralizes host socket operations for the network daemon.
pub struct NetBackend;

impl NetBackend {
    /// Creates a new `NetBackend` instance.
    ///
    /// Initializes the platform networking subsystem (no-op on Unix; calls `WSAStartup` on
    /// Windows). Returns an error if platform initialization fails.
    pub fn new() -> Result<Self, error::NetError> {
        platform::init()?;
        Ok(Self)
    }
}

impl Default for NetBackend {
    fn default() -> Self {
        Self::new().expect("platform networking initialization should succeed")
    }
}

//==================================================================================================
// Tests
//==================================================================================================

#[cfg(test)]
mod test;
