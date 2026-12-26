// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Counters of `perf_event_open()` in counting mode.

use super::{
    CYCLES,
    INSTRUCTIONS,
    Status,
    Value,
};
use ::libc::{
    c_int,
    c_long,
    c_ulong,
    pid_t,
};
use ::std::{
    fs::{
        self,
        File,
    },
    io::{
        self,
        Read,
    },
    os::fd::{
        FromRawFd,
        OwnedFd,
    },
    thread,
};
use ::tokio::{
    process::{
        Child,
        Command,
    },
    runtime::{
        EnterGuard,
        Handle,
    },
};

/// Size of the first version of `struct perf_event_attr` (`PERF_ATTR_SIZE_VER0`), which has every
/// field that the counters need, and which every kernel with perf events accepts.
const PERF_ATTR_SIZE_VER0: u32 = 64;

// Types of events, and events of these types.
const PERF_TYPE_HARDWARE: u32 = 0;
const PERF_TYPE_SOFTWARE: u32 = 1;
const PERF_COUNT_HW_CPU_CYCLES: u64 = 0;
const PERF_COUNT_HW_INSTRUCTIONS: u64 = 1;
const PERF_COUNT_HW_CACHE_MISSES: u64 = 3;
const PERF_COUNT_HW_BRANCH_MISSES: u64 = 5;
const PERF_COUNT_SW_TASK_CLOCK: u64 = 1;

// Format of a read: the count, then the times during which the counter was enabled and running.
const PERF_FORMAT_TOTAL_TIME_ENABLED: u64 = 1 << 0;
const PERF_FORMAT_TOTAL_TIME_RUNNING: u64 = 1 << 1;

// Flags of `struct perf_event_attr`. The threads and processes that a thread starts inherit its
// counters, and a counter enabled on exec starts to count when a process that has it calls exec().
const ATTR_DISABLED: u64 = 1 << 0;
const ATTR_INHERIT: u64 = 1 << 1;
const ATTR_EXCLUDE_KERNEL: u64 = 1 << 5;
const ATTR_EXCLUDE_HV: u64 = 1 << 6;
const ATTR_ENABLE_ON_EXEC: u64 = 1 << 12;

// Arguments of `perf_event_open()`. Close-on-exec keeps the file descriptors out of the processes
// that the benchmark spawns.
const CALLING_THREAD: pid_t = 0;
const ANY_CPU: c_int = -1;
const NO_GROUP: c_int = -1;
const PERF_FLAG_FD_CLOEXEC: c_ulong = 1 << 3;

/// File that tells which counters unprivileged users may open.
const PARANOID_PATH: &str = "/proc/sys/kernel/perf_event_paranoid";

/// Counters of the default set.
const EVENTS: [Event; 5] = [
    Event::new(CYCLES, PERF_TYPE_HARDWARE, PERF_COUNT_HW_CPU_CYCLES),
    Event::new(INSTRUCTIONS, PERF_TYPE_HARDWARE, PERF_COUNT_HW_INSTRUCTIONS),
    Event::new("cache-misses", PERF_TYPE_HARDWARE, PERF_COUNT_HW_CACHE_MISSES),
    Event::new("branch-misses", PERF_TYPE_HARDWARE, PERF_COUNT_HW_BRANCH_MISSES),
    // CPU time, which works even where the CPU exposes no hardware event.
    Event::new("task-clock (ns)", PERF_TYPE_SOFTWARE, PERF_COUNT_SW_TASK_CLOCK),
];

/// `struct perf_event_attr`, up to its first version.
#[repr(C)]
#[derive(Default)]
struct PerfEventAttr {
    /// Type of the event (`type`).
    kind: u32,
    size: u32,
    config: u64,
    sample_period: u64,
    sample_type: u64,
    read_format: u64,
    flags: u64,
    wakeup_events: u32,
    bp_type: u32,
    config1: u64,
}

const _: () = assert!(::std::mem::size_of::<PerfEventAttr>() == PERF_ATTR_SIZE_VER0 as usize);

/// Event that a counter counts: the name of the counter, and the type and config of the event.
#[derive(Clone, Copy, Debug)]
struct Event {
    name: &'static str,
    kind: u32,
    config: u64,
}

/// Counters that the host supports, and whether they count user mode only.
#[derive(Clone, Debug)]
pub(super) struct Config {
    events: Vec<Event>,
    user_only: bool,
}

/// Open counters of the calling thread, one for each supported event.
pub(super) struct Counters(Vec<File>);

impl Event {
    /// Creates an event.
    const fn new(name: &'static str, kind: u32, config: u64) -> Self {
        Self { name, kind, config }
    }

