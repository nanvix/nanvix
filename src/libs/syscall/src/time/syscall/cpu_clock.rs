// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! CPU-time clock identifiers.
//!
//! `CLOCK_PROCESS_CPUTIME_ID` and `CLOCK_THREAD_CPUTIME_ID` always name the CPU-time clock of the
//! caller. The identifiers returned by `clock_getcpuclockid()` and `pthread_getcpuclockid()`
//! instead name the clock of a specific process or thread, so they are encoded as negative values
//! that carry the target identifier: `-(target + 1) * 8 + kind`, where `kind` is the generic clock
//! identifier. Only the CPU-time clocks of the caller can be read, so encoded identifiers that
//! name another process or thread are rejected rather than silently reading the clock of the caller.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    pthread,
    unistd,
};
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    pm::ProcessIdentifier,
};
use ::sysapi::{
    ffi::c_int,
    sys_types::{
        clockid_t,
        pid_t,
        pthread_t,
    },
    time::clock_ids::{
        CLOCK_PROCESS_CPUTIME_ID,
        CLOCK_THREAD_CPUTIME_ID,
    },
};

//==================================================================================================
// Constants
//==================================================================================================

/// Scale that separates the target of an encoded CPU-time clock identifier from its kind.
const KIND_SCALE: clockid_t = 8;

//==================================================================================================
// Structures
//==================================================================================================

///
/// # Description
///
/// CPU-time clock of the caller.
///
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CpuClock {
    /// CPU-time clock of the calling process.
    Process,
    /// CPU-time clock of the calling thread.
    Thread,
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Encodes the identifier of the CPU-time clock of a process.
///
/// # Parameters
///
/// - `pid`: Target process.
///
/// # Returns
///
/// The encoded clock identifier, or `None` if `pid` cannot be encoded.
///
pub fn process_clock_id(pid: pid_t) -> Option<clockid_t> {
    encode(pid, CLOCK_PROCESS_CPUTIME_ID)
}

///
/// # Description
///
/// Encodes the identifier of the CPU-time clock of a thread.
///
/// # Parameters
///
/// - `thread`: Target thread.
///
/// # Returns
///
/// The encoded clock identifier, or `None` if `thread` cannot be encoded.
///
pub fn thread_clock_id(thread: pthread_t) -> Option<clockid_t> {
    encode(c_int::try_from(thread).ok()?, CLOCK_THREAD_CPUTIME_ID)
}

///
/// # Description
///
/// Resolves a clock identifier to the CPU-time clock of the caller that it names.
///
/// # Parameters
///
/// - `clock_id`: Clock identifier.
///
/// # Returns
///
/// Upon success, the CPU-time clock named by `clock_id` is returned, or `None` if `clock_id` does
/// not name a CPU-time clock. Upon failure, an error is returned instead.
///
/// # Errors
///
/// - [`ErrorCode::InvalidArgument`] if `clock_id` names the CPU-time clock of another process or
///   thread.
///
pub fn resolve(clock_id: clockid_t) -> Result<Option<CpuClock>, Error> {
    match clock_id {
        CLOCK_PROCESS_CPUTIME_ID => return Ok(Some(CpuClock::Process)),
        CLOCK_THREAD_CPUTIME_ID => return Ok(Some(CpuClock::Thread)),
        _ => {},
    }

    let Some((kind, target)) = decode(clock_id) else {
        return Ok(None);
    };

    let (clock, is_caller): (CpuClock, bool) = if kind == CLOCK_PROCESS_CPUTIME_ID {
        let pid: ProcessIdentifier = unistd::getpid()?;
        (CpuClock::Process, pid_t::from(pid) == target)
    } else {
        (CpuClock::Thread, c_int::try_from(pthread::pthread_self()).ok() == Some(target))
    };

    if !is_caller {
        let reason: &str = "CPU-time clocks of other processes and threads are unsupported";
        ::syslog::warn!("resolve(): {reason} (clock_id={clock_id:?})");
        return Err(Error::new(ErrorCode::InvalidArgument, reason));
    }

    Ok(Some(clock))
}

/// Encodes a CPU-time clock identifier of kind `kind` for target `target`.
fn encode(target: c_int, kind: clockid_t) -> Option<clockid_t> {
    if target < 0 {
        return None;
    }
    target
        .checked_add(1)?
        .checked_mul(KIND_SCALE)?
        .checked_neg()?
        .checked_add(kind)
}

/// Decodes an encoded CPU-time clock identifier into its kind and target.
fn decode(clock_id: clockid_t) -> Option<(clockid_t, c_int)> {
    if clock_id >= 0 {
        return None;
    }
    let kind: clockid_t = clock_id.rem_euclid(KIND_SCALE);
    if kind != CLOCK_PROCESS_CPUTIME_ID && kind != CLOCK_THREAD_CPUTIME_ID {
        return None;
    }
    let quotient: c_int = clock_id.checked_sub(kind)? / KIND_SCALE;
    let target: c_int = quotient.checked_neg()?.checked_sub(1)?;
    Some((kind, target))
}
