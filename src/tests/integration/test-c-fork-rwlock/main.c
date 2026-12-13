/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

/*
 * Regression tests: a child of fork() can re-initialize and use the read-write locks that it
 * inherits.
 *
 * The threads library keeps the state of each read-write lock in a registry, keyed by the address
 * of the read-write lock. The registry lives in ordinary process memory, so a child of fork()
 * inherits a copy of it, with the state of the read-write locks that other threads of the parent
 * held, while the kernel drops the synchronization objects of the child and recreates them on first
 * use. The registry is thus only a cache, which never decides whether a read-write lock is valid:
 *
 *   1. An operation on a read-write lock that the registry does not know registers the read-write
 *      lock with the default attributes, instead of failing with EINVAL. Releasing a read-write
 *      lock that no thread holds still fails, but leaves the read-write lock usable.
 *   2. Destroying a read-write lock that the registry does not know succeeds.
 *   3. Initializing a read-write lock again succeeds, instead of failing with EINVAL, while an
 *      initialization that fails leaves the read-write lock as it was.
 *   4. A child re-initializes a read-write lock that it inherited, and uses it.
 *   5. A child re-initializes a read-write lock that another thread of its parent held in write
 *      mode when the process forked, and uses it: re-initialization resets the read-write lock.
 *   6. A child keeps the read lock that the thread that forked held, releases it, and takes the
 *      read-write lock in write mode.
 *
 * Children are polled with waitpid(WNOHANG) until a deadline and killed if they hang, and alarm()
 * bounds the whole run, so that a regression fails instead of hanging. The cases run in turn, and
 * the program exits with the status of the first failure, whose tens tell the case and whose units
 * tell the kind of failure.
 */

#include <errno.h>
#include <pthread.h>
#include <sched.h>
#include <signal.h>
#include <stdarg.h>
#include <stdatomic.h>
#include <stdio.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define NANOSECONDS_PER_SECOND 1000000000LL
#define NANOSECONDS_PER_MILLISECOND 1000000LL

/* How long a child may take to exit. */
#define DEADLINE_NS (30LL * NANOSECONDS_PER_SECOND)

/* How long the whole run may take. */
#define WATCHDOG_SECONDS 120

/* Kinds of failure, which ten times the number of the case is added to. */
#define FAILURE_CALL 1  /* A call of the parent returned an unexpected value. */
#define FAILURE_FORK 2  /* fork() failed. */
#define FAILURE_HUNG 3  /* A child missed its deadline. */
#define FAILURE_CHILD 4 /* A child failed. */

/* Exit status of the run when the watchdog expires. */
#define STATUS_WATCHDOG 99

/* Exit statuses of a child that fails. */
#define CHILD_INIT_FAILED 1    /* pthread_rwlock_init() failed. */
#define CHILD_UNLOCK_FAILED 2  /* Releasing the inherited read lock failed. */
#define CHILD_USE_FAILED 3     /* Taking or releasing the read-write lock failed. */
#define CHILD_DESTROY_FAILED 4 /* pthread_rwlock_destroy() failed. */

/* Makes the calling case fail if a call does not return the expected value. */
#define EXPECT(call, expected)                                                                     \
    do {                                                                                           \
        int result_ = (call);                                                                      \
        if (result_ != (expected)) {                                                               \
            report("line %d: %s returned %d, expected %d\n", __LINE__, #call, result_,            \
                   (expected));                                                                    \
            return (FAILURE_CALL);                                                                 \
        }                                                                                          \
    } while (0)

/*
 * Read-write locks of the cases, which a child inherits at the same addresses. Zero is not the
 * static initializer, so the registry does not know a read-write lock that holds it.
 */
static pthread_rwlock_t read_first_rwlock = 0;
static pthread_rwlock_t write_first_rwlock = 0;
static pthread_rwlock_t unlock_first_rwlock = 0;
static pthread_rwlock_t unknown_rwlock = 0;
static pthread_rwlock_t reinitialized_rwlock = 0;
static pthread_rwlock_t inherited_rwlock = 0;
static pthread_rwlock_t held_rwlock = 0;
static pthread_rwlock_t read_locked_rwlock = 0;

