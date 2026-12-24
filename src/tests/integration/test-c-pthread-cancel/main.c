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
 * exits with the status that it returns. Another thread can cancel the main thread of a
 * process. The waits of the threads library, the sleep functions and sigsuspend() act upon a
 * pending request on entry, and upon a request that comes while the thread waits in them: a thread
 * canceled in a condition wait holds the mutex again in its cleanup handlers, and one canceled in
 * pthread_join() leaves its target joinable, and one that a signal woke up passes that signal on.
 * Nor does a canceled waiter of an unnamed semaphore lose the post that woke it up. The
 * initialization of pthread_once() that a request ends runs again. The function of a SIGEV_THREAD
 * timer runs with the cancellation state of a new thread, whatever state its previous call left,
 * and another thread can cancel it while it waits. A timed wait on a condition variable or an
 * unnamed semaphore that expired acts upon a request that came while it reacquired its lock. The
 * I/O functions that are cancellation points act upon a pending request on entry too, and those
 * that block upon a request that comes while the thread waits in them, but neither the stdio
 * functions, nor syslog(), nor assert() act upon a request.
 */

#include <aio.h>
#include <assert.h>
#include <errno.h>
#include <fcntl.h>
#include <mqueue.h>
#include <poll.h>
#include <pthread.h>
#include <sched.h>
#include <semaphore.h>
#include <signal.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/select.h>
#include <sys/socket.h>
#include <sys/uio.h>
#include <sys/wait.h>
#include <syslog.h>
#include <termios.h>
#include <time.h>
#include <unistd.h>

/* Bounds the run, so that a wait that never ends fails the suite. */
#define TEST_TIMEOUT_SECONDS 60

/* Time given to a thread to block, in nanoseconds. */
#define BLOCK_DELAY_NS 50000000L

/* Signal that the C library reserves for cancellation requests, as glibc does. */
#define SIGCANCEL 32

/* Exit status of the process when a thread goes on past the point where it must have acted. */
#define NOT_CANCELED 32

/* Exit status of the process when a thread fails a check. */
#define CHECK_FAILED 96

/* Size of the messages of the message queues. */
#define MESSAGE_SIZE 8

/* Exit status of a process that abort() ends, as the process blocks SIGABRT. */
#define STATUS_ABORTED 134

/* Scratch file whose record lock a child holds while fcntl() waits for it. */
#define LOCK_FILE "cancel-lock-file"

/*
 * Cancellation points. A thread waits in those before POINT_WAIT_COUNT until a request ends the
 * wait, and the others return at once unless a request is pending.
 */
enum point {
    POINT_TESTCANCEL,
    POINT_JOIN,
    POINT_COND_WAIT,
    POINT_COND_TIMEDWAIT,
    POINT_SEM_WAIT,
    POINT_SEM_TIMEDWAIT,
    POINT_NANOSLEEP,
    POINT_CLOCK_NANOSLEEP,
    POINT_SLEEP,
    POINT_USLEEP,
    POINT_SIGSUSPEND,
    POINT_READ,
    POINT_READV,
    POINT_POLL,
    POINT_SELECT,
    POINT_WAITPID,
    POINT_MQ_RECEIVE,
    POINT_MQ_SEND,
    POINT_AIO_SUSPEND,
    POINT_FCNTL,
    POINT_CLOSE,
    POINT_WAIT_COUNT,
    POINT_WRITE = POINT_WAIT_COUNT,
    POINT_WRITEV,
    POINT_PREAD,
    POINT_PWRITE,
    POINT_PREADV,
    POINT_PWRITEV,
    POINT_OPEN,
    POINT_OPENAT,
    POINT_CREAT,
    POINT_FSYNC,
    POINT_FDATASYNC,
    POINT_MSYNC,
    POINT_WAIT,
    POINT_TCDRAIN,
    POINT_LOCKF,
    POINT_ACCEPT,
    POINT_ACCEPT4,
    POINT_CONNECT,
    POINT_RECV,
    POINT_RECVFROM,
    POINT_RECVMSG,
    POINT_SEND,
    POINT_SENDTO,
    POINT_SENDMSG,
    POINT_MQ_TIMEDRECEIVE,
    POINT_MQ_TIMEDSEND,
    POINT_COUNT,
};

static pthread_mutex_t mutex = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t cond = PTHREAD_COND_INITIALIZER;
static pthread_key_t key;
static pthread_once_t once = PTHREAD_ONCE_INIT;

/* Semaphore that is posted only to release a thread. */
static sem_t sem;

/* Semaphore that is never posted. */
static sem_t never;