    /// Opens a counter of this event for the calling thread, in user mode only if `user_only`,
    /// which the threads and processes that the thread starts afterwards inherit. A counter
    /// `for_exec` counts nothing until a process that inherits it calls `exec()`.
    fn open(&self, user_only: bool, for_exec: bool) -> io::Result<File> {
        let mut flags: u64 = ATTR_INHERIT;
        if user_only {
            flags |= ATTR_EXCLUDE_KERNEL | ATTR_EXCLUDE_HV;
        }
        if for_exec {
            flags |= ATTR_DISABLED | ATTR_ENABLE_ON_EXEC;
        }
        let attr: PerfEventAttr = PerfEventAttr {
            kind: self.kind,
            size: PERF_ATTR_SIZE_VER0,
            config: self.config,
            read_format: PERF_FORMAT_TOTAL_TIME_ENABLED | PERF_FORMAT_TOTAL_TIME_RUNNING,
            flags,
            ..PerfEventAttr::default()
        };
        // SAFETY: `attr` is a valid `struct perf_event_attr` of `attr.size` bytes, which the kernel
        // only reads.
        let fd: c_long = unsafe {
            ::libc::syscall(
                ::libc::SYS_perf_event_open,
                &raw const attr,
                CALLING_THREAD,
                ANY_CPU,
                NO_GROUP,
                PERF_FLAG_FD_CLOEXEC,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let fd: c_int = c_int::try_from(fd).map_err(io::Error::other)?;
        // SAFETY: the kernel returned a new file descriptor, which nothing else owns.
        Ok(File::from(unsafe { OwnedFd::from_raw_fd(fd) }))
    }
}

impl Counters {
    /// Opens the counters of the calling thread (see [`Event::open()`]).
    fn open(config: &Config, for_exec: bool) -> Result<Self, String> {
        config
            .events
            .iter()
            .map(|event| {
                event
                    .open(config.user_only, for_exec)
                    .map_err(|error| format!("cannot open {}: {error}", event.name))
            })
            .collect::<Result<_, _>>()
            .map(Self)
    }

    /// Opens the counters of the calling thread, which count the whole process if no other thread
    /// runs yet: every thread that starts afterwards inherits them.
    pub(super) fn current_process(config: &Config) -> Result<Self, String> {
        Self::open(config, false)
    }

    /// Reads the counters, which the kernel sums over the threads and processes that inherited
    /// them.
    pub(super) fn read(&self) -> Result<Vec<Value>, String> {
        let read = |mut file: &File| -> io::Result<Value> {
            let mut bytes: [u8; 24] = [0; 24];
            file.read_exact(&mut bytes)?;
            let word = |index: usize| -> u64 {
                u64::from_ne_bytes(bytes[index * 8..][..8].try_into().unwrap_or_default())
            };
            Ok(Value::new(word(0), word(1), word(2)))
        };
        self.0
            .iter()
            .map(read)
            .collect::<io::Result<_>>()
            .map_err(|error| format!("cannot read the counters: {error}"))
    }
}

/// Finds out which counters of the default set the host supports: in user and kernel mode if
/// `perf_event_paranoid` allows it, or else in user mode only.
pub(super) fn probe() -> super::Config {
    let paranoid: Option<i32> = fs::read_to_string(PARANOID_PATH)
        .ok()
        .and_then(|level| level.trim().parse().ok());
    // Users without CAP_PERFMON may count kernel mode only if perf_event_paranoid is at most 1.
    let user_only: bool = paranoid.is_none_or(|level| level > 1);
    let mode: &str = if user_only {
        "user mode only"
    } else {
        "user and kernel mode"
    };
    let paranoid: String =
        paranoid.map_or_else(|| "unknown".to_string(), |level| level.to_string());
    let mut events: Vec<Event> = Vec::new();
    let statuses: Vec<Status> = EVENTS
        .iter()
        .map(|event| match event.open(user_only, true) {
            Ok(_) => {
                events.push(*event);
                Status(event.name, Ok(format!("{mode} (perf_event_paranoid={paranoid})")))
            },
            Err(error) => {
                let reason: String = format!("{error} (perf_event_paranoid={paranoid})");
                Status(event.name, Err((reason, hint(&error))))
            },
        })
        .collect();
    super::Config {
        platform: Config { events, user_only },
        statuses,
        mode,
    }
}

/// Spawns a command, with counters that count its process from its `exec()` on.
pub(super) fn spawn(
    config: &Config,
    command: &mut Command,
) -> io::Result<(Child, Result<Counters, String>)> {
    // The child inherits the counters of the thread that spawns it, which count nothing until it
    // calls exec(), and thus none of the work of the benchmark. Every process that this thread
    // spawned later would inherit them too, so it is a thread of their own, which exits at once.
    let runtime: Handle = Handle::try_current().map_err(io::Error::other)?;
    thread::scope(|scope| {
        thread::Builder::new()
            .spawn_scoped(scope, || {
                let _runtime: EnterGuard = runtime.enter();
                let counters: Result<Counters, String> = Counters::open(config, true);
                command.spawn().map(|child| (child, counters))
            })?
            .join()
            .map_err(|_| io::Error::other("the thread that spawns the process panicked"))?
    })
}

/// Returns a hint on how to make a counter available, given why it is not.
fn hint(error: &io::Error) -> Option<&'static str> {
    match error.raw_os_error()? {
        ::libc::EACCES | ::libc::EPERM => Some(
            "set kernel.perf_event_paranoid to 2 or less (1 or less for kernel mode) or grant \
             CAP_PERFMON, and allow perf_event_open() in the seccomp profile of a container",
        ),
        ::libc::ENOENT | ::libc::ENODEV | ::libc::EOPNOTSUPP => {
            Some("the CPU exposes no such event to this host (e.g., a VM without PMU passthrough)")
        },
        ::libc::ENOSYS => Some("the kernel, or a seccomp filter, does not provide perf events"),
        _ => None,
    }
}

#[cfg(test)]
mod tests;
