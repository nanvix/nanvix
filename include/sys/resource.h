/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

#ifndef _NANVIX_SYS_RESOURCE_H
#define _NANVIX_SYS_RESOURCE_H

/**
 * @file sys/resource.h
 * @brief Resource limits, priorities, and usage.
 *
 * Declares the resource limit interfaces (getrlimit/setrlimit), the process
 * priority interfaces (getpriority/setpriority), and the resource usage interface
 * (getrusage), together with the rlimit and rusage structures and the associated
 * resource, priority, and resource usage identifiers. The rlimit and rusage
 * layouts mirror the Rust definitions in the sysapi crate (sys_resource.rs).
 */

#include <sys/types.h>
#include <sys/time.h>

#ifdef __cplusplus
extern "C" {
#endif

/*==================================================================================================
 * Resource Limit Identifiers
 *==================================================================================================*/

#define RLIMIT_CPU 0      /**< CPU time, in seconds.          */
#define RLIMIT_FSIZE 1    /**< Maximum file size.             */
#define RLIMIT_DATA 2     /**< Maximum data segment size.     */
#define RLIMIT_STACK 3    /**< Maximum stack size.            */
#define RLIMIT_CORE 4     /**< Maximum core file size.        */
#define RLIMIT_RSS 5      /**< Maximum resident set size.     */
#define RLIMIT_NPROC 6    /**< Maximum number of processes.   */
#define RLIMIT_NOFILE 7   /**< Maximum number of open files.  */
#define RLIMIT_MEMLOCK 8  /**< Maximum locked-in-memory size. */
#define RLIMIT_AS 9       /**< Maximum address space size.    */
#define RLIMIT_NLIMITS 10 /**< Number of resource limits.     */

/*==================================================================================================
 * Types
 *==================================================================================================*/

/** @brief Resource limit value type. */
typedef unsigned long rlim_t;

/** @brief Resource limit. */
struct rlimit {
    rlim_t rlim_cur; /**< Soft limit. */
    rlim_t rlim_max; /**< Hard limit. */
};

/** @brief Resource usage. */
struct rusage {
    struct timeval ru_utime; /**< User CPU time used.               */
    struct timeval ru_stime; /**< System CPU time used.             */
    long ru_maxrss;          /**< Maximum resident set size.        */
    long ru_ixrss;           /**< Integral shared memory size.      */
    long ru_idrss;           /**< Integral unshared data size.      */
    long ru_isrss;           /**< Integral unshared stack size.     */
    long ru_minflt;          /**< Page reclaims (soft page faults). */
    long ru_majflt;          /**< Page faults (hard page faults).   */
    long ru_nswap;           /**< Swaps.                            */
    long ru_inblock;         /**< Block input operations.           */
    long ru_oublock;         /**< Block output operations.          */
    long ru_msgsnd;          /**< IPC messages sent.                */
    long ru_msgrcv;          /**< IPC messages received.            */
    long ru_nsignals;        /**< Signals received.                 */
    long ru_nvcsw;           /**< Voluntary context switches.       */
    long ru_nivcsw;          /**< Involuntary context switches.     */
};

/*==================================================================================================
 * Resource Limit Values
 *==================================================================================================*/

/** @brief Unlimited resource value. */
#define RLIM_INFINITY ((rlim_t)-1)
/** @brief Unrepresentable saved soft-limit value. */
#define RLIM_SAVED_CUR RLIM_INFINITY
/** @brief Unrepresentable saved hard-limit value. */
#define RLIM_SAVED_MAX RLIM_INFINITY

/*==================================================================================================
 * Priority Identifiers
 *==================================================================================================*/

#define PRIO_PROCESS 0 /**< Identifies a process.       */
#define PRIO_PGRP 1    /**< Identifies a process group. */
#define PRIO_USER 2    /**< Identifies a user.          */

/*==================================================================================================
 * Resource Usage Identifiers
 *==================================================================================================*/

#define RUSAGE_SELF 0 /**< Resource usage of the calling process. */
#define RUSAGE_CHILDREN (-1) /**< Resource usage of the terminated and waited-for children. */

/*==================================================================================================
 * Resource Limits
 *==================================================================================================*/

extern int getrlimit(int resource, struct rlimit *rlim);
extern int setrlimit(int resource, const struct rlimit *rlim);

/*==================================================================================================
 * Process Priorities
 *==================================================================================================*/

extern int getpriority(int which, int who);
extern int setpriority(int which, int who, int prio);

/*==================================================================================================
 * Resource Usage
 *==================================================================================================*/

extern int getrusage(int who, struct rusage *r_usage);

#ifdef __cplusplus
}
#endif

#endif /* _NANVIX_SYS_RESOURCE_H */
