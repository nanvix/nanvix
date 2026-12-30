// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::pm::ProcessIdentifier;

//==================================================================================================
// Types
//==================================================================================================

///
/// # Description
///
/// A signal set.
///
/// A signal set is a 64-bit bitmask in which bit `n - 1` represents signal `n` (signal numbers run
/// from `1` to [`SIG_MAX`]). This matches the `sigset_t` convention used by the user-space
/// `<signal.h>` shims, so a set crosses the kernel-call boundary unchanged.
///
pub type SigSet = ::sysapi::signal::sigset_t;

//==================================================================================================
// Constants
//==================================================================================================

/// Maximum supported signal number. Signal numbers are `1..=SIG_MAX`.
pub const SIG_MAX: usize = ::sysapi::signal::SIG_MAX as usize;

/// Lowest realtime signal number. A realtime signal queues each of its instances, while an instance
/// of a lower-numbered (standard) signal that is already pending coalesces with it.
pub const SIGRTMIN: usize = ::sysapi::signal::SIGRTMIN as usize;

/// Maximum number of instances of signals with information that are queued to a process at once.
pub const SIGQUEUE_MAX: usize = ::sysapi::limits::SIGQUEUE_MAX;

pub use ::sysapi::signal::{
    sigval,
    SA_NODEFER,
    SA_RESETHAND,
    SA_RESTART,
    SA_SIGINFO,
    SIG_BLOCK,
    SIG_DFL,
    SIG_IGN,
    SIG_SETMASK,
    SIG_UNBLOCK,
    SI_ASYNCIO,
    SI_MESGQ,
    SI_QUEUE,
    SI_USER,
};

/// Signal number of `SIGKILL`, which can never be caught, blocked, or ignored.
pub const SIGKILL: usize = ::sysapi::signal::SIGKILL as usize;

/// Signal number of `SIGSTOP`, which can never be caught, blocked, or ignored.
pub const SIGSTOP: usize = ::sysapi::signal::SIGSTOP as usize;

// Standard signal numbers. These mirror the values declared in `<signal.h>` and back the kernel's
// default-action table. `SIGKILL` (9) and `SIGSTOP` (19) are defined above because they are also
// referenced as the uncatchable signals.

/// Hangup.
pub const SIGHUP: usize = ::sysapi::signal::SIGHUP as usize;
/// Terminal interrupt.
pub const SIGINT: usize = ::sysapi::signal::SIGINT as usize;
/// Terminal quit.
pub const SIGQUIT: usize = ::sysapi::signal::SIGQUIT as usize;
/// Illegal instruction.
pub const SIGILL: usize = ::sysapi::signal::SIGILL as usize;
/// Trace/breakpoint trap.
pub const SIGTRAP: usize = ::sysapi::signal::SIGTRAP as usize;
/// Process abort.
pub const SIGABRT: usize = ::sysapi::signal::SIGABRT as usize;
/// Bus error.
pub const SIGBUS: usize = ::sysapi::signal::SIGBUS as usize;
/// Erroneous arithmetic operation.
pub const SIGFPE: usize = ::sysapi::signal::SIGFPE as usize;
/// User-defined signal 1.
pub const SIGUSR1: usize = ::sysapi::signal::SIGUSR1 as usize;
/// Invalid memory reference.
pub const SIGSEGV: usize = ::sysapi::signal::SIGSEGV as usize;
/// User-defined signal 2.
pub const SIGUSR2: usize = ::sysapi::signal::SIGUSR2 as usize;
/// Write on a pipe with no reader.
pub const SIGPIPE: usize = ::sysapi::signal::SIGPIPE as usize;
/// Alarm clock.
pub const SIGALRM: usize = ::sysapi::signal::SIGALRM as usize;
/// Termination request.
pub const SIGTERM: usize = ::sysapi::signal::SIGTERM as usize;
/// Child process stopped or terminated.
pub const SIGCHLD: usize = ::sysapi::signal::SIGCHLD as usize;
/// Continue if stopped.
pub const SIGCONT: usize = ::sysapi::signal::SIGCONT as usize;
/// Terminal stop.
pub const SIGTSTP: usize = ::sysapi::signal::SIGTSTP as usize;
/// Background process attempting read.
pub const SIGTTIN: usize = ::sysapi::signal::SIGTTIN as usize;
/// Background process attempting write.
pub const SIGTTOU: usize = ::sysapi::signal::SIGTTOU as usize;
/// Urgent condition on socket.
pub const SIGURG: usize = ::sysapi::signal::SIGURG as usize;
/// CPU time limit exceeded.
pub const SIGXCPU: usize = ::sysapi::signal::SIGXCPU as usize;
/// File size limit exceeded.
pub const SIGXFSZ: usize = ::sysapi::signal::SIGXFSZ as usize;
/// Virtual timer expired.
pub const SIGVTALRM: usize = ::sysapi::signal::SIGVTALRM as usize;
/// Profiling timer expired.
pub const SIGPROF: usize = ::sysapi::signal::SIGPROF as usize;
/// Window size change.
pub const SIGWINCH: usize = ::sysapi::signal::SIGWINCH as usize;
/// I/O now possible.
pub const SIGIO: usize = ::sysapi::signal::SIGIO as usize;
/// Bad system call.
pub const SIGSYS: usize = ::sysapi::signal::SIGSYS as usize;

