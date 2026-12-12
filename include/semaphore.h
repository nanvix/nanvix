/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

#ifndef _NANVIX_SEMAPHORE_H
#define _NANVIX_SEMAPHORE_H

/**
 * @file semaphore.h
 * @brief Semaphores.
 *
 * Declares the POSIX semaphore type and operations. An unnamed semaphore is built
 * on top of the kernel mutex and condition variable primitives; its layout mirrors
 * the Rust definition in the sysapi crate (sys_types.rs). A named semaphore lives
 * in the VFS daemon, which identifies it by its address in the process.
 */

#include <sys/types.h>
#include <time.h>

#ifdef __cplusplus
extern "C" {
#endif

/*==================================================================================================
 * Constants
 *==================================================================================================*/

/** @brief Returned by sem_open() on failure. */
#define SEM_FAILED ((sem_t *)0)

/*==================================================================================================
 * Types
 *==================================================================================================*/

/** @brief Semaphore. A named semaphore holds 0 in __lock. */
typedef struct {
    int __count;            /**< Current value of the semaphore.          */
    pthread_mutex_t __lock; /**< Mutex that guards the semaphore state.    */
    pthread_cond_t __cond;  /**< Condition variable used to block waiters. */
} sem_t;

/*==================================================================================================
 * Semaphores
 *==================================================================================================*/

extern int sem_init(sem_t *sem, int pshared, unsigned int value);
extern int sem_destroy(sem_t *sem);
extern int sem_post(sem_t *sem);
extern int sem_wait(sem_t *sem);
extern int sem_trywait(sem_t *sem);
extern int sem_timedwait(sem_t *sem, const struct timespec *abstime);
extern int sem_getvalue(sem_t *sem, int *sval);

/*==================================================================================================
 * Named Semaphores
 *==================================================================================================*/

extern sem_t *sem_open(const char *name, int oflag, ...);
extern int sem_close(sem_t *sem);
extern int sem_unlink(const char *name);

#ifdef __cplusplus
}
#endif

#endif /* _NANVIX_SEMAPHORE_H */
