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
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

//==================================================================================================
// Constants
//==================================================================================================

// Number of nanoseconds in a second.
#define NANOSECONDS_PER_SECOND 1000000000LL

// Number of nanoseconds in a microsecond.
#define NANOSECONDS_PER_MICROSECOND 1000LL

// Interval of the short sleeps that run to completion, in nanoseconds.
#define SHORT_SLEEP_NSEC 100000000L

// Interval of the sleeps that a signal interrupts, in seconds.
#define LONG_SLEEP_SEC 5

// Delay after which an alarm interrupts a long sleep, in seconds.
#define ALARM_DELAY_SEC 1

// Time that `handle_alarm_slowly()` keeps running for, in nanoseconds.
#define SLOW_HANDLER_NSEC 500000000LL

//==================================================================================================
// Private Variables
//==================================================================================================

// Number of caught SIGALRM signals.
static volatile sig_atomic_t alarm_count = 0;

// Time that the last run of `handle_alarm_slowly()` took, in microseconds. A signal handler may only
// pass values out through `volatile sig_atomic_t` objects, so the time is scaled down to fit in one.
static volatile sig_atomic_t slow_handler_us = 0;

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

// Counts caught SIGALRM signals, and then keeps running for `SLOW_HANDLER_NSEC` nanoseconds.
static void handle_alarm_slowly(int signum)
{
    struct timespec start = {0, 0};
    struct timespec now = {0, 0};

    handle_alarm(signum);
    (void)clock_gettime(CLOCK_REALTIME, &start);
    do {
        (void)clock_gettime(CLOCK_REALTIME, &now);
    } while (diff_ns(&start, &now) < SLOW_HANDLER_NSEC);
    const long long elapsed_us = diff_ns(&start, &now) / NANOSECONDS_PER_MICROSECOND;
    slow_handler_us = (elapsed_us < SIG_ATOMIC_MAX) ? (sig_atomic_t)elapsed_us : SIG_ATOMIC_MAX;
}

// Checks that a sleep that runs to completion leaves `rem` unchanged.
static void check_completed_sleep(void)
{
    const struct timespec req = {.tv_sec = 0, .tv_nsec = SHORT_SLEEP_NSEC};
    struct timespec rem = {.tv_sec = -1, .tv_nsec = -1};

    assert(nanosleep(&req, &rem) == 0);
    assert(rem.tv_sec == -1 && rem.tv_nsec == -1);
}

// Checks that a caught signal interrupts a sleep of `LONG_SLEEP_SEC` seconds, requested in `req`,
// which then stores the unslept interval in `rem`. Both may point to the same object.
static void check_interrupted_sleep(const struct timespec *req, struct timespec *rem)
{
    struct timespec before = {0, 0};
    struct timespec after = {0, 0};
    const sig_atomic_t alarms = alarm_count;

    assert(req->tv_sec == LONG_SLEEP_SEC && req->tv_nsec == 0);
    assert(alarm(ALARM_DELAY_SEC) == 0);
    assert(clock_gettime(CLOCK_REALTIME, &before) == 0);
    errno = 0;
    assert(nanosleep(req, rem) == -1);
    assert(errno == EINTR);
    assert(clock_gettime(CLOCK_REALTIME, &after) == 0);
    assert(alarm_count == alarms + 1);

    // The unslept interval is the requested interval minus the time actually slept. The sleep is
    // measured within the readings of the clock taken around it, so their difference may only add
    // some overhead to it.
    assert(rem->tv_sec >= 0);
    assert(rem->tv_nsec >= 0 && rem->tv_nsec < NANOSECONDS_PER_SECOND);
    const long long unslept_ns =
        (long long)rem->tv_sec * NANOSECONDS_PER_SECOND + (long long)rem->tv_nsec;
    const long long total_ns = unslept_ns + diff_ns(&before, &after);
    assert(unslept_ns > 0);
    assert(total_ns >= LONG_SLEEP_SEC * NANOSECONDS_PER_SECOND);
    assert(total_ns < (LONG_SLEEP_SEC + 1) * NANOSECONDS_PER_SECOND);
}

