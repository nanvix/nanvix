/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

#ifndef _NANVIX_TIME_H
#define _NANVIX_TIME_H

/**
 * @file time.h
 * @brief Date and time.
 *
 * Declares functions for calendar time manipulation and conversion.
 * Implemented by the libc_time Rust crate.
 */

#include <stddef.h>
#include <locale.h>
#include <sys/types.h>

#ifdef __cplusplus
extern "C" {
#endif

/*==================================================================================================
 * Types
 *==================================================================================================*/

#ifndef _TIME_T_DEFINED
#define _TIME_T_DEFINED
typedef long long time_t;
#endif

#ifndef _CLOCK_T_DEFINED
#define _CLOCK_T_DEFINED
typedef long long clock_t;
#endif

#ifndef _CLOCKID_T_DEFINED
#define _CLOCKID_T_DEFINED
typedef int clockid_t;
#endif

#ifndef CLOCKS_PER_SEC
#define CLOCKS_PER_SEC 1000000
#endif

#ifndef CLOCK_REALTIME
#define CLOCK_REALTIME 1
#endif

#ifndef CLOCK_PROCESS_CPUTIME_ID
#define CLOCK_PROCESS_CPUTIME_ID 2
#endif

#ifndef CLOCK_THREAD_CPUTIME_ID
#define CLOCK_THREAD_CPUTIME_ID 3
#endif

#ifndef CLOCK_MONOTONIC
#define CLOCK_MONOTONIC 4
#endif

#ifndef TIMER_ABSTIME
#define TIMER_ABSTIME 1
#endif

/** @brief Broken-down time representation. */
struct tm {
    int tm_sec;   /**< Seconds [0, 60].            */
    int tm_min;   /**< Minutes [0, 59].             */
    int tm_hour;  /**< Hours [0, 23].               */
    int tm_mday;  /**< Day of month [1, 31].        */
    int tm_mon;   /**< Months since January [0, 11].*/
    int tm_year;  /**< Years since 1900.            */
    int tm_wday;  /**< Days since Sunday [0, 6].    */
    int tm_yday;  /**< Days since Jan 1 [0, 365].   */
    int tm_isdst; /**< Daylight Saving Time flag.   */
    long tm_gmtoff; /**< Seconds east of UTC (always 0). */
};

/** @brief Time specification for clock_gettime(). */
struct timespec {
    time_t tv_sec; /**< Seconds.     */
    long tv_nsec;  /**< Nanoseconds. */
};

/** @brief Setting of a per-process timer. */
struct itimerspec {
    struct timespec it_interval; /**< Timer period.     */
    struct timespec it_value;    /**< Timer expiration. */
};

/** @brief Notification of an event, described in <signal.h>. */
struct sigevent;

/*==================================================================================================
 * Calendar Time
 *==================================================================================================*/

extern time_t time(time_t *tloc);
extern clock_t clock(void);
extern double difftime(time_t time1, time_t time0);
extern time_t mktime(struct tm *timeptr);
extern time_t timegm(struct tm *timeptr);

/*==================================================================================================
 * Time Conversion
 *==================================================================================================*/

extern struct tm *gmtime(const time_t *timep);
extern struct tm *gmtime_r(const time_t *timep, struct tm *result);
extern struct tm *localtime(const time_t *timep);
extern struct tm *localtime_r(const time_t *timep, struct tm *result);

/*==================================================================================================
 * Time Formatting
 *==================================================================================================*/

extern char *asctime(const struct tm *timeptr);
extern char *asctime_r(const struct tm *timeptr, char *buf);
extern char *ctime(const time_t *timep);
extern char *ctime_r(const time_t *timep, char *buf);
extern size_t strftime(char *s, size_t max, const char *format,
                       const struct tm *timeptr);
extern size_t strftime_l(char *s, size_t max, const char *format,
                         const struct tm *timeptr, locale_t locale);

/*==================================================================================================
 * Clocks
 *==================================================================================================*/

extern int clock_gettime(clockid_t clock_id, struct timespec *tp);
extern int clock_getres(clockid_t clock_id, struct timespec *res);
extern int clock_settime(clockid_t clock_id, const struct timespec *tp);
extern int clock_getcpuclockid(pid_t pid, clockid_t *clock_id);
extern int clock_nanosleep(clockid_t clock_id, int flags, const struct timespec *req,
                           struct timespec *rem);
extern int nanosleep(const struct timespec *req, struct timespec *rem);

/*==================================================================================================
 * Timers
 *==================================================================================================*/

extern int timer_create(clockid_t clock_id, struct sigevent *sevp, timer_t *timerid);
extern int timer_delete(timer_t timerid);
extern int timer_getoverrun(timer_t timerid);
extern int timer_gettime(timer_t timerid, struct itimerspec *curr_value);
extern int timer_settime(timer_t timerid, int flags, const struct itimerspec *new_value,
                         struct itimerspec *old_value);

/*==================================================================================================
 * Time Parsing
 *==================================================================================================*/

extern char *strptime(const char *s, const char *format, struct tm *tm);

/*==================================================================================================
 * Time Zone
 *==================================================================================================*/

extern char *tzname[2];
extern long timezone;
extern int daylight;
extern void tzset(void);

#ifdef __cplusplus
}
#endif

#endif /* _NANVIX_TIME_H */
