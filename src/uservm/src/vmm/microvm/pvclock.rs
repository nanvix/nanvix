// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::VirtualMemory;
use ::anyhow::{
    Context,
    Result,
};
use ::log::{
    error,
    trace,
};
use ::std::time::{
    SystemTime,
    UNIX_EPOCH,
};

/// Refreshes the wall-clock offset without changing the guest's monotonic timeline.
///
/// Called while the vCPU is stopped, after loading guest memory and restoring its clock.
pub(super) fn refresh_boot_time(vmem: &mut VirtualMemory, monotonic_ns: u64) -> Result<()> {
    let boot_ns: u64 = boot_time_ns(SystemTime::now(), monotonic_ns).map_err(|error| {
        error!("refresh_boot_time(): {error}");
        error
    })?;
    let offset: u64 = (::config::microvm::DEFAULT_PVCLOCK_PAGE
        + ::config::microvm::PVCLOCK_BOOT_TIME_NS_OFFSET) as u64;
    vmem.write_bytes(offset, &boot_ns.to_le_bytes())?;
    trace!("refresh_boot_time(): boot_ns={boot_ns}, monotonic_ns={monotonic_ns}");
    Ok(())
}

fn boot_time_ns(host_time: SystemTime, monotonic_ns: u64) -> Result<u64> {
    let host_ns: u64 = u64::try_from(
        host_time
            .duration_since(UNIX_EPOCH)
            .context("host clock precedes the Unix epoch")?
            .as_nanos(),
    )
    .context("host clock exceeds the pvclock range")?;
    host_ns
        .checked_sub(monotonic_ns)
        .context("guest monotonic time exceeds host wall-clock time")
}

#[cfg(test)]
mod tests;
