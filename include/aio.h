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
 * only. The aiocb layout mirrors the Rust definition in the sysapi crate (aio.rs).
 */

#include <signal.h>
#include <sys/types.h>
#include <time.h>

/* `restrict` is C99-only; expand it to the keyword in C and to nothing in C++,
   where it is a parse error (even as `__restrict`) inside array parameters. */
#ifndef __nanvix_restrict
#ifdef __cplusplus
#define __nanvix_restrict
#else
#define __nanvix_restrict restrict
#endif
#endif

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
 * Operations and Modes of lio_listio()
 *==================================================================================================*/

#define LIO_READ 0 /**< `lio_listio()` queues a read. */
#define LIO_WRITE 1 /**< `lio_listio()` queues a write. */
#define LIO_NOP 2 /**< `lio_listio()` skips the control block. */
#define LIO_WAIT 0 /**< `lio_listio()` waits until the operations completed. */
#define LIO_NOWAIT 1 /**< `lio_listio()` returns once the operations are queued. */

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
extern int aio_fsync(int op, struct aiocb *aiocbp);
extern int lio_listio(int mode,
                      struct aiocb *__nanvix_restrict const list[__nanvix_restrict],
                      int nent,
                      struct sigevent *__nanvix_restrict sig);

#ifdef __cplusplus
}
#endif

#endif /* _NANVIX_AIO_H */
