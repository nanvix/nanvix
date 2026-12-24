/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

/*
 * Tests thread cancellation. The application can neither catch, block, nor send the signal that
 * the C library reserves for cancellation requests. A caught signal, such as that one, makes
 * neither pthread_mutex_lock() nor pthread_join() fail with EINTR, and wakes pthread_cond_wait() up
 * spuriously, with the mutex held. A thread acts upon a cancellation request at a cancellation
 * point, whether the request was pending when the thread reached the point or came while it waited
 * there, and at once with the asynchronous cancellation type: it runs its cleanup handlers, the
 * most recent first, then the destructors of its thread-specific data, and pthread_join() reports
 * PTHREAD_CANCELED. A thread that a cleanup handler creates once its creator acted upon a request
 * with the asynchronous type can be canceled at once too. A thread that disabled cancellation keeps
 * the request pending, and no signal interrupts it meanwhile. The child of fork() does not inherit
 * the request pending for the thread that forked. A thread that returns with a request pending
 * exits with the status that it returns.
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
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

/* Bounds the run, so that a wait that never ends fails the suite. */
#define TEST_TIMEOUT_SECONDS 60

/* Time given to a thread to block, in nanoseconds. */
#define BLOCK_DELAY_NS 50000000L

/* Signal that the C library reserves for cancellation requests, as glibc does. */
#define SIGCANCEL 32

/* Exit status of the process when a thread goes on past the point where it must have acted. */
#define NOT_CANCELED 64

/* Exit status of the process when a thread fails a check. */
#define CHECK_FAILED 96

/* Cancellation points that a thread can wait in. */
enum point {
    POINT_TESTCANCEL,
    POINT_COUNT,
};

static pthread_mutex_t mutex = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t cond = PTHREAD_COND_INITIALIZER;
static pthread_key_t key;

/* Semaphore that is posted only to release a thread. */
static sem_t sem;

/* Thread that a cleanup handler created. */
static pthread_t spawned;

/* Set by a thread right before it waits. */
static atomic_int ready;

/* Number of signals that the handler caught. */
static atomic_int handled;

/* Number of cleanup handlers and destructors that ran, and the arguments that they got. */
static atomic_int records;
static atomic_int record_args[4];

/* Last step that a thread with cancellation disabled went through. */
static atomic_int step;

/* Set once the cancellation request of a thread with cancellation disabled was made. */
static atomic_int requested;

/* Ends the process, from any thread, with a status that tells which check failed. */
static void fail(int status)
{
    _exit(status);
}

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

/*
 * Records that a cleanup handler or a destructor ran, with its argument, then reaches a
 * cancellation point, which acts upon no request while the thread exits.
 */
static void record(void *arg)
{
    int index = atomic_fetch_add(&records, 1);
    if (index < 4) {
        atomic_store(&record_args[index], (int)(intptr_t)arg);
    }
    pthread_testcancel();
}

/* Blocks every signal that the calling thread can block, with a mask that it fills by hand. */
static void block_signals(void)
{
    sigset_t mask;
    memset(&mask, 0xff, sizeof(mask));
    if (pthread_sigmask(SIG_SETMASK, &mask, NULL) != 0) {
        fail(CHECK_FAILED);
    }
}

