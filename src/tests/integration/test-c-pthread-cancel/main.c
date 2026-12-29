/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

/*
 * Tests thread cancellation. The application can neither catch, block, nor send the signal that
 * the C library reserves for cancellation requests. A caught signal, such as that one, makes
 * neither pthread_mutex_lock() nor pthread_join() fail with EINTR, and wakes pthread_cond_wait() up
 * spuriously, with the mutex held.
 */

#include <assert.h>
#include <errno.h>
#include <pthread.h>
#include <sched.h>
#include <semaphore.h>
#include <signal.h>
#include <stdatomic.h>
#include <stdint.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

/* Bounds the run, so that a wait that never ends fails the suite. */
#define TEST_TIMEOUT_SECONDS 60

/* Time given to a thread to block, in nanoseconds. */
#define BLOCK_DELAY_NS 50000000L

/* Signal that the C library reserves for cancellation requests, as glibc does. */
#define SIGCANCEL 32

static pthread_mutex_t mutex = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t cond = PTHREAD_COND_INITIALIZER;

/* Semaphore that is posted only to release a thread. */
static sem_t sem;

/* Set by a thread right before it waits. */
static atomic_int ready;

/* Number of signals that the handler caught. */
static atomic_int handled;

/* Waits until a thread is about to wait, then gives it the time to block. */
static void wait_blocked(void)
{
    struct timespec delay = {.tv_sec = 0, .tv_nsec = BLOCK_DELAY_NS};
    while (atomic_load(&ready) == 0) {
        assert(sched_yield() == 0);
    }
    assert(nanosleep(&delay, NULL) == 0);
}

/* Handles a signal. */
static void handle_signal(int signum)
{
    (void)signum;
    atomic_fetch_add(&handled, 1);
}

/* Checks that the application can neither catch, block, nor send the reserved signal. */
static void test_reserved_signal(void)
{
    struct sigaction action;
    struct sigevent event;
    sigset_t set;
    timer_t timer;

    memset(&action, 0, sizeof(action));
    action.sa_handler = handle_signal;
    errno = 0;
    assert((sigaction(SIGCANCEL, &action, NULL) == -1) && (errno == EINVAL));
    errno = 0;
    assert((sigaction(SIGCANCEL, NULL, &action) == -1) && (errno == EINVAL));
    assert(signal(SIGCANCEL, handle_signal) == SIG_ERR);
    errno = 0;
    assert((kill(getpid(), SIGCANCEL) == -1) && (errno == EINVAL));
    assert(raise(SIGCANCEL) != 0);
    assert(pthread_kill(pthread_self(), SIGCANCEL) == EINVAL);

    /* Nor can a timer post it. */
    memset(&event, 0, sizeof(event));
    event.sigev_notify = SIGEV_SIGNAL;
    event.sigev_signo = SIGCANCEL;
    errno = 0;
    assert((timer_create(CLOCK_MONOTONIC, &event, &timer) == -1) && (errno == EINVAL));

    assert(sigemptyset(&set) == 0);
    errno = 0;
    assert((sigaddset(&set, SIGCANCEL) == -1) && (errno == EINVAL));
    errno = 0;
    assert((sigdelset(&set, SIGCANCEL) == -1) && (errno == EINVAL));
    assert(sigfillset(&set) == 0);
    assert(sigismember(&set, SIGCANCEL) == 0);
    assert(sigismember(&set, SIGCANCEL + 1) == 1);

    /* A mask that the application fills by hand does not block it either. */
    memset(&set, 0xff, sizeof(set));
    assert(sigprocmask(SIG_SETMASK, &set, NULL) == 0);
    assert(sigprocmask(SIG_SETMASK, NULL, &set) == 0);
    assert(sigismember(&set, SIGCANCEL) == 0);
    assert(sigismember(&set, SIGCANCEL + 1) == 1);
    memset(&set, 0xff, sizeof(set));
    assert(pthread_sigmask(SIG_SETMASK, &set, NULL) == 0);
    assert(pthread_sigmask(SIG_SETMASK, NULL, &set) == 0);
    assert(sigismember(&set, SIGCANCEL) == 0);
    assert(sigemptyset(&set) == 0);
    assert(sigprocmask(SIG_SETMASK, &set, NULL) == 0);
}

