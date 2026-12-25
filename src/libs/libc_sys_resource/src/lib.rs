// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Crate Configuration
//==================================================================================================

#![cfg_attr(not(feature = "std"), no_std)]

//==================================================================================================
// Imports
//==================================================================================================

use ::config::{
    kernel::{
        MAX_PROCESSES,
        MAX_THREADS,
    },
    memory_layout::{
        USER_BASE_RAW,
        USER_END_RAW,
        USER_HEAP_CAPACITY,
        USER_STACK_SIZE,
    },
};
use ::sys::error::{
    Error,
    ErrorCode,
};
use ::sysapi::{
    ffi::{
        c_int,
        c_long,
    },
    sys_resource::{
        rlim_t,
        rlimit,
        rusage,
        PRIO_PGRP,
        PRIO_PROCESS,
        PRIO_USER,
        RLIMIT_AS,
        RLIMIT_CORE,
        RLIMIT_CPU,
        RLIMIT_DATA,
        RLIMIT_FSIZE,
        RLIMIT_MEMLOCK,
        RLIMIT_NOFILE,
        RLIMIT_NPROC,
        RLIMIT_RSS,
        RLIMIT_STACK,
        RLIM_INFINITY,
        RUSAGE_CHILDREN,
        RUSAGE_SELF,
    },
    sys_time::timeval,
    time::{
        clock_ids::CLOCK_PROCESS_CPUTIME_ID,
        timespec,
    },
};
use ::syscall::errno::__errno_location;
use ::syslog::trace_syscall;

//==================================================================================================
// Constants
//==================================================================================================

/// Size of the user address space, in which every mapping of a process lies.
const USER_ADDRESS_SPACE_SIZE: usize = USER_END_RAW - USER_BASE_RAW;

/// Number of nanoseconds in a microsecond.
const NANOSECONDS_PER_MICROSECOND: c_long = 1_000;

// Resource limits are computed as `usize` values and then cast to `rlim_t`, which is lossless only
// if `rlim_t` is at least as wide as `usize`.
::static_assert::assert_eq!(::core::mem::size_of::<usize>() <= ::core::mem::size_of::<rlim_t>());

//==================================================================================================
// Standalone Functions
//==================================================================================================

fn valid_priority_selector(which: c_int) -> bool {
    matches!(which, PRIO_PROCESS | PRIO_PGRP | PRIO_USER)
}

///
/// # Description
///
/// Looks up the limit that Nanvix enforces on the consumption of a resource whose limits cannot
/// change: both the soft and the hard limit on that resource.
///
/// # Parameters
///
/// - `resource`: Resource to look up.
///
/// # Returns
///
/// On success, returns the limit on `resource`, which is [`RLIM_INFINITY`] if Nanvix does not
/// limit that resource. Otherwise, returns an error.
///
/// # Errors
///
/// - [`ErrorCode::InvalidArgument`]: `resource` is not a valid resource, or its limits can change.
///
fn resource_limit(resource: c_int) -> Result<rlim_t, Error> {
    let limit: usize = match resource {
        // Nanvix never writes core images.
        RLIMIT_CORE => 0,
        // The heap cannot grow past its capacity, so `malloc()` fails once it is exhausted.
        RLIMIT_DATA => USER_HEAP_CAPACITY,
        // The stack of the initial thread is demand-paged up to this size and cannot grow past it.
        RLIMIT_STACK => USER_STACK_SIZE,
        // The kernel caps the number of processes and threads that may exist at the same time, and
        // every process has at least one thread, so both caps bound the number of processes.
        RLIMIT_NPROC => MAX_PROCESSES.min(MAX_THREADS),
        // Every mapping of a process lies in the user address space.
        RLIMIT_AS => USER_ADDRESS_SPACE_SIZE,
        // Nanvix does not limit CPU time, file sizes, resident set sizes, or locked memory.
        RLIMIT_CPU | RLIMIT_FSIZE | RLIMIT_RSS | RLIMIT_MEMLOCK => return Ok(RLIM_INFINITY),
        _ => return Err(Error::new(ErrorCode::InvalidArgument, "invalid resource")),
    };

    Ok(limit as rlim_t)
}

