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
#include <signal.h>
#include <stddef.h>
#include <stdio.h>
#include <time.h>
#include <unistd.h>

//==================================================================================================
// Constants
//==================================================================================================

// Number of nanoseconds in a second.
#define NANOSECONDS_PER_SECOND 1000000000LL

// Interval of the sleeps that run to completion, in nanoseconds.
#define SHORT_SLEEP_NSEC 100000000L

// Interval of the sleeps that a signal interrupts, in seconds.
#define LONG_SLEEP_SEC 5

// Delay after which an alarm interrupts a long sleep, in seconds.
#define ALARM_DELAY_SEC 1

// Identifier that names no clock.
#define UNKNOWN_CLOCK_ID 1000

//==================================================================================================
// Private Variables
//==================================================================================================

// Number of caught SIGALRM signals.
static volatile sig_atomic_t alarm_count = 0;

//==================================================================================================
// Private Functions
//==================================================================================================

// Counts caught SIGALRM signals.
static void handle_alarm(int signum)
{
    (void)signum;
    alarm_count++;
}

// Returns the number of nanoseconds from `start` to `end`, which is negative if `end` comes first.
static long long diff_ns(const struct timespec *start, const struct timespec *end)
{
    return ((long long)end->tv_sec - (long long)start->tv_sec) * NANOSECONDS_PER_SECOND +
           ((long long)end->tv_nsec - (long long)start->tv_nsec);
}

// Returns `time` advanced by `nsec` nanoseconds, where `nsec` is below one second.
static struct timespec add_ns(struct timespec time, long nsec)
{
    time.tv_nsec += nsec;
    if (time.tv_nsec >= NANOSECONDS_PER_SECOND) {
        time.tv_sec++;
        time.tv_nsec -= NANOSECONDS_PER_SECOND;
    }
    return (time);
}

// Checks that a relative sleep suspends the caller for at least the requested interval, as measured
// by the clock that the sleep is measured against.
static void check_relative_sleep(clockid_t clock_id)
{
    const struct timespec req = {.tv_sec = 0, .tv_nsec = SHORT_SLEEP_NSEC};
    struct timespec before = {0, 0};
    struct timespec after = {0, 0};

    assert(clock_gettime(clock_id, &before) == 0);
    assert(clock_nanosleep(clock_id, 0, &req, NULL) == 0);
    assert(clock_gettime(clock_id, &after) == 0);
    assert(diff_ns(&before, &after) >= SHORT_SLEEP_NSEC);
}

// Checks that an absolute sleep suspends the caller until the clock reaches the requested time, and
// that it returns right away if that time has already passed.
static void check_absolute_sleep(clockid_t clock_id)
{
    struct timespec before = {0, 0};
    struct timespec after = {0, 0};

    assert(clock_gettime(clock_id, &before) == 0);
    const struct timespec deadline = add_ns(before, SHORT_SLEEP_NSEC);
    assert(clock_nanosleep(clock_id, TIMER_ABSTIME, &deadline, NULL) == 0);
    assert(clock_gettime(clock_id, &after) == 0);
    assert(diff_ns(&deadline, &after) >= 0);

    // An absolute time that has already passed returns right away. The bound is generous, so that a
    // busy host does not fail the check.
    assert(clock_gettime(clock_id, &before) == 0);
    assert(clock_nanosleep(clock_id, TIMER_ABSTIME, &deadline, NULL) == 0);
    assert(clock_gettime(clock_id, &after) == 0);
    assert(diff_ns(&before, &after) < NANOSECONDS_PER_SECOND);
}

// Checks that invalid requests fail with an error number, which is returned rather than stored in
// `errno`.
static void check_invalid_requests(void)
{
    const struct timespec req = {.tv_sec = 0, .tv_nsec = SHORT_SLEEP_NSEC};
    const struct timespec invalid_reqs[] = {
        {.tv_sec = 0, .tv_nsec = -1},
        {.tv_sec = 0, .tv_nsec = NANOSECONDS_PER_SECOND},
        {.tv_sec = -1, .tv_nsec = 0},
    };
    const int flags[] = {0, TIMER_ABSTIME};

    // The number of seconds must not be negative, and the number of nanoseconds must be in
    // [0, 1000000000).
    for (size_t i = 0; i < sizeof(flags) / sizeof(flags[0]); i++) {
        for (size_t j = 0; j < sizeof(invalid_reqs) / sizeof(invalid_reqs[0]); j++) {
            errno = 0;
            assert(clock_nanosleep(CLOCK_MONOTONIC, flags[i], &invalid_reqs[j], NULL) == EINVAL);
            assert(errno == 0);
        }
    }

    // The request is mandatory.
    assert(clock_nanosleep(CLOCK_MONOTONIC, 0, NULL, NULL) == EFAULT);

    // Unknown clocks and the CPU-time clock of the calling thread are invalid, and sleeping on the
    // CPU-time clock of the calling process is not supported.
    assert(clock_nanosleep(UNKNOWN_CLOCK_ID, 0, &req, NULL) == EINVAL);
    assert(clock_nanosleep(CLOCK_THREAD_CPUTIME_ID, 0, &req, NULL) == EINVAL);
    assert(clock_nanosleep(CLOCK_PROCESS_CPUTIME_ID, 0, &req, NULL) == ENOTSUP);
    clockid_t process_clock_id = 0;
    assert(clock_getcpuclockid(0, &process_clock_id) == 0);
    assert(clock_nanosleep(process_clock_id, 0, &req, NULL) == ENOTSUP);
}

