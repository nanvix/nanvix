// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    hal::platform,
    kcall::KcallResult,
    pm::ProcessManager,
};
use ::csprng::{
    Csprng,
    Seed,
};
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    mm::VirtualAddress,
    pm::{
        ProcessIdentifier,
        GETENTROPY_MAX,
    },
};

//==================================================================================================
// Global Variables
//==================================================================================================

// The VMM supplies seeds of the size that the CSPRNG absorbs.
::static_assert::assert_eq!(::csprng::SEED_SIZE == ::config::microvm::ENTROPY_SEED_SIZE);

/// CSPRNG that serves `getentropy()`, seeded with entropy that the VMM supplies.
static mut CSPRNG: Csprng = Csprng::new();

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Reseeds the CSPRNG with a fresh seed from the host if the entropy generation changed since its
/// last seed, which the VMM does at boot and after each snapshot restore.
///
/// # Parameters
///
/// - `csprng`: CSPRNG to reseed.
///
/// # Returns
///
/// Upon success, empty is returned. Upon failure, an error is returned instead.
///
/// # Errors
///
/// - [`ErrorCode::IoErr`]: The host supplied no seed for the new generation. The CSPRNG must then
///   not serve requests, because its state may be shared with other restores of a snapshot.
///
fn reseed_on_new_generation(csprng: &mut Csprng) -> Result<(), Error> {
    let generation: u32 = platform::entropy_generation();
    // Generation zero means that the VMM supplies no entropy, so do not request any.
    if generation == ::csprng::NO_GENERATION || generation == csprng.generation() {
        return Ok(());
    }

    let mut seed: Seed = [0; ::csprng::SEED_SIZE];
    platform::request_entropy_seed(&mut seed);
    // The VMM fills the whole seed, so an all-zero seed means that it did not answer.
    if seed.iter().all(|byte| *byte == 0) {
        let reason: &str = "no seed from the host";
        error!("reseed_on_new_generation(): {reason} (generation={generation})");
        return Err(Error::new(ErrorCode::IoErr, reason));
    }
    if csprng.reseed(generation, &seed) {
        info!("reseeded from host entropy (generation={generation})");
    }
    ::csprng::wipe(&mut seed);
    Ok(())
}

// Fills a user buffer with random bytes.
fn do_getentropy(
    pm: &mut ProcessManager,
    pid: ProcessIdentifier,
    buffer_addr: VirtualAddress,
    length: usize,
) -> Result<(), Error> {
    trace!("pid={pid:?}, buffer_addr={buffer_addr:?}, length={length}");

    if length > GETENTROPY_MAX {
        let reason: &str = "request exceeds GETENTROPY_MAX";
        error!("do_getentropy(): {reason} (length={length})");
        return Err(Error::new(ErrorCode::InvalidArgument, reason));
    }

    // An empty request has nothing to copy.
    if length == 0 {
        return Ok(());
    }

    // SAFETY: kernel calls run on a single core with interrupts disabled, so no other reference to
    // the CSPRNG exists.
    let csprng_ptr: *mut Csprng = &raw mut CSPRNG;
    let csprng: &mut Csprng = unsafe { &mut *csprng_ptr };
    reseed_on_new_generation(csprng)?;

    let mut bytes: [u8; GETENTROPY_MAX] = [0; GETENTROPY_MAX];
    if csprng.fill(&mut bytes[..length]).is_err() {
        let reason: &str = "no host entropy";
        error!("do_getentropy(): {reason}");
        return Err(Error::new(ErrorCode::IoErr, reason));
    }

    let result: Result<(), Error> =
        pm.vmcopy_to_user(pid, buffer_addr, VirtualAddress::new(bytes.as_ptr() as usize), length);
    ::csprng::wipe(&mut bytes[..length]);
    result
}

///
/// # Description
///
/// Kernel call handler for `getentropy()`, which fills a user buffer with random bytes from the
/// kernel CSPRNG.
///
/// # Parameters
///
/// - `pid`: Identifier of the calling process.
/// - `arg0`: User-space address of the buffer.
/// - `arg1`: Number of bytes to write, at most [`GETENTROPY_MAX`].
///
/// # Returns
///
/// A [`KcallResult`] indicating success or the error code.
///
pub fn getentropy(pid: ProcessIdentifier, arg0: u32, arg1: u32) -> KcallResult {
    // SAFETY: the process manager is initialized and access is synchronized.
    let pm: &mut ProcessManager = unsafe { ProcessManager::get_mut() };

    // Unpack kernel call arguments.
    let buffer_addr: VirtualAddress = VirtualAddress::new(arg0 as usize);
    let length: usize = arg1 as usize;

    match do_getentropy(pm, pid, buffer_addr, length) {
        Ok(()) => KcallResult::ok(),
        Err(error) => KcallResult::Error(error.code.into()),
    }
}
