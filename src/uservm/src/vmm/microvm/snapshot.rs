// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//!
//! Snapshot requests of the guest, which the VMM checks against the host I/O of the guest, and
//! whose outcome it reports to the guest kernel through the snapshot status register. A snapshot
//! also holds the console-input subscription of `vfsd`, which the VMM restores with it.
//!

use super::VirtualMemory;
use crate::host_io::{
    HostIo,
    SnapshotCheck,
    SnapshotGuard,
};
use ::anyhow::Result;
use ::log::{
    debug,
    info,
};

/// Offset of the snapshot status in the control registers.
const STATUS_OFFSET: u64 = ::config::microvm::DEFAULT_MICROVM_CTRL_SNAPSHOT_STATUS as u64;

/// Offset of the console subscription in the control registers.
const CONSOLE_OFFSET: u64 = ::config::microvm::DEFAULT_MICROVM_CTRL_CONSOLE_SUBSCRIBED as u64;

/// What the VMM does with a snapshot request of the guest (see [`check_request()`]).
#[derive(Debug)]
pub(super) enum SnapshotRequest {
    /// Take the snapshot. The guard, if any, holds back the messages for the guest until the
    /// snapshot is taken.
    Take(Option<SnapshotGuard>),
    /// Do not take the snapshot yet: host I/O of the guest that settles once the guest runs on is
    /// live, and the guest kernel requests the snapshot again (see [`SnapshotCheck::Busy`]).
    Busy,
}

impl SnapshotRequest {
    /// Returns the status of the request that the guest kernel reads once the vCPU resumes.
    pub(super) fn status(&self) -> u32 {
        match self {
            Self::Take(_) => ::config::microvm::SNAPSHOT_STATUS_TAKEN,
            Self::Busy => ::config::microvm::SNAPSHOT_STATUS_BUSY,
        }
    }

    /// Returns the value of the console subscription register that the snapshot of a request to
    /// take one holds, or [`None`] for a busy request.
    pub(super) fn console_subscription(&self) -> Option<u32> {
        match self {
            Self::Take(guard) => Some(u32::from(
                guard
                    .as_ref()
                    .is_some_and(SnapshotGuard::console_subscribed),
            )),
            Self::Busy => None,
        }
    }
}

/// Checks a snapshot request of the guest against `host_io`, the host I/O of the guest, if the VMM
/// records it.
///
/// # Errors
///
/// Fails if the VMM must refuse the snapshot, as the guest holds a host file or socket open (see
/// [`HostIo::check_snapshot`]).
pub(super) async fn check_request(host_io: Option<&HostIo>) -> Result<SnapshotRequest> {
    let Some(host_io) = host_io else {
        return Ok(SnapshotRequest::Take(None));
    };
    match host_io.check_snapshot().await? {
        SnapshotCheck::Ready(guard) => Ok(SnapshotRequest::Take(Some(guard))),
        SnapshotCheck::Busy(reason) => {
            info!("check_request(): snapshot busy, the guest requests it again ({reason})");
            Ok(SnapshotRequest::Busy)
        },
    }
}

/// Writes the status of `request` to the snapshot status register, while the vCPU is stopped. The
/// VMM writes it before it takes a snapshot, which then holds it, so that a VM restored from the
/// snapshot reads it too. With a request to take a snapshot, it also writes the console-input
/// subscription of `vfsd` to the console subscription register, which the snapshot then holds.
pub(super) fn write_status(vmem: &mut VirtualMemory, request: &SnapshotRequest) -> Result<()> {
    vmem.write_bytes(STATUS_OFFSET, &request.status().to_le_bytes())?;
    match request.console_subscription() {
        Some(subscribed) => vmem.write_bytes(CONSOLE_OFFSET, &subscribed.to_le_bytes()),
        None => Ok(()),
    }
}

/// Restores into `host_io`, the host I/O of the guest, if the VMM records it, the console-input
/// subscription of `vfsd` that the snapshot holds, once the VMM loaded guest memory from the
/// snapshot (see [`HostIo::restore_console_subscription`]).
pub(super) fn restore_console(vmem: &VirtualMemory, host_io: Option<&HostIo>) -> Result<()> {
    let mut subscribed: [u8; size_of::<u32>()] = [0; size_of::<u32>()];
    vmem.read_bytes(CONSOLE_OFFSET, &mut subscribed)?;
    if let Some(host_io) = host_io
        && u32::from_le_bytes(subscribed) != 0
    {
        debug!("restore_console(): restoring the console-input subscription of vfsd");
        host_io.restore_console_subscription();
    }
    Ok(())
}

#[cfg(test)]
mod tests;
