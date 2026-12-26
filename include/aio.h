/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

#ifndef _NANVIX_AIO_H
#define _NANVIX_AIO_H

/**
 * @file aio.h
 * @brief Asynchronous input and output.
 *
 * Declares the POSIX asynchronous I/O control block, constants, and operations. A
 * worker thread of the C library runs the operations of a process one at a time,
 * in the order in which they were queued. Completions are notified with SIGEV_NONE
 * only, and aio_fsync() and lio_listio() are not provided, nor are their
 * constants. The aiocb layout mirrors the Rust definition in the sysapi crate
 * (aio.rs).
 */

#include <signal.h>
#include <sys/types.h>
#include <time.h>

#ifdef __cplusplus
extern "C" {
#endif

/*==================================================================================================
 * Results of aio_cancel()
 *==================================================================================================*/

#define AIO_CANCELED 0 /**< `aio_cancel()` canceled the operations. */
#define AIO_NOTCANCELED 1 /**< `aio_cancel()` could not cancel an operation in progress. */
#define AIO_ALLDONE 2 /**< `aio_cancel()` found no operation in progress. */

/*==================================================================================================
 * Types
 *==================================================================================================*/

/** @brief Control block of an asynchronous I/O operation. */
struct aiocb {
    int aio_fildes;               /**< File descriptor.                  */
    int aio_lio_opcode;           /**< Operation for `lio_listio()`.     */
    off_t aio_offset;             /**< File offset.                      */
    volatile void *aio_buf;       /**< Location of the buffer.           */
    size_t aio_nbytes;            /**< Length of the transfer, in bytes. */
    int aio_reqprio;              /**< Request priority offset.          */
    struct sigevent aio_sigevent; /**< Notification of the completion.   */
    int __state;                  /**< Progress of the operation.        */
    int __error_code;             /**< Error status of the operation.    */
    ssize_t __return_value;       /**< Return status of the operation.   */
};

/*==================================================================================================
 * Asynchronous I/O
 *==================================================================================================*/

extern int aio_read(struct aiocb *aiocbp);
extern int aio_write(struct aiocb *aiocbp);
extern int aio_error(const struct aiocb *aiocbp);
extern ssize_t aio_return(struct aiocb *aiocbp);
extern int aio_suspend(const struct aiocb *const list[], int nent, const struct timespec *timeout);
extern int aio_cancel(int fildes, struct aiocb *aiocbp);

#ifdef __cplusplus
}
#endif

#endif /* _NANVIX_AIO_H */