/// Gets the limits of the calling process on `resource`: the VFS daemon keeps the limits on open
/// files of each process, and the limits on the other resources cannot change.
fn resource_limits(resource: c_int) -> Result<rlimit, Error> {
    match resource {
        RLIMIT_NOFILE => ::syscall::sys::resource::getrlimit(resource),
        _ => resource_limit(resource).map(|limit| rlimit {
            rlim_cur: limit,
            rlim_max: limit,
        }),
    }
}

/// Sets the limits of the calling process on `resource` to `limits` (see [`setrlimit()`]).
fn set_resource_limits(resource: c_int, limits: rlimit) -> Result<(), Error> {
    if resource == RLIMIT_NOFILE {
        return ::syscall::sys::resource::setrlimit(resource, limits);
    }
    let limit: rlim_t = resource_limit(resource)?;
    if limits.rlim_cur > limits.rlim_max {
        return Err(Error::new(ErrorCode::InvalidArgument, "soft limit exceeds hard limit"));
    }
    if (limits.rlim_cur != limit) || (limits.rlim_max != limit) {
        return Err(Error::new(ErrorCode::OperationNotPermitted, "limits cannot change"));
    }

    Ok(())
}

///
/// # Description
///
/// Truncates a CPU time to microsecond resolution, so that it never runs ahead of the clock that it
/// was read from.
///
/// # Parameters
///
/// - `time`: CPU time to truncate.
///
/// # Returns
///
/// The CPU time, truncated to microseconds.
///
fn truncate_to_timeval(time: &timespec) -> timeval {
    // CPU times have nanoseconds below one second, so the microseconds are below one second too.
    timeval {
        tv_sec: time.tv_sec,
        tv_usec: time.tv_nsec / NANOSECONDS_PER_MICROSECOND,
    }
}

///
/// # Description
///
/// Reads the CPU time that the calling process consumed, including that of its terminated threads.
///
/// The time is read from the `CLOCK_PROCESS_CPUTIME_ID` clock and truncated to microsecond
/// resolution, so that it never runs ahead of that clock.
///
/// # Returns
///
/// On success, returns the CPU time that the calling process consumed. Otherwise, returns an error.
///
/// # Errors
///
/// Fails with the error that reading the `CLOCK_PROCESS_CPUTIME_ID` clock fails with.
///
fn process_cpu_time() -> Result<timeval, Error> {
    let mut now: timespec = timespec::default();
    ::syscall::time::clock_gettime(CLOCK_PROCESS_CPUTIME_ID, &mut Some(&mut now))?;
    Ok(truncate_to_timeval(&now))
}

///
/// # Description
///
/// Reads the CPU time that the terminated children of the calling process consumed, counting only
/// the children that it waited for, and including the terminated children that they waited for.
///
/// The time is truncated to microsecond resolution, like that of the calling process.
///
/// # Returns
///
/// On success, returns the CPU time that the terminated children of the calling process consumed.
/// Otherwise, returns an error.
///
/// # Errors
///
/// Fails with the error that reading the CPU time of the terminated children fails with.
///
fn children_cpu_time() -> Result<timeval, Error> {
    let time: timespec = ::syscall::sys::times::children_cpu_time()?;
    Ok(truncate_to_timeval(&time))
}

///
/// # Description
///
/// Measures the resources that a set of processes used.
///
/// Nanvix accounts the CPU time that each process consumes and, when a process waits for a
/// terminated child, the CPU time of that child. However, it does not split CPU time between user
/// and system mode, and it does not account any other resource that [`rusage`] describes. Thus, CPU
/// time is reported as user CPU time, and every other field is zero.
///
/// # Parameters
///
/// - `who`: Set of processes to measure.
///
/// # Returns
///
/// On success, returns the resources that the processes in `who` used. Otherwise, returns an error.
///
/// # Errors
///
/// - [`ErrorCode::InvalidArgument`]: `who` is not a valid set of processes.
/// - Any error that reading the CPU time of the processes in `who` fails with.
///
fn resource_usage(who: c_int) -> Result<rusage, Error> {
    let mut usage: rusage = rusage::default();
    match who {
        RUSAGE_SELF => usage.ru_utime = process_cpu_time()?,
        RUSAGE_CHILDREN => usage.ru_utime = children_cpu_time()?,
        _ => return Err(Error::new(ErrorCode::InvalidArgument, "invalid who")),
    }

    Ok(usage)
}

