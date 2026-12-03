// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Configuration
//==================================================================================================

#![allow(non_camel_case_types)]

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    ffi::{
        c_int,
        c_long,
        c_ulong,
    },
    sys_time::timeval,
};
use ::core::mem::size_of;

//==================================================================================================
// Constants
//==================================================================================================

/// CPU time limit, in seconds.
pub const RLIMIT_CPU: c_int = 0;
/// Maximum file size limit.
pub const RLIMIT_FSIZE: c_int = 1;
/// Maximum data segment size limit.
pub const RLIMIT_DATA: c_int = 2;
/// Maximum stack size limit.
pub const RLIMIT_STACK: c_int = 3;
/// Maximum core file size limit.
pub const RLIMIT_CORE: c_int = 4;
/// Maximum resident set size limit.
pub const RLIMIT_RSS: c_int = 5;
/// Maximum number of processes limit.
pub const RLIMIT_NPROC: c_int = 6;
/// Maximum number of open files limit.
pub const RLIMIT_NOFILE: c_int = 7;
/// Maximum locked-in-memory size limit.
pub const RLIMIT_MEMLOCK: c_int = 8;
/// Maximum address space size limit.
pub const RLIMIT_AS: c_int = 9;
/// Number of resource limits.
pub const RLIMIT_NLIMITS: c_int = 10;

/// Unlimited resource value.
pub const RLIM_INFINITY: rlim_t = (!0usize) as c_ulong;
/// Unrepresentable saved soft-limit value.
pub const RLIM_SAVED_CUR: rlim_t = RLIM_INFINITY;
/// Unrepresentable saved hard-limit value.
pub const RLIM_SAVED_MAX: rlim_t = RLIM_INFINITY;

/// Identifies a process.
pub const PRIO_PROCESS: c_int = 0;
/// Identifies a process group.
pub const PRIO_PGRP: c_int = 1;
/// Identifies a user.
pub const PRIO_USER: c_int = 2;

/// Resource usage of the calling process.
pub const RUSAGE_SELF: c_int = 0;
/// Resource usage of the terminated and waited-for children.
pub const RUSAGE_CHILDREN: c_int = -1;

//==================================================================================================
// Types
//==================================================================================================

/// Used for resource limit values.
pub type rlim_t = c_ulong;

//===================================================================================================
// Structures
//===================================================================================================

///
/// # Description
///
#[derive(Debug, Clone, Copy)]
#[repr(C)]
pub struct rlimit {
    /// Soft limit.
    pub rlim_cur: rlim_t,
    /// Hard limit.
    pub rlim_max: rlim_t,
}
::static_assert::assert_eq_size!(rlimit, rlimit::_SIZE);
::static_assert::assert_eq_align!(rlimit, core::mem::align_of::<rlim_t>());

impl rlimit {
    /// Size of `rlim_cur` field, used for static size assertions.
    pub const _RLIM_CUR_SIZE: usize = core::mem::size_of::<rlim_t>();
    /// Size of `rlim_max` field, used for static size assertions.
    pub const _RLIM_MAX_SIZE: usize = core::mem::size_of::<rlim_t>();
    /// Size of the `rlimit` structure, used for static size assertions.
    pub const _SIZE: usize = Self::_RLIM_CUR_SIZE + Self::_RLIM_MAX_SIZE;
}

///
/// # Description
///
/// Resource usage.
///
/// Besides the CPU times that POSIX requires, the structure has the counters of 4.4BSD, which Linux
/// also has, so that portable software that reads them builds.
///
#[derive(Debug, Default, Clone, Copy)]
#[repr(C)]
pub struct rusage {
    /// User CPU time used.
    pub ru_utime: timeval,
    /// System CPU time used.
    pub ru_stime: timeval,
    /// Maximum resident set size.
    pub ru_maxrss: c_long,
    /// Integral shared memory size.
    pub ru_ixrss: c_long,
    /// Integral unshared data size.
    pub ru_idrss: c_long,
    /// Integral unshared stack size.
    pub ru_isrss: c_long,
    /// Page reclaims (soft page faults).
    pub ru_minflt: c_long,
    /// Page faults (hard page faults).
    pub ru_majflt: c_long,
    /// Swaps.
    pub ru_nswap: c_long,
    /// Block input operations.
    pub ru_inblock: c_long,
    /// Block output operations.
    pub ru_oublock: c_long,
    /// IPC messages sent.
    pub ru_msgsnd: c_long,
    /// IPC messages received.
    pub ru_msgrcv: c_long,
    /// Signals received.
    pub ru_nsignals: c_long,
    /// Voluntary context switches.
    pub ru_nvcsw: c_long,
    /// Involuntary context switches.
    pub ru_nivcsw: c_long,
}
::static_assert::assert_eq_size!(rusage, rusage::_SIZE);
::static_assert::assert_eq_align!(rusage, core::mem::align_of::<timeval>());

impl rusage {
    /// Number of CPU-time fields, used for static size assertions.
    const _TIME_FIELDS: usize = 2;
    /// Number of counter fields, used for static size assertions.
    const _COUNTER_FIELDS: usize = 14;
    /// Size of the `rusage` structure, used for static size assertions.
    pub const _SIZE: usize =
        Self::_TIME_FIELDS * size_of::<timeval>() + Self::_COUNTER_FIELDS * size_of::<c_long>();
}
