/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

#ifndef _COMMON_H_
#define _COMMON_H_

//==================================================================================================
// Imports
//==================================================================================================

#include <assert.h>

//==================================================================================================
// Macros
//==================================================================================================

/**
 * @brief Performs a static assertion.
 *
 * @param a Expression to assert.
 * @param b Expected value.
 *
 * @returns Nothing. If the assertion fails, compilation will fail.
 */
#define STATIC_ASSERT(a, b) ((void)sizeof(char[(((a) == (b)) ? 1 : -1)]))

/**
 * @brief Performs a static assertion on the size of a type.
 *
 * @param a Type to assert.
 * @param b Expected size.
 *
 * @returns Nothing. If the assertion fails, compilation will fail.
 */
#define STATIC_ASSERT_SIZE(a, b) STATIC_ASSERT(sizeof(a), b)

/**
 * @brief Performs a static assertion on the alignment of a type.
 *
 * @param a Type to assert.
 * @param b Expected alignment.
 *
 * @returns Nothing. If the assertion fails, compilation will fail.
 */
#define STATIC_ASSERT_ALIGNMENT(a, b) STATIC_ASSERT(_Alignof(a), b)

//==================================================================================================
// Functions
//==================================================================================================

// Tests whether we can get the resolution of a clock with `clock_getres()`.
extern void test_clock_getres(void);

// Tests whether the CPU time of the terminated children that a process waits for is accounted.
extern void test_children_times(void);

// Tests if `getentropy()` works.
extern void test_getentropy(void);

// Tests if `getenv()` works.
extern void test_getenv(void);

// Tests whether we can get the effective group ID of the calling process with `getegid()`.
extern void test_getegid(void);

// Tests whether we can get the effective user ID of the calling process with `geteuid()`.
extern void test_geteuid(void);

// Tests whether we can get the group ID of the calling process with `getgid()`.
extern void test_getgid(void);

// Tests whether `gethostname()` works.
extern void test_gethostname(void);

// Tests whether we can get resource limits with `getrlimit()`.
extern void test_getrlimit(void);

// Tests whether we can get resource usage with `getrusage()`.
extern void test_getrusage(void);

// Tests whether we can the user ID of the calling process with `getuid()`.
extern void test_getuid(void);

// Tests whether we can get the current time of a clock with `clock_gettime()`.
extern void test_clock_gettime(void);

// Tests whether we can get the time of day with `gettimeofday()`.
extern void test_gettimeofday(void);

// Tests whether we can sleep for a given amount of time with `nanosleep()`.
extern void test_nanosleep(void);

// Tests whether `clock_nanosleep()` suspends the caller for an interval or until an absolute time.
extern void test_clock_nanosleep(void);

// Tests whether `sleep()` suspends the caller for the requested number of seconds.
extern void test_sleep(void);

// Tests whether `usleep()` suspends the caller for the requested number of microseconds.
extern void test_usleep(void);

// Tests whether `setegid()` can be used to set the effective group ID of the calling process.
extern void test_setegid(void);

// Tests whether `setgid()` can be used to set the real group ID of the calling process.
extern void test_setgid(void);

// Tests whether `seteuid()` can be used to set the effective user ID of the calling process.
extern void test_seteuid(void);

// Tests whether `setuid()` can be used to set the real user ID of the calling process.
extern void test_setuid(void);

// Tests whether `setresuid()` can be used to set the real, effective, and saved-set user IDs.
extern void test_setresuid(void);

// Tests whether `setresgid()` can be used to set the real, effective, and saved-set group IDs.
extern void test_setresgid(void);

// Tests whether `setgroups()` can be used to set the supplementary group IDs.
extern void test_setgroups(void);

// Tests whether `initgroups()` initializes the supplementary group access list.
extern void test_initgroups(void);

// Tests whether the synthetic user and group databases describe the root identity.
extern void test_user_group(void);

// Tests whether we can retrieve process times with `times()`.
extern void test_times(void);

// Tests whether we can get system information with `uname()`.
extern void test_uname(void);

#endif