/*
 * Pipe that is written only to end an asynchronous read of a byte from it, and message queues that
 * are always empty and always full.
 */
static int pipe_fds[2];
static mqd_t empty_queue;
static mqd_t full_queue;

/* Asynchronous read of a byte from the pipe, which aio_suspend() and close() wait for. */
static struct aiocb pipe_read;
static char pipe_byte;

/* Descriptor of the scratch file, whose record lock fcntl() waits for. */
static int lock_fd;

/* Thread that pthread_join() waits for in a cancellation point. */
static pthread_t blocker;

/* Child that waitpid() waits for in a cancellation point, or that holds a record lock. */
static pid_t child;

/* Main thread of a child, which another thread cancels. */
static pthread_t main_thread;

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

/* Unlocks the mutex, which a thread canceled in a condition wait holds again. */
static void unlock_mutex(void *arg)
{
    (void)arg;
    if (pthread_mutex_unlock(&mutex) != 0) {
        fail(CHECK_FAILED + 16);
    }
}

/* Waits on the condition variable, which is never signaled, with the mutex held. */
static void wait_on_cond(int timed, const struct timespec *deadline)
{
    if (pthread_mutex_lock(&mutex) != 0) {
        fail(CHECK_FAILED + 17);
    }
    pthread_cleanup_push(unlock_mutex, NULL);
    for (;;) {
        if (timed) {
            (void)pthread_cond_timedwait(&cond, &mutex, deadline);
        } else {
            (void)pthread_cond_wait(&cond, &mutex);
        }
    }
    pthread_cleanup_pop(0);
}

/*
 * Waits in a cancellation point, which only a cancellation request ends, or calls one that returns
 * at once unless a request is pending.
 */