// Checks that the unslept interval of an interrupted sleep is measured when the signal interrupts
// the sleep, so that it does not count the time that the signal handler (`handle_alarm_slowly()`)
// then runs for as slept.
static void check_unslept_excludes_handler(void)
{
    const struct timespec req = {.tv_sec = LONG_SLEEP_SEC, .tv_nsec = 0};
    struct timespec rem = {.tv_sec = -1, .tv_nsec = -1};
    struct timespec before = {0, 0};
    struct timespec after = {0, 0};
    const sig_atomic_t alarms = alarm_count;

    slow_handler_us = 0;
    assert(alarm(ALARM_DELAY_SEC) == 0);
    assert(clock_gettime(CLOCK_REALTIME, &before) == 0);
    errno = 0;
    assert(nanosleep(&req, &rem) == -1);
    assert(errno == EINTR);
    assert(clock_gettime(CLOCK_REALTIME, &after) == 0);
    assert(alarm_count == alarms + 1);

    // The handler ran for at least `SLOW_HANDLER_NSEC` nanoseconds, a whole number of microseconds,
    // so its run time truncated to microseconds is not shorter.
    const long long slow_handler_ns = (long long)slow_handler_us * NANOSECONDS_PER_MICROSECOND;
    assert(slow_handler_ns >= SLOW_HANDLER_NSEC);

    // The handler runs after the sleep is interrupted and before `nanosleep()` returns, so the
    // readings of the clock taken around the sleep span both the time actually slept and the
    // handler, besides some overhead.
    assert(rem.tv_sec >= 0);
    assert(rem.tv_nsec >= 0 && rem.tv_nsec < NANOSECONDS_PER_SECOND);
    const long long unslept_ns =
        (long long)rem.tv_sec * NANOSECONDS_PER_SECOND + (long long)rem.tv_nsec;
    const long long total_ns = unslept_ns + diff_ns(&before, &after);
    assert(total_ns >= LONG_SLEEP_SEC * NANOSECONDS_PER_SECOND + slow_handler_ns);
    assert(total_ns < (LONG_SLEEP_SEC + 1) * NANOSECONDS_PER_SECOND + slow_handler_ns);
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

// Tests whether we can sleep for a given amount of time with `nanosleep()`.
void test_nanosleep(void)
{
    fprintf(stderr, "testing nanosleep() ... ");

    struct timespec req = {
        .tv_sec = 1,
        .tv_nsec = 0,
    };

    assert(nanosleep(&req, NULL) == 0);

    check_completed_sleep();

    // Catch SIGALRM without SA_RESTART, so that alarms interrupt sleeps.
    struct sigaction action = {0};
    struct sigaction previous = {0};
    action.sa_handler = handle_alarm;
    assert(sigemptyset(&action.sa_mask) == 0);
    assert(sigaction(SIGALRM, &action, &previous) == 0);

    // An interrupted sleep stores the unslept interval in `rem`, which may also be the request, as
    // in a loop that resumes interrupted sleeps.
    const struct timespec interval = {.tv_sec = LONG_SLEEP_SEC, .tv_nsec = 0};
    struct timespec rem = {.tv_sec = -1, .tv_nsec = -1};
    check_interrupted_sleep(&interval, &rem);
    struct timespec unslept = interval;
    check_interrupted_sleep(&unslept, &unslept);

    // The unslept interval leaves out the time that the signal handler runs for.
    action.sa_handler = handle_alarm_slowly;
    assert(sigaction(SIGALRM, &action, NULL) == 0);
    check_unslept_excludes_handler();

    assert(sigaction(SIGALRM, &previous, NULL) == 0);

    fprintf(stderr, "passed\n");
}