//==================================================================================================
// Structures
//==================================================================================================

///
/// # Description
///
/// Signal action structure exchanged with the `sigaction()` kernel call.
///
/// The field layout mirrors the C `struct sigaction` declared in `<signal.h>` and the
/// `sigaction_t` type used by the user-space signal shims, so the structure is copied across the
/// kernel-call boundary without any translation. The handler fields are pointer-sized integers
/// rather than function pointers because `<signal.h>` uses non-function sentinels ([`SIG_DFL`] and
/// [`SIG_IGN`]); the kernel never calls through these values, it only stores and returns them.
///
#[repr(C)]
#[derive(Debug, Copy, Clone, Default)]
pub struct SigAction {
    /// Signal handler: [`SIG_DFL`], [`SIG_IGN`], or the address of a user-space handler.
    pub sa_handler: usize,
    /// Additional signals to block while the handler runs.
    pub sa_mask: SigSet,
    /// Handler flags (`SA_SIGINFO`, `SA_RESTART`, `SA_NODEFER`, `SA_RESETHAND`, ...).
    pub sa_flags: i32,
    /// Extended handler slot, used by the C ABI when `SA_SIGINFO` is set. The kernel uses this
    /// slot as the handler entry when [`SA_SIGINFO`] is present.
    pub sa_sigaction: usize,
}

///
/// # Description
///
/// Information about a signal that the `sigtimedwait()` kernel call takes, which the C library
/// copies into the `siginfo_t` of `sigwaitinfo()` and `sigtimedwait()`.
///
/// The fields are ordered so that the structure has no padding, which would carry kernel data to
/// user space.
///
#[repr(C)]
#[derive(Debug, Copy, Clone, Default, PartialEq, Eq)]
pub struct SigInfo {
    /// Signal number.
    pub signo: u32,
    /// Origin of the signal (`si_code`): `SI_USER` for `kill()`, `SI_QUEUE` for `sigqueue()`,
    /// `SI_TIMER` for the expiration of a timer, or `SI_MESGQ` or `SI_ASYNCIO` for a notification
    /// of the C library. A signal posted without information reports `SI_USER`.
    pub code: i32,
    /// Value that accompanies the signal (`si_value`): the value of the timer for `SI_TIMER`, the
    /// value of the sender for the other origins, and zero for a signal without one.
    pub value: u64,
    /// Process that sent the signal (`si_pid`), or zero if it is unknown.
    pub pid: i32,
    /// Real user of the process that sent the signal (`si_uid`). Every process runs as the root
    /// user, so it is always zero.
    pub uid: u32,
}

// The size of the information is the sum of the sizes of its fields, so it has no padding.
::static_assert::assert_eq_size!(
    SigInfo,
    3 * ::core::mem::size_of::<u32>()
        + ::core::mem::size_of::<i32>()
        + ::core::mem::size_of::<u64>()
);

///
/// # Description
///
/// Signal that the `sigqueue()` kernel call posts to a process, with the information that the
/// receiver reports in a `siginfo_t`.
///
/// User space passes the value as the C `union sigval` (`V` is `sigval`), which is copied without
/// being read: a caller may set only one of its members. The kernel reads the same bytes from user
/// memory as a `usize`, the default `V`, as for a [`TimerEvent`](crate::pm::TimerEvent). The fields
/// are ordered so that the structure has no padding.
///
#[repr(C)]
#[derive(Debug, Copy, Clone, Default, PartialEq, Eq)]
pub struct SigQueueRequest<V = usize> {
    /// Process to signal.
    pub target: ProcessIdentifier,
    /// Process that sends the signal (`si_pid`): the calling process, unless a process that holds
    /// the process-management capability relays the signal of another one.
    pub sender: ProcessIdentifier,
    /// Signal number, or zero to check only that the signal may be sent.
    pub signo: u32,
    /// Origin of the signal (`si_code`): `SI_USER` for a relayed `kill()`, `SI_QUEUE` for
    /// `sigqueue()`, or `SI_MESGQ` or `SI_ASYNCIO` for a notification of the C library.
    pub code: i32,
    /// Value that accompanies the signal (`si_value`).
    pub value: V,
}

// The size of the request is the sum of the sizes of its fields, so it has no padding.
::static_assert::assert_eq_size!(
    SigQueueRequest,
    2 * ::core::mem::size_of::<ProcessIdentifier>()
        + ::core::mem::size_of::<u32>()
        + ::core::mem::size_of::<i32>()
        + ::core::mem::size_of::<usize>()
);