/* Joins a thread, which must be canceled. */
static void join_canceled(pthread_t thread)
{
    void *status = NULL;
    assert(pthread_join(thread, &status) == 0);
    assert(status == PTHREAD_CANCELED);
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

/* Waits in a cancellation point, which only a cancellation request ends. */
static void wait_in(enum point point)
{
    atomic_store(&ready, 1);
    switch (point) {
        case POINT_TESTCANCEL:
            for (;;) {
                pthread_testcancel();
                (void)sched_yield();
            }
        default:
            break;
    }
    fail(NOT_CANCELED + (int)point);
}

/*
 * Waits in the cancellation point that the argument selects, with a request pending already if its
 * lowest bit is set. The thread blocks every signal that it can, which does not delay cancellation.
 */
static void *wait_point(void *arg)
{
    enum point point = (enum point)((intptr_t)arg / 2);

    block_signals();
    pthread_cleanup_push(record, (void *)1);
    pthread_cleanup_push(record, (void *)2);
    pthread_cleanup_push(record, (void *)3);
    if (pthread_setspecific(key, (void *)4) != 0) {
        fail(CHECK_FAILED + 1);
    }
    if ((((intptr_t)arg % 2) != 0) && (pthread_cancel(pthread_self()) != 0)) {
        fail(CHECK_FAILED + 2);
    }
    wait_in(point);
    pthread_cleanup_pop(0);
    pthread_cleanup_pop(0);
    pthread_cleanup_pop(0);
    return (NULL);
}

/*
 * Cancels a thread in a cancellation point: before it reaches the point if `pending` is set, and
 * while it waits there otherwise. The thread runs its cleanup handlers, the most recent first, then
 * the destructor of its thread-specific value.
 */
static void test_point(enum point point, int pending)
{
    pthread_t thread;

    atomic_store(&ready, 0);
    atomic_store(&records, 0);
    assert(pthread_create(&thread, NULL, wait_point, (void *)(intptr_t)(point * 2 + pending)) == 0);
    if (!pending) {
        wait_blocked();
        assert(pthread_cancel(thread) == 0);
    }
    join_canceled(thread);
    assert(atomic_load(&records) == 4);
    for (int index = 0; index < 4; index++) {
        assert(atomic_load(&record_args[index]) == ((index < 3) ? 3 - index : 4));
    }
}

/*
 * Spins with the asynchronous cancellation type, without reaching a cancellation point. The thread
 * blocks every signal that it can first if the argument is not null.
 */
static void *spin(void *arg)
{
    volatile unsigned long spins = 0;

    if (arg != NULL) {
        block_signals();
    }
    pthread_cleanup_push(record, NULL);
    if (pthread_setcanceltype(PTHREAD_CANCEL_ASYNCHRONOUS, NULL) != 0) {
        fail(CHECK_FAILED + 3);
    }
    atomic_store(&ready, 1);
    for (;;) {
        spins++;
    }
    pthread_cleanup_pop(0);
    return (NULL);
}

/* Cancels a thread that spins with the asynchronous cancellation type. */
static void test_asynchronous(void)
{
    pthread_t thread;

    atomic_store(&ready, 0);
    atomic_store(&records, 0);
    assert(pthread_create(&thread, NULL, spin, (void *)1) == 0);
    wait_blocked();
    assert(pthread_cancel(thread) == 0);
    join_canceled(thread);
    assert(atomic_load(&records) == 1);
}

/* Creates a thread that spins, keeping the signal mask that it inherits, from a cleanup handler. */
static void spawn_spinner(void *arg)
{
    (void)arg;
    if (pthread_create(&spawned, NULL, spin, NULL) != 0) {
        fail(CHECK_FAILED + 13);
    }
}

/* Spins with the asynchronous cancellation type, and creates a thread once canceled. */
static void *spin_and_spawn(void *arg)
{
    volatile unsigned long spins = 0;

    (void)arg;
    pthread_cleanup_push(spawn_spinner, NULL);
    if (pthread_setcanceltype(PTHREAD_CANCEL_ASYNCHRONOUS, NULL) != 0) {
        fail(CHECK_FAILED + 14);
    }
    atomic_store(&ready, 1);
    for (;;) {
        spins++;
    }
    pthread_cleanup_pop(0);
    return (NULL);
}

/*
 * Cancels a thread that a cleanup handler created while its creator acted upon a request with the
 * asynchronous type, in the handler of the reserved signal, which blocks that signal meanwhile. The
 * new thread must not inherit it blocked, or the request could not end its spin.
 */
static void test_cleanup_thread(void)
{
    pthread_t thread;

    atomic_store(&ready, 0);
    atomic_store(&records, 0);
    assert(pthread_create(&thread, NULL, spin_and_spawn, NULL) == 0);
    wait_blocked();
    atomic_store(&ready, 0);
    assert(pthread_cancel(thread) == 0);
    join_canceled(thread);
    wait_blocked();
    assert(pthread_cancel(spawned) == 0);
    join_canceled(spawned);
    assert(atomic_load(&records) == 1);
}

/*
 * Gets a cancellation request with cancellation disabled, which neither interrupts its sleep nor
 * acts at a cancellation point. Then enables cancellation, with the deferred type (mode 0), with
 * the asynchronous type (mode 1), or switches to the asynchronous type once enabled (mode 2).
 */
static void *disabled(void *arg)
{
    struct timespec nap = {.tv_sec = 0, .tv_nsec = BLOCK_DELAY_NS};
    intptr_t mode = (intptr_t)arg;

    if (pthread_setcancelstate(PTHREAD_CANCEL_DISABLE, NULL) != 0) {
        fail(CHECK_FAILED + 4);
    }
    atomic_store(&ready, 1);
    /* Sleep with cancellation disabled until the request is made. */
    do {
        if (nanosleep(&nap, NULL) != 0) {
            fail(CHECK_FAILED + 5);
        }
    } while (atomic_load(&requested) == 0);
    pthread_testcancel();
    atomic_store(&step, 1);
    if (mode == 1) {
        if (pthread_setcanceltype(PTHREAD_CANCEL_ASYNCHRONOUS, NULL) != 0) {
            fail(CHECK_FAILED + 6);
        }
        atomic_store(&step, 2);
        (void)pthread_setcancelstate(PTHREAD_CANCEL_ENABLE, NULL);
    } else {
        if (pthread_setcancelstate(PTHREAD_CANCEL_ENABLE, NULL) != 0) {
            fail(CHECK_FAILED + 7);
        }
        atomic_store(&step, 2);
        if (mode == 2) {
            (void)pthread_setcanceltype(PTHREAD_CANCEL_ASYNCHRONOUS, NULL);
        } else {
            pthread_testcancel();
        }
    }
    fail(NOT_CANCELED + POINT_COUNT);
    return (NULL);
}

/* Checks how a thread with cancellation disabled handles a request. */
static void test_disabled(int mode)
{
    pthread_t thread;

    atomic_store(&ready, 0);
    atomic_store(&step, 0);
    atomic_store(&requested, 0);
    assert(pthread_create(&thread, NULL, disabled, (void *)(intptr_t)mode) == 0);
    wait_blocked();
    assert(pthread_cancel(thread) == 0);
    atomic_store(&requested, 1);
    join_canceled(thread);
    assert(atomic_load(&step) == 2);
}

/* Returns its argument. */
static void *finish(void *arg)
{
    atomic_store(&ready, 1);
    return (arg);
}

/* Requests its own cancellation, then returns its argument, which is its thread-specific value. */
static void *finish_pending(void *arg)
{
    if ((pthread_setspecific(key, arg) != 0) || (pthread_cancel(pthread_self()) != 0)) {
        fail(CHECK_FAILED + 15);
    }
    return (arg);
}

/* Checks requests that target no running thread, and a thread that returns with one pending. */
static void test_errors(void)
{
    pthread_t thread;
    void *status = NULL;

    assert(pthread_cancel((pthread_t)UINT32_MAX) == ESRCH);

    /* A thread that finished keeps its exit status. */
    atomic_store(&ready, 0);
    assert(pthread_create(&thread, NULL, finish, (void *)7) == 0);
    wait_blocked();
    assert(pthread_cancel(thread) == 0);
    assert(pthread_join(thread, &status) == 0);
    assert(status == (void *)7);

    /* So does a thread that returns with a request pending: its destructor acts upon no request. */
    atomic_store(&records, 0);
    assert(pthread_create(&thread, NULL, finish_pending, (void *)7) == 0);
    assert(pthread_join(thread, &status) == 0);
    assert((status == (void *)7) && (atomic_load(&records) == 1));
}

/* Ends a child that acted upon the cancellation request of the thread of its parent. */
static void exit_inherited(void *arg)
{
    (void)arg;
    _exit(CHECK_FAILED + 12);
}

/*
 * Forks with a cancellation request pending for the calling thread, which disabled cancellation.
 * The child does not inherit the request, and cancels a thread of its own.
 */
static void *fork_pending(void *arg)
{
    int status = 0;
    pid_t child;

    (void)arg;
    if ((pthread_setcancelstate(PTHREAD_CANCEL_DISABLE, NULL) != 0) ||
        (pthread_cancel(pthread_self()) != 0)) {
        fail(CHECK_FAILED + 10);
    }
    child = fork();
    if (child == 0) {
        pthread_cleanup_push(exit_inherited, NULL);
        (void)pthread_setcancelstate(PTHREAD_CANCEL_ENABLE, NULL);
        pthread_testcancel();
        pthread_cleanup_pop(0);
        test_point(POINT_TESTCANCEL, 0);
        _exit(0);
    }
    if ((child < 0) || (waitpid(child, &status, 0) != child) || !WIFEXITED(status) ||
        (WEXITSTATUS(status) != 0)) {
        fail(CHECK_FAILED + 11);
    }
    (void)pthread_setcancelstate(PTHREAD_CANCEL_ENABLE, NULL);
    pthread_testcancel();
    fail(NOT_CANCELED + POINT_COUNT + 1);
    return (NULL);
}

/* Checks that the child of fork() does not inherit the request pending for the thread that forked. */
static void test_fork(void)
{
    pthread_t thread;

    assert(pthread_create(&thread, NULL, fork_pending, NULL) == 0);
    join_canceled(thread);
}

int main(void)
{
    (void)alarm(TEST_TIMEOUT_SECONDS);
    assert(sem_init(&sem, 0, 0) == 0);
    assert(pthread_key_create(&key, record) == 0);

    test_reserved_signal();
    test_signaled_waits();
    for (int point = 0; point < POINT_COUNT; point++) {
        test_point((enum point)point, 1);
        test_point((enum point)point, 0);
    }
    test_asynchronous();
    test_cleanup_thread();
    for (int mode = 0; mode < 3; mode++) {
        test_disabled(mode);
    }
    test_errors();
    test_fork();

    (void)alarm(0);
    return (0);
}