/* Whether the holder thread of case 5 holds its read-write lock, and whether it failed. */
static atomic_int holder_holds;
static atomic_int holder_failed;

/* Asks the holder thread of case 5 to release its read-write lock. */
static atomic_int release_holder;

/* Prints a formatted message on the standard output, without buffering it. */
static void report(const char *format, ...)
{
    char buffer[256];
    va_list arguments;
    va_start(arguments, format);
    int length = vsnprintf(buffer, sizeof(buffer), format, arguments);
    va_end(arguments);
    if (length > 0) {
        size_t size = ((size_t)length < sizeof(buffer)) ? (size_t)length : (sizeof(buffer) - 1);
        (void)write(STDOUT_FILENO, buffer, size);
    }
}

/* Returns the time of the monotonic clock, in nanoseconds, or zero if it cannot be read. */
static long long now_ns(void)
{
    struct timespec now;
    if (clock_gettime(CLOCK_MONOTONIC, &now) != 0) {
        return (0);
    }
    return (((long long)now.tv_sec * NANOSECONDS_PER_SECOND) + now.tv_nsec);
}

/* Sleeps for a millisecond, so that polling leaves the processor to the other processes. */
static void pause_briefly(void)
{
    struct timespec delay = {.tv_sec = 0, .tv_nsec = NANOSECONDS_PER_MILLISECOND};
    (void)nanosleep(&delay, NULL);
}

/* Ends the run once the watchdog expires. */
static void expire(int signum)
{
    (void)signum;
    _exit(STATUS_WATCHDOG);
}

/* Waits until a child exits, until a deadline after which the child is deemed hung and killed. */
static int reap(pid_t pid)
{
    long long deadline = now_ns() + DEADLINE_NS;
    for (;;) {
        int status = 0;
        pid_t reaped = waitpid(pid, &status, WNOHANG);
        if (reaped == pid) {
            if (WIFEXITED(status) && (WEXITSTATUS(status) == 0)) {
                return (0);
            }
            report("child %d failed (exit status=%d, wait status=%d)\n", (int)pid,
                   WIFEXITED(status) ? WEXITSTATUS(status) : -1, status);
            return (FAILURE_CHILD);
        }
        if ((reaped < 0) && (errno != EINTR)) {
            report("waitpid() failed (pid=%d, errno=%d)\n", (int)pid, errno);
            return (FAILURE_CHILD);
        }
        if (now_ns() >= deadline) {
            report("child %d hung, killing it\n", (int)pid);
            (void)kill(pid, SIGKILL);
            while ((waitpid(pid, &status, 0) < 0) && (errno == EINTR)) {
            }
            return (FAILURE_HUNG);
        }
        pause_briefly();
    }
}

/* Forks a child that runs a routine and exits with its result, and waits for the child. */
static int fork_and_reap(int (*routine)(void))
{
    pid_t pid = fork();
    if (pid == 0) {
        _exit(routine());
    }
    if (pid < 0) {
        report("fork() failed (errno=%d)\n", errno);
        return (FAILURE_FORK);
    }
    return (reap(pid));
}

/* Takes and releases a read-write lock in both modes, and destroys it. Runs in a child. */
static int use_and_destroy(pthread_rwlock_t *rwlock)
{
    if ((pthread_rwlock_wrlock(rwlock) != 0) || (pthread_rwlock_unlock(rwlock) != 0) ||
        (pthread_rwlock_rdlock(rwlock) != 0) || (pthread_rwlock_unlock(rwlock) != 0)) {
        return (CHILD_USE_FAILED);
    }
    if (pthread_rwlock_destroy(rwlock) != 0) {
        return (CHILD_DESTROY_FAILED);
    }
    return (0);
}

