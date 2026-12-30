// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Modules
//==================================================================================================

mod capability;
mod execv_args;
mod gid;
mod host_signal;
mod pid;
mod signal;
mod sync;
mod thread_create_args;
mod tid;
mod timer;
mod uid;

//==================================================================================================
// Exports
//==================================================================================================

pub use capability::Capability;
pub use execv_args::ExecvArgs;
pub use gid::GroupIdentifier;
pub use host_signal::{
    HostSignalRequest,
    HostSignalResponse,
};
pub use pid::ProcessIdentifier;
pub use signal::{
    sigval,
    SigAction,
    SigInfo,
    SigQueueRequest,
    SigSet,
    SA_NODEFER,
    SA_RESETHAND,
    SA_RESTART,
    SA_SIGINFO,
    SIGABRT,
    SIGALRM,
    SIGBUS,
    SIGCHLD,
    SIGCONT,
    SIGFPE,
    SIGHUP,
    SIGILL,
    SIGINT,
    SIGIO,
    SIGKILL,
    SIGPIPE,
    SIGPROF,
    SIGQUEUE_MAX,
    SIGQUIT,
    SIGRTMIN,
    SIGSEGV,
    SIGSTOP,
    SIGSYS,
    SIGTERM,
    SIGTRAP,
    SIGTSTP,
    SIGTTIN,
    SIGTTOU,
    SIGURG,
    SIGUSR1,
    SIGUSR2,
    SIGVTALRM,
    SIGWINCH,
    SIGXCPU,
    SIGXFSZ,
    SIG_BLOCK,
    SIG_DFL,
    SIG_IGN,
    SIG_MAX,
    SIG_SETMASK,
    SIG_UNBLOCK,
    SI_ASYNCIO,
    SI_MESGQ,
    SI_QUEUE,
    SI_USER,
};
pub use sync::{
    ConditionAddress,
    MutexAddress,
};
pub use thread_create_args::{
    RawThreadCreateArgs,
    ThreadCreateArgs,
};
pub use tid::ThreadIdentifier;
pub use timer::{
    RawTimerSpec,
    TimerEvent,
    TimerSpec,
    TimerWaitOutcome,
    TimerWaitRequest,
    CLOCK_MONOTONIC,
    CLOCK_PROCESS_CPUTIME_ID,
    CLOCK_REALTIME,
    DELAYTIMER_MAX,
    SIGEV_NONE,
    SIGEV_SIGNAL,
    SIGEV_THREAD,
    SI_TIMER,
    TIMER_ABSTIME,
    TIMER_MAX,
};
pub use uid::UserIdentifier;

//==================================================================================================
// Constants
//==================================================================================================

/// Maximum number of bytes that a single `getentropy()` request may ask for.
pub const GETENTROPY_MAX: usize = ::sysapi::limits::GETENTROPY_MAX;