///
/// # Description
///
/// Gets the limits on the consumption of a resource.
///
/// The soft and hard limits on open files are those of the calling process, which the VFS daemon
/// keeps (see [`setrlimit()`]). The limits on the other resources cannot change, so both are the
/// limit that the system enforces on that resource, or [`RLIM_INFINITY`] if it enforces none.
///
/// # Parameters
///
/// - `resource`: Resource to query.
/// - `rlim`: Storage location for the limits on `resource`.
///
/// # Returns
///
/// Upon successful completion, `0` is returned. Otherwise, `-1` is returned, `errno` is set to
/// indicate the error, and the storage pointed to by `rlim` is left unchanged.
///
/// # Errors
///
/// - `EINVAL`: `resource` is not a valid resource, or `rlim` is a null pointer.
///
/// # Safety
///
/// This function is unsafe because it dereferences a raw pointer.
///
/// It is safe to call this function if `rlim` is either a null pointer or points to a valid
/// [`rlimit`] structure.
///
/// # References
///
/// - https://pubs.opengroup.org/onlinepubs/9799919799/functions/getrlimit.html
///
#[unsafe(no_mangle)]
#[trace_syscall]
pub unsafe extern "C" fn getrlimit(resource: c_int, rlim: *mut rlimit) -> c_int {
    // Look up the limits on `resource` and check for errors.
    let limits: rlimit = match resource_limits(resource) {
        Ok(limits) => limits,
        Err(error) => {
            ::syslog::warn!("getrlimit(): {} (resource={})", error.reason, resource);
            unsafe {
                *__errno_location() = error.code.get();
            }
            return -1;
        },
    };

    // Check if `rlim` is not valid.
    if rlim.is_null() {
        ::syslog::warn!("getrlimit(): rlim is null (resource={})", resource);
        unsafe {
            *__errno_location() = ErrorCode::InvalidArgument.get();
        }
        return -1;
    }

    unsafe {
        *rlim = limits;
    }

    0
}

///
/// # Description
///
/// Sets the limits on the consumption of a resource.
///
/// The VFS daemon keeps the soft and hard limits on open files (`RLIMIT_NOFILE`) of each process,
/// and allocates descriptors only below the soft limit. Either limit may be lowered, also below
/// descriptors that are open, and the soft limit may be raised up to the hard limit, which cannot
/// be raised. A child of `fork()` gets the limits of its parent, and `exec()` keeps them. The
/// limits on the other resources cannot change.
///
/// # Parameters
///
/// - `resource`: Resource whose limits to set.
/// - `rlim`: New limits on `resource`.
///
/// # Returns
///
/// Upon successful completion, `0` is returned. Otherwise, `-1` is returned, `errno` is set to
/// indicate the error, and the limits are left unchanged.
///
/// # Errors
///
/// - `EINVAL`: `resource` is not a valid resource, `rlim` is a null pointer, or the soft limit
///   exceeds the hard limit.
/// - `EPERM`: The hard limit exceeds the current one, or the limits on a resource other than
///   `RLIMIT_NOFILE` differ from the current ones.
///
/// # Safety
///
/// This function is unsafe because it dereferences a raw pointer.
///
/// It is safe to call this function if `rlim` is either a null pointer or points to a valid
/// [`rlimit`] structure.
///
/// # References
///
/// - https://pubs.opengroup.org/onlinepubs/9799919799/functions/getrlimit.html
///
#[unsafe(no_mangle)]
#[trace_syscall]
pub unsafe extern "C" fn setrlimit(resource: c_int, rlim: *const rlimit) -> c_int {
    // Check if `rlim` is valid, and set the limits on `resource`.
    let result: Result<(), Error> = match unsafe { rlim.as_ref() } {
        Some(limits) => set_resource_limits(resource, *limits),
        None => Err(Error::new(ErrorCode::InvalidArgument, "rlim is null")),
    };
    if let Err(error) = result {
        ::syslog::warn!("setrlimit(): {} (resource={})", error.reason, resource);
        unsafe {
            *__errno_location() = error.code.get();
        }
        return -1;
    }

    0
}