/* Locks the mutex, which the main thread holds, and returns the error number. */
static void *lock_mutex(void *arg)
{
    intptr_t error;

    (void)arg;
    atomic_store(&ready, 1);
    error = pthread_mutex_lock(&mutex);
    if (error == 0) {
        (void)pthread_mutex_unlock(&mutex);
    }
    return ((void *)error);
}

/* Waits until the semaphore is posted. */
static void *wait_semaphore(void *arg)
{
    (void)arg;
    while (sem_wait(&sem) != 0) {
        (void)sched_yield();
    }
    return (NULL);
}

/* Joins a thread, and returns the error number. */
static void *join_thread(void *arg)
{
    atomic_store(&ready, 1);
    return ((void *)(intptr_t)pthread_join(*(pthread_t *)arg, NULL));
}

/* Waits on the condition variable, which is never signaled, and returns the error number. */
static void *wait_cond(void *arg)
{
    intptr_t error;

    (void)arg;
    if (pthread_mutex_lock(&mutex) != 0) {
        return ((void *)-1);
    }
    atomic_store(&ready, 1);
    error = pthread_cond_wait(&cond, &mutex);
    /* The thread holds the mutex again. */
    if (pthread_mutex_unlock(&mutex) != 0) {
        error = -1;
    }
    return ((void *)error);
}

/* Starts a thread, waits until it blocks, and sends it a signal that a handler catches. */
static void start_and_signal(pthread_t *thread, void *(*routine)(void *), void *arg)
{
    struct timespec delay = {.tv_sec = 0, .tv_nsec = BLOCK_DELAY_NS};

    atomic_store(&ready, 0);
    atomic_store(&handled, 0);
    assert(pthread_create(thread, NULL, routine, arg) == 0);
    wait_blocked();
    /* A thread that waits on the condition variable released the mutex, which it held before. */
    if (routine == wait_cond) {
        assert(pthread_mutex_lock(&mutex) == 0);
        assert(pthread_mutex_unlock(&mutex) == 0);
    }
    assert(pthread_kill(*thread, SIGUSR1) == 0);
    while (atomic_load(&handled) == 0) {
        assert(sched_yield() == 0);
    }
    assert(nanosleep(&delay, NULL) == 0);
}

/* Checks the waits that a caught signal, installed without SA_RESTART, does not make fail. */
static void test_signaled_waits(void)
{
    struct sigaction action;
    pthread_t sleeper;
    pthread_t thread;
    void *result = NULL;

    memset(&action, 0, sizeof(action));
    action.sa_handler = handle_signal;
    assert(sigemptyset(&action.sa_mask) == 0);
    assert(sigaction(SIGUSR1, &action, NULL) == 0);

    /* pthread_mutex_lock() goes on waiting. */
    assert(pthread_mutex_lock(&mutex) == 0);
    start_and_signal(&thread, lock_mutex, NULL);
    assert(pthread_mutex_unlock(&mutex) == 0);
    assert(pthread_join(thread, &result) == 0);
    assert(result == NULL);

    /* So does pthread_join(). */
    assert(pthread_create(&sleeper, NULL, wait_semaphore, NULL) == 0);
    start_and_signal(&thread, join_thread, &sleeper);
    assert(sem_post(&sem) == 0);
    assert(pthread_join(thread, &result) == 0);
    assert(result == NULL);

    /* pthread_cond_wait() returns zero, as on a spurious wakeup. */
    start_and_signal(&thread, wait_cond, NULL);
    assert(pthread_join(thread, &result) == 0);
    assert(result == NULL);
}

int main(void)
{
    (void)alarm(TEST_TIMEOUT_SECONDS);
    assert(sem_init(&sem, 0, 0) == 0);

    test_reserved_signal();
    test_signaled_waits();

    (void)alarm(0);
    return (0);
}