static void wait_in(enum point point)
{
    struct timespec forever = {.tv_sec = TEST_TIMEOUT_SECONDS, .tv_nsec = 0};
    struct timespec past = {.tv_sec = 0, .tv_nsec = 0};
    struct timespec deadline;
    struct pollfd poll_fd = {.fd = pipe_fds[0], .events = POLLIN, .revents = 0};
    const struct aiocb *reads[] = {&pipe_read};
    struct flock lock = {.l_type = F_WRLCK, .l_whence = SEEK_SET, .l_start = 0, .l_len = 0};
    struct sockaddr address;
    struct msghdr message;
    struct iovec vector;
    char buffer[MESSAGE_SIZE] = {0};
    sigset_t mask;
    fd_set set;

    memset(&address, 0, sizeof(address));
    memset(&message, 0, sizeof(message));
    vector.iov_base = buffer;
    vector.iov_len = 1;
    if ((clock_gettime(CLOCK_REALTIME, &deadline) != 0) || (sigemptyset(&mask) != 0)) {
        fail(CHECK_FAILED + 18);
    }
    deadline.tv_sec += TEST_TIMEOUT_SECONDS;
    FD_ZERO(&set);
    FD_SET(pipe_fds[0], &set);
    atomic_store(&ready, 1);
    switch (point) {
        case POINT_TESTCANCEL:
            for (;;) {
                pthread_testcancel();
                (void)sched_yield();
            }
        case POINT_JOIN:
            (void)pthread_join(blocker, NULL);
            break;
        case POINT_COND_WAIT:
        case POINT_COND_TIMEDWAIT:
            wait_on_cond(point == POINT_COND_TIMEDWAIT, &deadline);
            break;
        case POINT_SEM_WAIT:
            (void)sem_wait(&never);
            break;
        case POINT_SEM_TIMEDWAIT:
            (void)sem_timedwait(&never, &deadline);
            break;
        case POINT_NANOSLEEP:
            (void)nanosleep(&forever, NULL);
            break;
        case POINT_CLOCK_NANOSLEEP:
            (void)clock_nanosleep(CLOCK_MONOTONIC, 0, &forever, NULL);
            break;
        case POINT_SLEEP:
            (void)sleep(TEST_TIMEOUT_SECONDS);
            break;
        case POINT_USLEEP:
            (void)usleep(TEST_TIMEOUT_SECONDS * 1000000U);
            break;
        case POINT_SIGSUSPEND:
            (void)sigsuspend(&mask);
            break;
        case POINT_READ:
            (void)read(pipe_fds[0], buffer, 1);
            break;
        case POINT_READV:
            (void)readv(pipe_fds[0], &vector, 1);
            break;
        case POINT_POLL:
            (void)poll(&poll_fd, 1, -1);
            break;
        case POINT_SELECT:
            (void)select(pipe_fds[0] + 1, &set, NULL, NULL, NULL);
            break;
        case POINT_WAITPID:
            (void)waitpid(child, NULL, 0);
            break;
        case POINT_MQ_RECEIVE:
            (void)mq_receive(empty_queue, buffer, sizeof(buffer), NULL);
            break;
        case POINT_MQ_SEND:
            (void)mq_send(full_queue, buffer, 1, 0);
            break;
        case POINT_AIO_SUSPEND:
            (void)aio_suspend(reads, 1, NULL);
            break;
        case POINT_FCNTL:
            (void)fcntl(lock_fd, F_SETLKW, &lock);
            break;
        case POINT_CLOSE:
            (void)close(pipe_fds[0]);
            break;
        /* The others are given invalid arguments, which they would reject at once. */
        case POINT_WRITE:
            (void)write(-1, buffer, 1);
            break;
        case POINT_WRITEV:
            (void)writev(-1, &vector, 1);
            break;
        case POINT_PREAD:
            (void)pread(-1, buffer, 1, 0);
            break;
        case POINT_PWRITE:
            (void)pwrite(-1, buffer, 1, 0);
            break;
        case POINT_PREADV:
            (void)preadv(-1, &vector, 1, 0);
            break;
        case POINT_PWRITEV:
            (void)pwritev(-1, &vector, 1, 0);
            break;
        case POINT_OPEN:
            (void)open("", O_RDONLY);
            break;
        case POINT_OPENAT:
            (void)openat(AT_FDCWD, "", O_RDONLY);
            break;
        case POINT_CREAT:
            (void)creat("", 0600);
            break;
        case POINT_FSYNC:
            (void)fsync(-1);
            break;
        case POINT_FDATASYNC:
            (void)fdatasync(-1);
            break;
        case POINT_MSYNC:
            (void)msync(NULL, 0, -1);
            break;
        case POINT_WAIT:
            (void)wait(NULL);
            break;
        case POINT_TCDRAIN:
            (void)tcdrain(-1);
            break;
        case POINT_LOCKF:
            (void)lockf(-1, F_LOCK, 0);
            break;
        case POINT_ACCEPT:
            (void)accept(-1, NULL, NULL);
            break;
        case POINT_ACCEPT4:
            (void)accept4(-1, NULL, NULL, -1);
            break;
        case POINT_CONNECT:
            (void)connect(-1, &address, sizeof(address));
            break;
        case POINT_RECV:
            (void)recv(-1, buffer, 1, 0);
            break;
        case POINT_RECVFROM:
            (void)recvfrom(-1, buffer, 1, 0, NULL, NULL);
            break;
        case POINT_RECVMSG:
            (void)recvmsg(-1, &message, 0);
            break;
        case POINT_SEND:
            (void)send(-1, buffer, 1, 0);
            break;
        case POINT_SENDTO:
            (void)sendto(-1, buffer, 1, 0, &address, sizeof(address));
            break;
        case POINT_SENDMSG:
            (void)sendmsg(-1, &message, 0);
            break;
        case POINT_MQ_TIMEDRECEIVE:
            (void)mq_timedreceive(empty_queue, buffer, sizeof(buffer), NULL, &past);
            break;
        case POINT_MQ_TIMEDSEND:
            (void)mq_timedsend(full_queue, buffer, 1, 0, &past);
            break;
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
 * Requests the cancellation of a thread that waits in a cancellation point, until the thread acts
 * upon it. The signal of a request that comes right before the wait starts is handled before the
 * wait, which it then does not end, so the request is made again, which sends the signal again. A
 * detached thread may be reaped once it acted upon a request, after which a request fails.
 */
static void cancel_waiting(pthread_t thread)
{
    struct timespec delay = {.tv_sec = 0, .tv_nsec = BLOCK_DELAY_NS};
    int error = 0;

    do {
        error = pthread_cancel(thread);
        assert((error == 0) || ((error == ESRCH) && (atomic_load(&records) != 0)));
        assert(nanosleep(&delay, NULL) == 0);
    } while (atomic_load(&records) == 0);
}

/*
 * Creates the scratch file, and forks a child that holds a write lock of the whole file until it is
 * killed. Returns once the lock of the child conflicts with one of the calling process.
 */
static void hold_lock(void)
{
    struct flock lock = {.l_type = F_WRLCK, .l_whence = SEEK_SET, .l_start = 0, .l_len = 0};

    lock_fd = open(LOCK_FILE, O_CREAT | O_RDWR, 0600);
    assert(lock_fd >= 0);
    child = fork();
    if (child == 0) {
        if (fcntl(lock_fd, F_SETLK, &lock) != 0) {
            _exit(CHECK_FAILED + 29);
        }
        for (;;) {
            (void)sleep(TEST_TIMEOUT_SECONDS);
        }
    }
    assert(child > 0);
    do {
        lock.l_type = F_WRLCK;
        assert(fcntl(lock_fd, F_GETLK, &lock) == 0);
        (void)sched_yield();
    } while (lock.l_type == F_UNLCK);
}

/*
 * Cancels a thread in a cancellation point: before it reaches the point if `pending` is set, and
 * while it waits there otherwise. The thread runs its cleanup handlers, the most recent first, then
 * the destructor of its thread-specific value.
 */
static void test_point(enum point point, int pending)
{
    struct timespec delay = {.tv_sec = 0, .tv_nsec = BLOCK_DELAY_NS};
    pthread_t thread;

    atomic_store(&ready, 0);
    atomic_store(&records, 0);
    if (point == POINT_JOIN) {
        assert(pthread_create(&blocker, NULL, wait_semaphore, NULL) == 0);
    } else if (point == POINT_WAITPID) {
        child = fork();
        if (child == 0) {
            for (;;) {
                (void)sleep(TEST_TIMEOUT_SECONDS);
            }
        }
        assert(child > 0);
    } else if ((point == POINT_AIO_SUSPEND) || (point == POINT_CLOSE)) {
        /* close() waits only for a read that the worker runs, and cancels a queued one. */
        do {
            memset(&pipe_read, 0, sizeof(pipe_read));
            pipe_read.aio_fildes = pipe_fds[0];
            pipe_read.aio_buf = &pipe_byte;
            pipe_read.aio_nbytes = 1;
            pipe_read.aio_sigevent.sigev_notify = SIGEV_NONE;
            assert(aio_read(&pipe_read) == 0);
            assert(nanosleep(&delay, NULL) == 0);
        } while ((point == POINT_CLOSE) && (aio_cancel(pipe_fds[0], &pipe_read) == AIO_CANCELED) &&
                 (aio_return(&pipe_read) == -1));
    } else if (point == POINT_FCNTL) {
        hold_lock();
    }
    assert(pthread_create(&thread, NULL, wait_point, (void *)(intptr_t)(point * 2 + pending)) == 0);
    if (!pending) {
        wait_blocked();
        /* A thread waiting on the condition variable released the mutex, which it held before. */
        if ((point == POINT_COND_WAIT) || (point == POINT_COND_TIMEDWAIT)) {
            assert(pthread_mutex_lock(&mutex) == 0);
            assert(pthread_mutex_unlock(&mutex) == 0);
        }
        cancel_waiting(thread);
    }
    join_canceled(thread);
    assert(atomic_load(&records) == 4);
    for (int index = 0; index < 4; index++) {
        assert(atomic_load(&record_args[index]) == ((index < 3) ? 3 - index : 4));
    }
    /*
     * The thread, child, or read that the canceled thread waited for is still to be joined, reaped,
     * or ended.
     */
    if (point == POINT_JOIN) {
        assert(sem_post(&sem) == 0);
        assert(pthread_join(blocker, NULL) == 0);
    } else if ((point == POINT_WAITPID) || (point == POINT_FCNTL)) {
        assert(kill(child, SIGKILL) == 0);
        assert(waitpid(child, NULL, 0) == child);
        if (point == POINT_FCNTL) {
            assert((close(lock_fd) == 0) && (unlink(LOCK_FILE) == 0));
        }
    } else if ((point == POINT_AIO_SUSPEND) || (point == POINT_CLOSE)) {
        assert(write(pipe_fds[1], &pipe_byte, 1) == 1);
        while (aio_error(&pipe_read) == EINPROGRESS) {
            (void)sched_yield();
        }
        assert(aio_return(&pipe_read) == 1);
    }
}

static void *spin(void *arg);

/* Creates a thread that spins, keeping the signal mask that it inherits, from a cleanup handler. */
static void spawn_spinner(void *arg)
{
    (void)arg;
    if (pthread_create(&spawned, NULL, spin, NULL) != 0) {
        fail(CHECK_FAILED + 13);
    }
}

/*
 * Spins with the asynchronous cancellation type, without reaching a cancellation point. The thread
 * blocks every signal that it can first if the argument is 1, and its cleanup handler creates a
 * thread that spins if the argument is 2.
 */
static void *spin(void *arg)
{
    volatile unsigned long spins = 0;

    if (arg == (void *)1) {
        block_signals();
    }
    pthread_cleanup_push((arg == (void *)2) ? spawn_spinner : record, NULL);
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
    assert(pthread_create(&thread, NULL, spin, (void *)2) == 0);
    wait_blocked();
    atomic_store(&ready, 0);
    assert(pthread_cancel(thread) == 0);
    join_canceled(thread);
    wait_blocked();
    assert(pthread_cancel(spawned) == 0);
    join_canceled(spawned);
    assert(atomic_load(&records) == 1);
}

/* Predicate of the condition variable that the waiters of test_cond_handoff() wait for. */
static int go;

/* Number of waiters of test_cond_handoff() that returned from the condition wait. */
static atomic_int returned;

/* Waits on the condition variable until the predicate is set, counts its return, and goes on. */
static void *wait_go(void *arg)
{
    (void)arg;
    if (pthread_mutex_lock(&mutex) != 0) {
        fail(CHECK_FAILED + 21);
    }
    pthread_cleanup_push(unlock_mutex, NULL);
    atomic_store(&ready, 1);
    while (go == 0) {
        (void)pthread_cond_wait(&cond, &mutex);
    }
    atomic_fetch_add(&returned, 1);
    pthread_cleanup_pop(1);
    pthread_testcancel();
    return (NULL);
}

/* Starts a waiter of test_cond_handoff(), and waits until it waits on the condition variable. */
static void start_waiter(pthread_t *thread)
{
    atomic_store(&ready, 0);
    assert(pthread_create(thread, NULL, wait_go, NULL) == 0);
    wait_blocked();
    assert(pthread_mutex_lock(&mutex) == 0);
    assert(pthread_mutex_unlock(&mutex) == 0);
}

/*
 * Cancels the first of two waiters of the condition variable once a signal woke it up, while it
 * waits for the mutex, which the main thread holds. The kernel wakes the waiters up in the order in
 * which they wait, and the request interrupts the reacquisition of the mutex: the canceled waiter
 * must pass the signal on, or the second waiter never wakes up.
 */
static void test_cond_handoff(void)
{
    struct timespec delay = {.tv_sec = 0, .tv_nsec = BLOCK_DELAY_NS};
    pthread_t first;
    pthread_t second;

    go = 0;
    atomic_store(&returned, 0);
    start_waiter(&first);
    start_waiter(&second);
    assert(pthread_mutex_lock(&mutex) == 0);
    go = 1;
    assert(pthread_cond_signal(&cond) == 0);
    assert(nanosleep(&delay, NULL) == 0);
    assert(pthread_cancel(first) == 0);
    assert(nanosleep(&delay, NULL) == 0);
    assert(pthread_mutex_unlock(&mutex) == 0);
    join_canceled(first);
    /* If the request came too late, the first waiter returned, and the second needs a signal. */
    if (atomic_load(&returned) != 0) {
        assert(pthread_cond_signal(&cond) == 0);
    }
    assert(pthread_join(second, NULL) == 0);
}

/* Unnamed semaphore that the waiters of test_sem_handoff() wait for. */
static sem_t handoff;

/* Waits for the semaphore of test_sem_handoff(), counts its return, and goes on. */
static void *wait_handoff(void *arg)
{
    (void)arg;
    atomic_store(&ready, 1);
    if (sem_wait(&handoff) == 0) {
        atomic_fetch_add(&returned, 1);
    }
    pthread_testcancel();
    return (NULL);
}

/* Starts a waiter of test_sem_handoff(), and waits until it waits for the semaphore. */
static void start_sem_waiter(pthread_t *thread)
{
    atomic_store(&ready, 0);
    assert(pthread_create(thread, NULL, wait_handoff, NULL) == 0);
    wait_blocked();
    assert(pthread_mutex_lock(&handoff.__lock) == 0);
    assert(pthread_mutex_unlock(&handoff.__lock) == 0);
}

/*
 * Cancels the first of two waiters of an unnamed semaphore once a post woke it up, while it waits
 * for the lock of the semaphore, which the main thread holds: the waiter must take the semaphore,
 * or the post is lost while the second waiter sleeps. The main thread posts as sem_post() does,
 * through the members of the semaphore, so as to keep its lock meanwhile.
 */
static void test_sem_handoff(void)
{
    struct timespec delay = {.tv_sec = 0, .tv_nsec = BLOCK_DELAY_NS};
    pthread_t first;
    pthread_t second;
    int value = -1;

    assert(sem_init(&handoff, 0, 0) == 0);
    atomic_store(&returned, 0);
    start_sem_waiter(&first);
    start_sem_waiter(&second);
    assert(pthread_mutex_lock(&handoff.__lock) == 0);
    handoff.__count = 1;
    assert(pthread_cond_signal(&handoff.__cond) == 0);
    assert(nanosleep(&delay, NULL) == 0);
    assert(pthread_cancel(first) == 0);
    assert(nanosleep(&delay, NULL) == 0);
    assert(pthread_mutex_unlock(&handoff.__lock) == 0);
    join_canceled(first);
    /* The first waiter took the semaphore, so the next post releases the second one. */
    assert((sem_getvalue(&handoff, &value) == 0) && (value == 0));
    assert(sem_post(&handoff) == 0);
    assert(pthread_join(second, NULL) == 0);
    assert(atomic_load(&returned) == 2);
    assert(sem_destroy(&handoff) == 0);
}

/* Deadline of the timed waits of test_timeout(). */
static struct timespec timeout;

/*
 * Waits until the deadline on the condition variable, or for the semaphore that is never posted if
 * the argument is not null. The deadline passes while the main thread holds the lock of the wait.
 */
static void *wait_timeout(void *arg)
{
    if (arg == NULL) {
        if (pthread_mutex_lock(&mutex) != 0) {
            fail(CHECK_FAILED + 30);
        }
        pthread_cleanup_push(unlock_mutex, NULL);
        atomic_store(&ready, 1);
        (void)pthread_cond_timedwait(&cond, &mutex, &timeout);
        pthread_cleanup_pop(1);
    } else {
        atomic_store(&ready, 1);
        (void)sem_timedwait(&never, &timeout);
    }
    fail(NOT_CANCELED + POINT_COUNT + ((arg == NULL) ? 4 : 5));
    return (NULL);
}

/*
 * Checks that a thread whose timed wait expired acts upon a request that interrupts the
 * reacquisition of the lock of the wait, which the main thread holds past the deadline: the mutex
 * of a condition wait, or the lock of an unnamed semaphore if `semaphore` is set.
 */
static void test_timeout(int semaphore)
{
    struct timespec past = {.tv_sec = 1, .tv_nsec = 4 * BLOCK_DELAY_NS};
    struct timespec delay = {.tv_sec = 0, .tv_nsec = 4 * BLOCK_DELAY_NS};
    pthread_mutex_t *lock = (semaphore != 0) ? &never.__lock : &mutex;
    pthread_t thread;

    assert(clock_gettime(CLOCK_REALTIME, &timeout) == 0);
    timeout.tv_sec += 1;
    atomic_store(&ready, 0);
    assert(pthread_create(&thread, NULL, wait_timeout, (void *)(intptr_t)semaphore) == 0);
    wait_blocked();
    assert(pthread_mutex_lock(lock) == 0);
    assert(nanosleep(&past, NULL) == 0);
    assert(pthread_cancel(thread) == 0);
    assert(nanosleep(&delay, NULL) == 0);
    assert(pthread_mutex_unlock(lock) == 0);
    join_canceled(thread);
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

/* Template of the name of the scratch file that mkostemp() creates, and its descriptor. */
static char scratch[] = "cancel-scratch-XXXXXX";
static int scratch_fd;

/*
 * Writes to a stream and flushes it, flushes every stream, logs a message to standard error, and
 * creates a scratch file with mkostemp(), with a request pending: neither the stdio functions, nor
 * syslog(), nor mkostemp() act upon the request, which would leave a stream half written, or a
 * lock held.
 */
static void *write_pending(void *arg)
{
    FILE *stream = (FILE *)arg;

    if ((fputc('x', stream) == EOF) || (pthread_cancel(pthread_self()) != 0) ||
        (fflush(stream) != 0) || (fputc('y', stream) == EOF) || (fflush(NULL) != 0)) {
        fail(CHECK_FAILED + 19);
    }
    openlog("test-c-pthread-cancel", LOG_PERROR, LOG_USER);
    syslog(LOG_INFO, "a pending cancellation request");
    scratch_fd = mkostemp(scratch, 0);
    if (scratch_fd < 0) {
        fail(CHECK_FAILED + 31);
    }
    atomic_store(&step, 1);
    pthread_testcancel();
    fail(NOT_CANCELED + POINT_COUNT + 2);
    return (NULL);
}

/* Checks that the stdio functions, syslog() and mkostemp() do not act upon a pending request. */
static void test_stdio(void)
{
    pthread_t thread;
    FILE *stream;
    int fds[2];
    char bytes[2] = {0};

    assert(pipe(fds) == 0);
    stream = fdopen(fds[1], "w");
    assert(stream != NULL);
    atomic_store(&step, 0);
    assert(pthread_create(&thread, NULL, write_pending, stream) == 0);
    join_canceled(thread);
    assert(atomic_load(&step) == 1);
    /* The locks of the list of streams and of the log are free. */
    assert(fflush(NULL) == 0);
    closelog();
    assert((read(fds[0], bytes, 2) == 2) && (bytes[0] == 'x') && (bytes[1] == 'y'));
    assert(fclose(stream) == 0);
    assert(close(fds[0]) == 0);
    assert((close(scratch_fd) == 0) && (unlink(scratch) == 0));
}

/* Ends the child of test_assert() if its main thread went on past its failed assertion. */
static void *exit_late(void *arg)
{
    struct timespec delay = {.tv_sec = 1, .tv_nsec = 0};

    (void)arg;
    (void)nanosleep(&delay, NULL);
    _exit(CHECK_FAILED + 22);
    return (NULL);
}

/*
 * Checks that a failed assertion aborts the process of a thread with a request pending: assert()
 * writes, but it is not a cancellation point. The child blocks SIGABRT, so that abort() ends it
 * with a status of its own, and another thread ends it with another one if the assertion did not.
 */
static void test_assert(void)
{
    int status = 0;
    pid_t child = fork();

    if (child == 0) {
        pthread_t thread;
        sigset_t set;
        if ((sigemptyset(&set) != 0) || (sigaddset(&set, SIGABRT) != 0) ||
            (pthread_sigmask(SIG_BLOCK, &set, NULL) != 0) ||
            (pthread_create(&thread, NULL, exit_late, NULL) != 0) ||
            (pthread_cancel(pthread_self()) != 0)) {
            _exit(CHECK_FAILED + 23);
        }
        assert(!"a failed assertion aborts the process");
        _exit(CHECK_FAILED + 24);
    }
    assert(child > 0);
    assert(waitpid(child, &status, 0) == child);
    assert(WIFEXITED(status) && (WEXITSTATUS(status) == STATUS_ABORTED));
}

/* Number of times that the initialization of pthread_once() ran. */
static atomic_int once_runs;

/* Initializes once: the first time, cancels the calling thread, which ends the initialization. */
static void init_once(void)
{
    if (atomic_fetch_add(&once_runs, 1) == 0) {
        (void)pthread_cancel(pthread_self());
        pthread_testcancel();
        fail(NOT_CANCELED + POINT_COUNT + 3);
    }
}

/* Calls pthread_once(). */
static void *call_once(void *arg)
{
    (void)arg;
    if (pthread_once(&once, init_once) != 0) {
        fail(CHECK_FAILED + 20);
    }
    return (NULL);
}

/*
 * Checks that an initialization of pthread_once() that a request ends leaves the control as if
 * pthread_once() was never called: the next call runs the initialization again.
 */
static void test_once(void)
{
    pthread_t thread;

    assert(pthread_create(&thread, NULL, call_once, NULL) == 0);
    join_canceled(thread);
    assert(pthread_create(&thread, NULL, call_once, NULL) == 0);
    assert(pthread_join(thread, NULL) == 0);
    assert(atomic_load(&once_runs) == 2);
}

/* Number of calls of the function of a SIGEV_THREAD timer. */
static atomic_int notifications;

/* Thread on which that function waits until another thread cancels it. */
static pthread_t notified;

/* Ends the process if the function of a SIGEV_THREAD timer acts upon a request. */
static void fail_canceled(void *arg)
{
    (void)arg;
    fail(CHECK_FAILED + 27);
}

/*
 * Function of a SIGEV_THREAD timer, which runs with the cancellation state of a new thread,
 * whatever state its previous call left: the first call leaves cancellation disabled, the
 * asynchronous type, and a request pending. The second call waits until another thread cancels it,
 * and the third one runs on the helper thread that then takes over.
 */
static void notify(union sigval value)
{
    int state = -1;
    int type = -1;

    (void)value;
    if ((pthread_setcancelstate(PTHREAD_CANCEL_DISABLE, &state) != 0) ||
        (pthread_setcanceltype(PTHREAD_CANCEL_ASYNCHRONOUS, &type) != 0) ||
        (state != PTHREAD_CANCEL_ENABLE) || (type != PTHREAD_CANCEL_DEFERRED)) {
        fail(CHECK_FAILED + 25);
    }
    switch (atomic_fetch_add(&notifications, 1)) {
        case 0:
            if (pthread_cancel(pthread_self()) != 0) {
                fail(CHECK_FAILED + 26);
            }
            break;
        case 1:
            /* With the asynchronous type, the thread would act at once upon a pending request. */
            pthread_cleanup_push(fail_canceled, NULL);
            if ((pthread_setcancelstate(PTHREAD_CANCEL_ENABLE, NULL) != 0) ||
                (pthread_setcanceltype(PTHREAD_CANCEL_DEFERRED, NULL) != 0)) {
                fail(CHECK_FAILED + 28);
            }
            pthread_cleanup_pop(0);
            notified = pthread_self();
            pthread_cleanup_push(record, (void *)1);
            atomic_store(&ready, 1);
            for (;;) {
                (void)sleep(TEST_TIMEOUT_SECONDS);
            }
            pthread_cleanup_pop(0);
            break;
        default:
            break;
    }
}

/*
 * Checks that the function of a SIGEV_THREAD timer runs with the cancellation state of a new
 * thread, and that another thread can cancel it while it waits: the timer goes on.
 */
static void test_timer_function(void)
{
    struct itimerspec period = {{0, BLOCK_DELAY_NS}, {0, BLOCK_DELAY_NS}};
    struct sigevent event;
    timer_t timer;

    memset(&event, 0, sizeof(event));
    event.sigev_notify = SIGEV_THREAD;
    event.sigev_notify_function = notify;
    atomic_store(&ready, 0);
    atomic_store(&records, 0);
    assert(timer_create(CLOCK_MONOTONIC, &event, &timer) == 0);
    assert(timer_settime(timer, 0, &period, NULL) == 0);
    wait_blocked();
    cancel_waiting(notified);
    while (atomic_load(&notifications) < 3) {
        (void)sched_yield();
    }
    assert(timer_delete(timer) == 0);
    assert(atomic_load(&records) == 1);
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

/* Records that the main thread acted upon its cancellation request. */
static void main_canceled(void *arg)
{
    atomic_store((atomic_int *)arg, 1);
}

/* Cancels the main thread, and ends the process once the main thread acted upon the request. */
static void *cancel_main(void *arg)
{
    if (pthread_cancel(main_thread) != 0) {
        fail(CHECK_FAILED + 8);
    }
    while (atomic_load((atomic_int *)arg) == 0) {
        (void)sched_yield();
    }
    _exit(0);
    return (NULL);
}

/* Checks that another thread can cancel the main thread of a process, in a child. */
static void test_main_thread(void)
{
    static atomic_int canceled;
    int status = 0;
    pid_t child = fork();

    if (child == 0) {
        pthread_t thread;
        (void)alarm(TEST_TIMEOUT_SECONDS);
        main_thread = pthread_self();
        pthread_cleanup_push(main_canceled, &canceled);
        if (pthread_create(&thread, NULL, cancel_main, &canceled) != 0) {
            fail(CHECK_FAILED + 9);
        }
        for (;;) {
            pthread_testcancel();
            (void)sched_yield();
        }
        pthread_cleanup_pop(0);
    }
    assert(child > 0);
    assert(waitpid(child, &status, 0) == child);
    assert(WIFEXITED(status) && (WEXITSTATUS(status) == 0));
}

int main(void)
{
    struct mq_attr attributes = {0, 1, MESSAGE_SIZE, 0};
    char message = 0;

    (void)alarm(TEST_TIMEOUT_SECONDS);
    assert(sem_init(&sem, 0, 0) == 0);
    assert(sem_init(&never, 0, 0) == 0);
    assert(pthread_key_create(&key, record) == 0);
    assert(pipe(pipe_fds) == 0);
    empty_queue = mq_open("/cancel-empty", O_CREAT | O_EXCL | O_RDWR, 0600, &attributes);
    full_queue = mq_open("/cancel-full", O_CREAT | O_EXCL | O_RDWR, 0600, &attributes);
    assert((empty_queue != (mqd_t)-1) && (full_queue != (mqd_t)-1));
    assert(mq_send(full_queue, &message, 1, 0) == 0);

    test_reserved_signal();
    test_signaled_waits();
    for (int point = 0; point < POINT_COUNT; point++) {
        test_point((enum point)point, 1);
        if (point < POINT_WAIT_COUNT) {
            test_point((enum point)point, 0);
        }
    }
    test_asynchronous();
    test_cleanup_thread();
    test_cond_handoff();
    test_sem_handoff();
    test_timeout(0);
    test_timeout(1);
    for (int mode = 0; mode < 3; mode++) {
        test_disabled(mode);
    }
    test_errors();
    test_stdio();
    test_assert();
    test_once();
    test_timer_function();
    test_fork();
    test_main_thread();

    assert((mq_close(empty_queue) == 0) && (mq_close(full_queue) == 0));
    assert((mq_unlink("/cancel-empty") == 0) && (mq_unlink("/cancel-full") == 0));
    (void)alarm(0);
    return (0);
}
