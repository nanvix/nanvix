/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

#ifndef _NANVIX_MQUEUE_H
#define _NANVIX_MQUEUE_H

/**
 * @file mqueue.h
 * @brief Message queues.
 *
 * Declares the POSIX message queue types and operations. The VFS daemon keeps the
 * message queues, and a descriptor names an open message queue description of the
 * process. The mq_attr layout mirrors the Rust definition in the sysapi crate
 * (mqueue.rs).
 */

#include <fcntl.h>
#include <sys/types.h>
#include <time.h>

#ifdef __cplusplus
extern "C" {
#endif

/*==================================================================================================
 * Types
 *==================================================================================================*/

/** @brief Message queue descriptor. */
typedef int mqd_t;

/** @brief Attributes of a message queue. */
struct mq_attr {
    long mq_flags;   /**< Flags of the open message queue description: `O_NONBLOCK` or zero. */
    long mq_maxmsg;  /**< Maximum number of messages in the queue.                           */
    long mq_msgsize; /**< Maximum size of a message, in bytes.                               */
    long mq_curmsgs; /**< Number of messages in the queue.                                   */
};

/*==================================================================================================
 * Message Queues
 *==================================================================================================*/

extern mqd_t mq_open(const char *name, int oflag, ...);
extern int mq_close(mqd_t mqdes);
extern int mq_unlink(const char *name);
extern int mq_send(mqd_t mqdes, const char *msg_ptr, size_t msg_len, unsigned int msg_prio);
extern int mq_timedsend(mqd_t mqdes, const char *msg_ptr, size_t msg_len, unsigned int msg_prio, const struct timespec *abstime);
extern ssize_t mq_receive(mqd_t mqdes, char *msg_ptr, size_t msg_len, unsigned int *msg_prio);
extern ssize_t mq_timedreceive(mqd_t mqdes, char *msg_ptr, size_t msg_len, unsigned int *msg_prio, const struct timespec *abstime);
extern int mq_getattr(mqd_t mqdes, struct mq_attr *mqstat);
extern int mq_setattr(mqd_t mqdes, const struct mq_attr *mqstat, struct mq_attr *omqstat);

#ifdef __cplusplus
}
#endif

#endif /* _NANVIX_MQUEUE_H */