/* Case 1: operations on read-write locks that the registry does not know register them. */
static int test_lazy_registration(void)
{
    EXPECT(pthread_rwlock_rdlock(&read_first_rwlock), 0);
    EXPECT(pthread_rwlock_unlock(&read_first_rwlock), 0);
    EXPECT(pthread_rwlock_wrlock(&read_first_rwlock), 0);
    EXPECT(pthread_rwlock_unlock(&read_first_rwlock), 0);
    EXPECT(pthread_rwlock_destroy(&read_first_rwlock), 0);

    EXPECT(pthread_rwlock_wrlock(&write_first_rwlock), 0);
    EXPECT(pthread_rwlock_unlock(&write_first_rwlock), 0);
    EXPECT(pthread_rwlock_rdlock(&write_first_rwlock), 0);
    EXPECT(pthread_rwlock_unlock(&write_first_rwlock), 0);
    EXPECT(pthread_rwlock_destroy(&write_first_rwlock), 0);

    /* Releasing a read-write lock that no thread holds fails, and leaves it usable. */
    EXPECT(pthread_rwlock_unlock(&unlock_first_rwlock), EINVAL);
    EXPECT(pthread_rwlock_wrlock(&unlock_first_rwlock), 0);
    EXPECT(pthread_rwlock_unlock(&unlock_first_rwlock), 0);
    EXPECT(pthread_rwlock_destroy(&unlock_first_rwlock), 0);
    return (0);
}

/* Case 2: destroying a read-write lock that the registry does not know succeeds. */
static int test_destroy_unknown(void)
{
    EXPECT(pthread_rwlock_destroy(&unknown_rwlock), 0);

    /* The read-write lock can still be initialized and used. */
    EXPECT(pthread_rwlock_init(&unknown_rwlock, NULL), 0);
    EXPECT(pthread_rwlock_wrlock(&unknown_rwlock), 0);
    EXPECT(pthread_rwlock_unlock(&unknown_rwlock), 0);
    EXPECT(pthread_rwlock_destroy(&unknown_rwlock), 0);
    return (0);
}

/* Case 3: initializing a read-write lock again succeeds, unless the attributes are invalid. */
static int test_reinit(void)
{
    pthread_rwlockattr_t attr = {0};
    EXPECT(pthread_rwlockattr_init(&attr), 0);
    EXPECT(pthread_rwlock_init(&reinitialized_rwlock, NULL), 0);
    EXPECT(pthread_rwlock_init(&reinitialized_rwlock, &attr), 0);
    EXPECT(pthread_rwlockattr_destroy(&attr), 0);

    EXPECT(pthread_rwlock_rdlock(&reinitialized_rwlock), 0);
    EXPECT(pthread_rwlock_unlock(&reinitialized_rwlock), 0);

    /* A failed initialization leaves the read-write lock as it was: still locked. */
    EXPECT(pthread_rwlock_wrlock(&reinitialized_rwlock), 0);
    EXPECT(pthread_rwlock_init(&reinitialized_rwlock, &attr), EINVAL);
    EXPECT(pthread_rwlock_destroy(&reinitialized_rwlock), EBUSY);
    EXPECT(pthread_rwlock_unlock(&reinitialized_rwlock), 0);
    EXPECT(pthread_rwlock_destroy(&reinitialized_rwlock), 0);
    return (0);
}

/* Body of the child of case 4, which re-initializes the read-write lock that it inherited. */
static int reinit_inherited(void)
{
    if (pthread_rwlock_init(&inherited_rwlock, NULL) != 0) {
        return (CHILD_INIT_FAILED);
    }
    return (use_and_destroy(&inherited_rwlock));
}

/* Case 4: a child re-initializes a read-write lock that it inherited, and uses it. */
static int test_reinit_inherited(void)
{
    EXPECT(pthread_rwlock_init(&inherited_rwlock, NULL), 0);
    EXPECT(pthread_rwlock_wrlock(&inherited_rwlock), 0);
    EXPECT(pthread_rwlock_unlock(&inherited_rwlock), 0);

    int failure = fork_and_reap(reinit_inherited);
    if (failure != 0) {
        return (failure);
    }

    /* The child changed only its own copy of the read-write lock. */
    EXPECT(pthread_rwlock_rdlock(&inherited_rwlock), 0);
    EXPECT(pthread_rwlock_unlock(&inherited_rwlock), 0);
    EXPECT(pthread_rwlock_destroy(&inherited_rwlock), 0);
    return (0);
}

