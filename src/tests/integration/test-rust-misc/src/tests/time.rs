// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use ::sys::error::Error;
use ::sysapi::{
    sys_times::tms,
    time::{
        clock_ids::{
            CLOCK_MONOTONIC,
            CLOCK_PROCESS_CPUTIME_ID,
            CLOCK_REALTIME,
            CLOCK_THREAD_CPUTIME_ID,
        },
        timespec,
    },
};
use ::syscall::{
    sys::times as sys_times,
    time,
};

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Epoch seconds at 2025-01-01, well beyond the uptime of a test VM.
const MIN_REALTIME_SECONDS: i64 = 1_735_689_600;

/// Runs all time-related tests.
pub fn run() -> Result<(), Error> {
    test_clock_getres()?;
    test_clock_gettime()?;
    test_nanosleep()?;
    test_times()?;
    Ok(())
}

/// Tests whether we can get the resolution of a clock with `clock_getres()`.
fn test_clock_getres() -> Result<(), Error> {
    // Get the resolution of the monotonic clock and check the result.
    {
        let mut res = timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        time::clock_getres(CLOCK_MONOTONIC, &mut Some(&mut res))?;
        assert!(res.tv_sec >= 0, "clock_getres(CLOCK_MONOTONIC): tv_sec must be non-negative");
        assert!(res.tv_nsec >= 0, "clock_getres(CLOCK_MONOTONIC): tv_nsec must be non-negative");
    }

    // Get the resolution of the real-time clock and check the result.
    {
        let mut res = timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        time::clock_getres(CLOCK_REALTIME, &mut Some(&mut res))?;
        assert!(res.tv_sec >= 0, "clock_getres(CLOCK_REALTIME): tv_sec must be non-negative");
        assert!(res.tv_nsec >= 0, "clock_getres(CLOCK_REALTIME): tv_nsec must be non-negative");
    }

    // Get the resolution of the CPU-time clocks and check the result.
    for clock_id in [CLOCK_PROCESS_CPUTIME_ID, CLOCK_THREAD_CPUTIME_ID] {
        let mut res = timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        time::clock_getres(clock_id, &mut Some(&mut res))?;
        assert!(res.tv_sec >= 0, "clock_getres({clock_id}): tv_sec must be non-negative");
        assert!(res.tv_sec > 0 || res.tv_nsec > 0, "clock_getres({clock_id}): must be non-zero");
        assert!(res.tv_nsec < 1_000_000_000, "clock_getres({clock_id}): must be normalized");
    }

    Ok(())
}

/// Tests whether we can get the current time of a clock with `clock_gettime()`.
fn test_clock_gettime() -> Result<(), Error> {
    // Get the current time of the monotonic clock and check the result.
    {
        let mut ts = timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        time::clock_gettime(CLOCK_MONOTONIC, &mut Some(&mut ts))?;
        assert!(ts.tv_sec >= 0, "clock_gettime(CLOCK_MONOTONIC): tv_sec must be non-negative");
        assert!(ts.tv_sec < MIN_REALTIME_SECONDS, "CLOCK_MONOTONIC must return uptime, not UTC");
        assert!(ts.tv_nsec >= 0, "clock_gettime(CLOCK_MONOTONIC): tv_nsec must be non-negative");
        assert!(ts.tv_nsec < 1_000_000_000, "CLOCK_MONOTONIC: nanoseconds must be normalized");

        for _ in 0..100 {
            let previous = ts;
            time::clock_gettime(CLOCK_MONOTONIC, &mut Some(&mut ts))?;
            assert!(
                ts.tv_sec > previous.tv_sec
                    || (ts.tv_sec == previous.tv_sec && ts.tv_nsec >= previous.tv_nsec),
                "CLOCK_MONOTONIC must not decrease"
            );
        }
    }

    // Get the current time of the real-time clock and check the result.
    {
        let mut ts = timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        time::clock_gettime(CLOCK_REALTIME, &mut Some(&mut ts))?;
        assert!(ts.tv_sec > MIN_REALTIME_SECONDS, "CLOCK_REALTIME must return a current UTC date");
        assert!(ts.tv_nsec >= 0, "clock_gettime(CLOCK_REALTIME): tv_nsec must be non-negative");
        assert!(ts.tv_nsec < 1_000_000_000, "CLOCK_REALTIME: nanoseconds must be normalized");
    }

    // Get the current time of the CPU-time clocks and check that they never decrease.
    for clock_id in [CLOCK_PROCESS_CPUTIME_ID, CLOCK_THREAD_CPUTIME_ID] {
        let mut ts = timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        time::clock_gettime(clock_id, &mut Some(&mut ts))?;
        assert!(ts.tv_sec >= 0, "clock_gettime({clock_id}): tv_sec must be non-negative");
        assert!(ts.tv_nsec >= 0, "clock_gettime({clock_id}): tv_nsec must be non-negative");
        assert!(ts.tv_nsec < 1_000_000_000, "clock_gettime({clock_id}): must be normalized");

        for _ in 0..100 {
            let previous = ts;
            time::clock_gettime(clock_id, &mut Some(&mut ts))?;
            assert!(
                ts.tv_sec > previous.tv_sec
                    || (ts.tv_sec == previous.tv_sec && ts.tv_nsec >= previous.tv_nsec),
                "clock_gettime({clock_id}): CPU time must not decrease"
            );
        }
    }

    Ok(())
}

/// Tests whether we can sleep for a given amount of time with `nanosleep()`.
fn test_nanosleep() -> Result<(), Error> {
    let req = timespec {
        tv_sec: 1,
        tv_nsec: 0,
    };
    time::nanosleep(&req, &mut None)?;
    Ok(())
}

/// Tests whether we can retrieve process times with `times()`.
fn test_times() -> Result<(), Error> {
    // Call `times()` with a buffer and check the result.
    {
        let mut buf = tms {
            tms_utime: 0,
            tms_stime: 0,
            tms_cutime: 0,
            tms_cstime: 0,
        };
        let elapsed = sys_times::times(&mut Some(&mut buf))?;
        let _ = elapsed;
    }

    // Call `times()` without a buffer and check the result.
    {
        let _elapsed = sys_times::times(&mut None)?;
    }

    Ok(())
}
