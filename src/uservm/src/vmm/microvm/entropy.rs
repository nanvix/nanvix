// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::VirtualMemory;
use ::anyhow::Result;
use ::log::{
    error,
    trace,
};

/// Seed for the guest kernel's CSPRNG.
type Seed = [u8; ::config::microvm::ENTROPY_SEED_SIZE];

/// Offset of the entropy generation in the control registers.
const GENERATION_OFFSET: u64 = ::config::microvm::DEFAULT_MICROVM_CTRL_ENTROPY_GENERATION as u64;

/// Tells the guest kernel to request a fresh seed for its CSPRNG.
///
/// Called while the vCPU is stopped, after loading the kernel on cold boot and after loading
/// guest memory on snapshot restore. The new generation makes the kernel request a seed before
/// it serves the next `getentropy()`, so that guests restored from the same snapshot do not share
/// a random stream.
pub(super) fn advance_generation(vmem: &mut VirtualMemory) -> Result<()> {
    let mut generation: [u8; size_of::<u32>()] = [0; size_of::<u32>()];
    vmem.read_bytes(GENERATION_OFFSET, &mut generation)?;
    let generation: u32 = next_generation(u32::from_le_bytes(generation));
    vmem.write_bytes(GENERATION_OFFSET, &generation.to_le_bytes())?;
    trace!("advance_generation(): generation={generation}");
    Ok(())
}

/// Fills the seed buffer at guest physical address `gpa` with entropy from the host, to answer a
/// request of the guest kernel on `DEFAULT_ENTROPY_PORT`.
pub(super) fn supply_seed(vmem: &mut VirtualMemory, gpa: u32) -> Result<()> {
    let seed: Seed = host_seed()?;
    vmem.write_bytes(u64::from(gpa), &seed)
}

/// Returns the generation that follows `generation`, skipping zero, which means no entropy.
fn next_generation(generation: u32) -> u32 {
    generation.wrapping_add(1).max(1)
}

/// Draws a seed from the host's entropy source.
fn host_seed() -> Result<Seed> {
    let mut seed: Seed = [0; ::config::microvm::ENTROPY_SEED_SIZE];
    ::getrandom::fill(&mut seed).map_err(|error| {
        let reason: String = format!("failed to read host entropy (error={error})");
        error!("host_seed(): {reason}");
        anyhow::anyhow!(reason)
    })?;
    Ok(seed)
}

#[cfg(test)]
mod tests;
