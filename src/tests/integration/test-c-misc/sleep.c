/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

//==================================================================================================
// Imports
//==================================================================================================

#include "common.h"
#include <assert.h>
#include <signal.h>
#include <stdio.h>
#include <time.h>
#include <unistd.h>

//==================================================================================================
// Constants
//==================================================================================================

// Number of nanoseconds in a second.
#define NANOSECONDS_PER_SECOND 1000000000LL

// Number of seconds of the sleeps that a signal interrupts.
#define LONG_SLEEP_SEC 5

// Delay after which an alarm interrupts a long sleep, in seconds.
#define ALARM_DELAY_SEC 1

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

// Checks that a caught signal interrupts `sleep()`, which then returns the number of seconds left
// unslept, rounded up.
static void check_interrupted_sleep(void)
{
    struct timespec before = {0, 0};
    struct timespec after = {0, 0};
    const sig_atomic_t alarms = alarm_count;

    assert(alarm(ALARM_DELAY_SEC) == 0);
    assert(clock_gettime(CLOCK_REALTIME, &before) == 0);
    const unsigned int unslept = sleep(LONG_SLEEP_SEC);
    assert(clock_gettime(CLOCK_REALTIME, &after) == 0);
    assert(alarm_count == alarms + 1);

    // The sleep was cut short, and at most the time that elapsed around the call was slept.
    const long long elapsed_ns =
        ((long long)after.tv_sec - (long long)before.tv_sec) * NANOSECONDS_PER_SECOND +
        ((long long)after.tv_nsec - (long long)before.tv_nsec);
    assert(elapsed_ns < LONG_SLEEP_SEC * NANOSECONDS_PER_SECOND);
    assert(unslept > 0 && unslept <= LONG_SLEEP_SEC);
    assert((long long)unslept * NANOSECONDS_PER_SECOND >=
           LONG_SLEEP_SEC * NANOSECONDS_PER_SECOND - elapsed_ns);
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

// Tests whether `sleep()` suspends the caller for the requested number of seconds.
void test_sleep(void)
{
    fprintf(stderr, "testing sleep() ... ");

    // A zero-second request returns immediately with nothing left unslept.
    assert(sleep(0) == 0);

    // A one-second request sleeps the full interval and reports no unslept time.
    struct timespec before = {0, 0};
    struct timespec after = {0, 0};
    assert(clock_gettime(CLOCK_MONOTONIC, &before) == 0);
    assert(sleep(1) == 0);
    assert(clock_gettime(CLOCK_MONOTONIC, &after) == 0);

    // The caller must have been suspended for about one second.
    long long elapsed_ns = ((long long)after.tv_sec - (long long)before.tv_sec) * 1000000000LL +
                           ((long long)after.tv_nsec - (long long)before.tv_nsec);
    assert(elapsed_ns >= 900000000LL);

    // Catch SIGALRM without SA_RESTART, so that alarms interrupt sleeps.
    struct sigaction action = {0};
    struct sigaction previous = {0};
    action.sa_handler = handle_alarm;
    assert(sigemptyset(&action.sa_mask) == 0);
    assert(sigaction(SIGALRM, &action, &previous) == 0);

    check_interrupted_sleep();

    assert(sigaction(SIGALRM, &previous, NULL) == 0);

    fprintf(stderr, "passed\n");
}
