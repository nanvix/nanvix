/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

#ifndef _NANVIX_SYS_STATVFS_H
#define _NANVIX_SYS_STATVFS_H

/**
 * @file sys/statvfs.h
 * @brief File-system information.
 *
 * Declares the statvfs()/fstatvfs() interfaces and the struct statvfs they
 * populate with the statistics of the file system that holds a file. On a 32-bit
 * target, block counts that do not fit in fsblkcnt_t are scaled into a larger
 * f_frsize, which keeps the byte totals, and file-node counts that do not fit
 * saturate.
 */

#include <sys/types.h>

#ifdef __cplusplus
extern "C" {
#endif

/*==================================================================================================
 * File-System Information
 *==================================================================================================*/

/** @brief File-system information. */
struct statvfs {
    unsigned long f_bsize;   /**< File-system block size.                 */
    unsigned long f_frsize;  /**< Fundamental file-system block size.     */
    fsblkcnt_t    f_blocks;  /**< Total blocks (in f_frsize units).       */
    fsblkcnt_t    f_bfree;   /**< Total free blocks.                      */
    fsblkcnt_t    f_bavail;  /**< Free blocks available to non-superuser.  */
    fsfilcnt_t    f_files;   /**< Total file nodes (inodes).              */
    fsfilcnt_t    f_ffree;   /**< Total free file nodes (inodes).         */
    fsfilcnt_t    f_favail;  /**< Free file nodes for non-superuser.      */
    unsigned long f_fsid;    /**< File-system identifier.                 */
    unsigned long f_flag;    /**< Bitwise-or of ST_* mount flags.         */
    unsigned long f_namemax; /**< Maximum filename length.                */
};

/* f_flag bits. */
#define ST_RDONLY 1 /**< Read-only file system. */
#define ST_NOSUID 2 /**< Set-user/group-ID bits ignored on exec. */

extern int statvfs(const char *path, struct statvfs *buf);
extern int fstatvfs(int fd, struct statvfs *buf);

#ifdef __cplusplus
}
#endif

#endif /* _NANVIX_SYS_STATVFS_H */
