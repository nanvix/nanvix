/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

#ifndef _NANVIX_SYS_FILE_H
#define _NANVIX_SYS_FILE_H

/**
 * @file sys/file.h
 * @brief Advisory file locks.
 *
 * Declares flock(), which applies or removes an advisory lock on an open file. A
 * lock belongs to the open file description, which the descriptors that dup() and
 * fork() make share, and lasts until it is removed or until the last of these
 * descriptors is closed. Locks on files under /mnt are taken in the guest only.
 * Includes fcntl.h, as glibc does.
 */

#include <fcntl.h>

#ifdef __cplusplus
extern "C" {
#endif

/*==================================================================================================
 * Operations
 *==================================================================================================*/

#define LOCK_SH 1 /**< Operation of `flock()` that takes a shared lock. */
#define LOCK_EX 2 /**< Operation of `flock()` that takes an exclusive lock. */
#define LOCK_NB 4 /**< Flag of `flock()` that fails a lock that conflicts with another one instead of waiting for it. */
#define LOCK_UN 8 /**< Operation of `flock()` that removes a lock. */

/*==================================================================================================
 * Functions
 *==================================================================================================*/

extern int flock(int fd, int operation);

#ifdef __cplusplus
}
#endif

#endif /* _NANVIX_SYS_FILE_H */