/* Takes the read-write lock of case 5 in write mode, and holds it until asked to release it. */
static void *hold_write_lock(void *argument)
{
    (void)argument;
    if (pthread_rwlock_wrlock(&held_rwlock) != 0) {
        atomic_store(&holder_failed, 1);
        return (NULL);
    }
    atomic_store(&holder_holds, 1);
    while (!atomic_load(&release_holder)) {
        sched_yield();
    }
    if (pthread_rwlock_unlock(&held_rwlock) != 0) {
        atomic_store(&holder_failed, 1);
    }
    return (NULL);
}

/* Body of the child of case 5, in which no thread holds the read-write lock that it inherited. */
static int reinit_held(void)
{
    /* The thread that held the read-write lock does not exist in the child. */
    if (pthread_rwlock_init(&held_rwlock, NULL) != 0) {
        return (CHILD_INIT_FAILED);
    }
    return (use_and_destroy(&held_rwlock));
}

/* Case 5: a child re-initializes a read-write lock that another thread of its parent held. */
static int test_reinit_held(void)
{
    EXPECT(pthread_rwlock_init(&held_rwlock, NULL), 0);
    atomic_store(&holder_holds, 0);
    atomic_store(&holder_failed, 0);
    atomic_store(&release_holder, 0);
    pthread_t holder;
    EXPECT(pthread_create(&holder, NULL, hold_write_lock, NULL), 0);
    while (!atomic_load(&holder_holds) && !atomic_load(&holder_failed)) {
        sched_yield();
    }

    int failure = atomic_load(&holder_failed) ? FAILURE_CALL : fork_and_reap(reinit_held);
    atomic_store(&release_holder, 1);
    EXPECT(pthread_join(holder, NULL), 0);
    if (atomic_load(&holder_failed)) {
        report("the holder thread failed\n");
        return (FAILURE_CALL);
    }
    if (failure != 0) {
        return (failure);
    }
    EXPECT(pthread_rwlock_destroy(&held_rwlock), 0);
    return (0);
}

/* Body of the child of case 6, whose thread holds the read lock of the thread that forked. */
static int keep_read_lock(void)
{
    if (pthread_rwlock_unlock(&read_locked_rwlock) != 0) {
        return (CHILD_UNLOCK_FAILED);
    }
    return (use_and_destroy(&read_locked_rwlock));
}

/* Case 6: a child keeps the read lock that the thread that forked held. */
static int test_keep_read_lock(void)
{
    EXPECT(pthread_rwlock_init(&read_locked_rwlock, NULL), 0);
    EXPECT(pthread_rwlock_rdlock(&read_locked_rwlock), 0);

    int failure = fork_and_reap(keep_read_lock);
    EXPECT(pthread_rwlock_unlock(&read_locked_rwlock), 0);
    if (failure != 0) {
        return (failure);
    }
    EXPECT(pthread_rwlock_destroy(&read_locked_rwlock), 0);
    return (0);
}

/* Runs a case, reports its outcome, and returns the exit status of the run so far. */
static int run_case(int number, const char *name, int (*test)(void), int status)
{
    report("case %d (%s): started\n", number, name);
    int failure = test();
    if (failure != 0) {
        int case_status = (10 * number) + failure;
        report("case %d (%s): FAILED (status=%d)\n", number, name, case_status);
        return ((status != 0) ? status : case_status);
    }
    report("case %d (%s): passed\n", number, name);
    return (status);
}

int main(void)
{
    struct sigaction watchdog = {0};
    watchdog.sa_handler = expire;
    if ((sigemptyset(&watchdog.sa_mask) != 0) || (sigaction(SIGALRM, &watchdog, NULL) != 0)) {
        report("cannot install the watchdog (errno=%d)\n", errno);
        return (FAILURE_CALL);
    }
    (void)alarm(WATCHDOG_SECONDS);

    int status = 0;
    status = run_case(1, "lazy registration", test_lazy_registration, status);
    status = run_case(2, "destroy unknown", test_destroy_unknown, status);
    status = run_case(3, "re-initialization", test_reinit, status);
    status = run_case(4, "re-initialization in a child", test_reinit_inherited, status);
    status = run_case(5, "re-initialization of a held lock", test_reinit_held, status);
    status = run_case(6, "read lock across fork", test_keep_read_lock, status);

    (void)alarm(0);
    if (status != 0) {
        report("FAILED (status=%d)\n", status);
        return (status);
    }
    report("ok\n");
    return (0);
}
