/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

//==================================================================================================
// Imports
//==================================================================================================

#include "common.h"
#include <assert.h>
#include <errno.h>
#include <stdio.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

//==================================================================================================
// Standalone Functions
//==================================================================================================

// Epoch seconds at 2025-01-01, well beyond the uptime of a test VM.
static const time_t MIN_REALTIME_SECONDS = 1735689600;

// CPU time that the busy loop must consume (10 ms).
static const long long SPIN_CPU_NS = 10000000LL;

// Wall-clock bound for the busy loop (10 s).
static const long long SPIN_DEADLINE_NS = 10000000000LL;

// Duration of the sleep that must not be charged as CPU time (200 ms).
static const long long SLEEP_NS = 200000000LL;

// Reads a clock and returns its value in nanoseconds.
static long long read_clock_ns(clockid_t clock_id)
{
    struct timespec ts = {0};
    assert(clock_gettime(clock_id, &ts) == 0);
    assert(ts.tv_nsec >= 0);
    assert(ts.tv_nsec < 1000000000);
    return ((long long)ts.tv_sec * 1000000000LL) + ts.tv_nsec;
}

// Tests the semantics of the CPU-time clocks.
static void test_cputime_clocks(void)
{
    // CPU-time clocks never decrease, and the calling thread never exceeds its process.
    long long previous_process_ns = read_clock_ns(CLOCK_PROCESS_CPUTIME_ID);
    long long previous_thread_ns = read_clock_ns(CLOCK_THREAD_CPUTIME_ID);
    for (int i = 0; i < 100; i++)
    {
        long long thread_ns = read_clock_ns(CLOCK_THREAD_CPUTIME_ID);
        long long process_ns = read_clock_ns(CLOCK_PROCESS_CPUTIME_ID);
        assert(thread_ns >= previous_thread_ns);
        assert(process_ns >= previous_process_ns);
        assert(thread_ns <= process_ns);
        previous_thread_ns = thread_ns;
        previous_process_ns = process_ns;
    }

    // Busy work is charged to both clocks.
    long long process_start_ns = read_clock_ns(CLOCK_PROCESS_CPUTIME_ID);
    long long thread_start_ns = read_clock_ns(CLOCK_THREAD_CPUTIME_ID);
    long long deadline_ns = read_clock_ns(CLOCK_MONOTONIC) + SPIN_DEADLINE_NS;
    while ((read_clock_ns(CLOCK_THREAD_CPUTIME_ID) - thread_start_ns) < SPIN_CPU_NS)
    {
        assert(read_clock_ns(CLOCK_MONOTONIC) < deadline_ns);
    }
    assert((read_clock_ns(CLOCK_PROCESS_CPUTIME_ID) - process_start_ns) >= SPIN_CPU_NS);

    // Time spent asleep is not charged. Both deltas are compared against the same measured interval,
    // so host descheduling of the vCPU, which is charged as CPU time, cannot fail the check.
    struct timespec request = {
        .tv_sec = 0,
        .tv_nsec = SLEEP_NS,
    };
    long long monotonic_start_ns = read_clock_ns(CLOCK_MONOTONIC);
    process_start_ns = read_clock_ns(CLOCK_PROCESS_CPUTIME_ID);
    assert(nanosleep(&request, NULL) == 0);
    long long process_delta_ns = read_clock_ns(CLOCK_PROCESS_CPUTIME_ID) - process_start_ns;
    long long monotonic_delta_ns = read_clock_ns(CLOCK_MONOTONIC) - monotonic_start_ns;
    assert(monotonic_delta_ns >= SLEEP_NS);
    assert(process_delta_ns <= (monotonic_delta_ns - (SLEEP_NS / 2)));

    // clock() reports the CPU time of the process.
    clock_t ticks = clock();
    assert(ticks != (clock_t)-1);
    assert(ticks <= (read_clock_ns(CLOCK_PROCESS_CPUTIME_ID) / (1000000000LL / CLOCKS_PER_SEC)));
    assert(ticks >= (SPIN_CPU_NS / (1000000000LL / CLOCKS_PER_SEC)));

    // clock_getcpuclockid() names the CPU-time clock of the calling process, which is readable.
    clockid_t clock_id = 0;
    assert(clock_getcpuclockid(0, &clock_id) == 0);
    clockid_t self_clock_id = 0;
    assert(clock_getcpuclockid(getpid(), &self_clock_id) == 0);
    assert(self_clock_id == clock_id);
    assert(read_clock_ns(clock_id) >= SPIN_CPU_NS);
    struct timespec res = {0};
    assert(clock_getres(clock_id, &res) == 0);
    assert(res.tv_sec > 0 || res.tv_nsec > 0);
    assert(clock_getcpuclockid(-1, &clock_id) == ESRCH);

    // The process CPU-time clocks option is reported at runtime.
    assert(sysconf(_SC_CPUTIME) == _POSIX_CPUTIME);
}

// Tests whether we can get the current time of a clock with `clock_gettime()`.
void test_clock_gettime(void)
{
    fprintf(stderr, "testing clock_gettime() ... ");

    struct timespec ts = {0};

    // Get the current time of the monotonic clock and check the result.
    memset(&ts, 0, sizeof(ts));
    assert(clock_gettime(CLOCK_MONOTONIC, &ts) == 0);
    assert(ts.tv_sec >= 0);
    assert(ts.tv_sec < MIN_REALTIME_SECONDS);
    assert(ts.tv_nsec >= 0);
    assert(ts.tv_nsec < 1000000000);

    struct timespec previous = ts;
    for (int i = 0; i < 100; i++)
    {
        assert(clock_gettime(CLOCK_MONOTONIC, &ts) == 0);
        assert(ts.tv_sec > previous.tv_sec ||
               (ts.tv_sec == previous.tv_sec && ts.tv_nsec >= previous.tv_nsec));
        previous = ts;
    }

    // Get the current time of the real-time clock and check the result.
    memset(&ts, 0, sizeof(ts));
    assert(clock_gettime(CLOCK_REALTIME, &ts) == 0);
    assert(ts.tv_sec > MIN_REALTIME_SECONDS);
    assert(ts.tv_nsec >= 0);
    assert(ts.tv_nsec < 1000000000);

    // Get the current time of the process CPU-time clock and check the result.
    memset(&ts, 0, sizeof(ts));
    assert(clock_gettime(CLOCK_PROCESS_CPUTIME_ID, &ts) == 0);
    assert(ts.tv_sec >= 0);
    assert(ts.tv_nsec >= 0);
    assert(ts.tv_nsec < 1000000000);

    // Get the current time of the thread CPU-time clock and check the result.
    memset(&ts, 0, sizeof(ts));
    assert(clock_gettime(CLOCK_THREAD_CPUTIME_ID, &ts) == 0);
    assert(ts.tv_sec >= 0);
    assert(ts.tv_nsec >= 0);
    assert(ts.tv_nsec < 1000000000);

    test_cputime_clocks();

    fprintf(stderr, "passed\n");
}