#[allow(clippy::missing_safety_doc)]
#[unsafe(no_mangle)]
#[trace_syscall]
pub unsafe extern "C" fn getpriority(which: c_int, _who: c_int) -> c_int {
    if !valid_priority_selector(which) {
        ::syslog::warn!("getpriority(): invalid priority selector (which={})", which);
        unsafe {
            *__errno_location() = ErrorCode::InvalidArgument.get();
        }
        return -1;
    }

    // Nanvix has no process-scheduling-priority concept; report the normal
    // priority (0). Callers (nice, renice, start-stop-daemon) treat 0 as the
    // default nice value.
    ::syslog::debug!("getpriority(): not implemented; reporting normal priority");
    0
}

#[allow(clippy::missing_safety_doc)]
#[unsafe(no_mangle)]
#[trace_syscall]
pub unsafe extern "C" fn setpriority(which: c_int, _who: c_int, _prio: c_int) -> c_int {
    if !valid_priority_selector(which) {
        ::syslog::warn!("setpriority(): invalid priority selector (which={})", which);
        unsafe {
            *__errno_location() = ErrorCode::InvalidArgument.get();
        }
        return -1;
    }

    // Nanvix has no process-scheduling-priority concept; accept and ignore the
    // request so that nice/renice succeed as no-ops rather than hard-failing.
    ::syslog::debug!("setpriority(): not implemented; ignoring");
    0
}

///
/// # Description
///
/// Gets information about the resources that the calling process or its terminated and waited-for
/// children used.
///
/// Nanvix accounts the CPU time that each process consumes, including that of its terminated
/// threads, and, when a process waits for a terminated child, the CPU time of that child, including
/// that of the terminated children that it waited for. However, it does not split CPU time between
/// user and system mode, and it does not account any other resource that [`rusage`] describes. Thus:
///
/// - [`RUSAGE_SELF`] reports the CPU time of the calling process as user CPU time (`ru_utime`),
///   truncated to microseconds.
/// - [`RUSAGE_CHILDREN`] reports the CPU time of the terminated children that the calling process
///   waited for as user CPU time (`ru_utime`), truncated to microseconds.
///
/// Every other field is zero.
///
/// # Parameters
///
/// - `who`: Set of processes to measure, either [`RUSAGE_SELF`] or [`RUSAGE_CHILDREN`].
/// - `r_usage`: Storage location for the resources that the processes in `who` used.
///
/// # Returns
///
/// Upon successful completion, `0` is returned. Otherwise, `-1` is returned, `errno` is set to
/// indicate the error, and the storage pointed to by `r_usage` is left unchanged.
///
/// # Errors
///
/// - `EINVAL`: `who` is not a valid set of processes, or `r_usage` is a null pointer.
///
/// # Safety
///
/// This function is unsafe because it dereferences a raw pointer.
///
/// It is safe to call this function if `r_usage` is either a null pointer or points to a valid
/// [`rusage`] structure.
///
/// # References
///
/// - https://pubs.opengroup.org/onlinepubs/9799919799/functions/getrusage.html
///
#[unsafe(no_mangle)]
#[trace_syscall]
pub unsafe extern "C" fn getrusage(who: c_int, r_usage: *mut rusage) -> c_int {
    // Measure the resources that `who` used and check for errors.
    let usage: rusage = match resource_usage(who) {
        Ok(usage) => usage,
        Err(error) => {
            ::syslog::warn!("getrusage(): {} (who={})", error.reason, who);
            unsafe {
                *__errno_location() = error.code.get();
            }
            return -1;
        },
    };

    // Check if `r_usage` is not valid.
    if r_usage.is_null() {
        ::syslog::warn!("getrusage(): r_usage is null (who={})", who);
        unsafe {
            *__errno_location() = ErrorCode::InvalidArgument.get();
        }
        return -1;
    }

    unsafe {
        *r_usage = usage;
    }

    0
}