// Checks that a caught signal interrupts a relative sleep, which then stores the unslept interval
// in `rem`, even if `rem` is the same object as `req`.
static void check_interrupted_relative_sleep(void)
{
    struct timespec interval = {.tv_sec = LONG_SLEEP_SEC, .tv_nsec = 0};
    struct timespec before = {0, 0};
    struct timespec after = {0, 0};
    const sig_atomic_t alarms = alarm_count;

    assert(alarm(ALARM_DELAY_SEC) == 0);
    assert(clock_gettime(CLOCK_MONOTONIC, &before) == 0);
    assert(clock_nanosleep(CLOCK_MONOTONIC, 0, &interval, &interval) == EINTR);
    assert(clock_gettime(CLOCK_MONOTONIC, &after) == 0);
    assert(alarm_count == alarms + 1);

    // The unslept interval is the requested interval minus the time actually slept. The sleep is
    // measured within the readings of the clock taken around it, so their difference may only add
    // some overhead to it.
    assert(interval.tv_sec >= 0);
    assert(interval.tv_nsec >= 0 && interval.tv_nsec < NANOSECONDS_PER_SECOND);
    const long long unslept_ns = (long long)interval.tv_sec * NANOSECONDS_PER_SECOND +
                                 (long long)interval.tv_nsec;
    const long long total_ns = unslept_ns + diff_ns(&before, &after);
    assert(unslept_ns > 0);
    assert(total_ns >= LONG_SLEEP_SEC * NANOSECONDS_PER_SECOND);
    assert(total_ns < (LONG_SLEEP_SEC + 1) * NANOSECONDS_PER_SECOND);
}

// Checks that a caught signal interrupts an absolute sleep, which leaves `rem` unchanged.
static void check_interrupted_absolute_sleep(void)
{
    struct timespec deadline = {0, 0};
    struct timespec rem = {.tv_sec = -1, .tv_nsec = -1};
    struct timespec now = {0, 0};
    const sig_atomic_t alarms = alarm_count;

    assert(clock_gettime(CLOCK_MONOTONIC, &deadline) == 0);
    deadline.tv_sec += LONG_SLEEP_SEC;

    assert(alarm(ALARM_DELAY_SEC) == 0);
    assert(clock_nanosleep(CLOCK_MONOTONIC, TIMER_ABSTIME, &deadline, &rem) == EINTR);
    assert(clock_gettime(CLOCK_MONOTONIC, &now) == 0);
    assert(alarm_count == alarms + 1);

    // The sleep was cut short before the deadline, without writing to `rem`.
    assert(diff_ns(&now, &deadline) > 0);
    assert(rem.tv_sec == -1 && rem.tv_nsec == -1);
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

// Tests whether `clock_nanosleep()` suspends the caller for an interval or until an absolute time.
void test_clock_nanosleep(void)
{
    fprintf(stderr, "testing clock_nanosleep() ... ");

    check_relative_sleep(CLOCK_REALTIME);
    check_relative_sleep(CLOCK_MONOTONIC);
    check_absolute_sleep(CLOCK_REALTIME);
    check_absolute_sleep(CLOCK_MONOTONIC);
    check_invalid_requests();

    // Catch SIGALRM without SA_RESTART, so that alarms interrupt sleeps.
    struct sigaction action = {0};
    struct sigaction previous = {0};
    action.sa_handler = handle_alarm;
    assert(sigemptyset(&action.sa_mask) == 0);
    assert(sigaction(SIGALRM, &action, &previous) == 0);

    check_interrupted_relative_sleep();
    check_interrupted_absolute_sleep();

    // Sleeps are never restarted, even if the signal handler was installed with SA_RESTART.
    action.sa_flags = SA_RESTART;
    assert(sigaction(SIGALRM, &action, NULL) == 0);

    check_interrupted_relative_sleep();
    check_interrupted_absolute_sleep();

    assert(sigaction(SIGALRM, &previous, NULL) == 0);

    fprintf(stderr, "passed\n");
}
