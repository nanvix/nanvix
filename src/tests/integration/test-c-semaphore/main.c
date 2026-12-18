/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

/*
 * Tests POSIX semaphores: named semaphores (sem_open(), sem_close(), and sem_unlink()), which the
 * VFS daemon keeps, within a process and across fork(), and sem_trywait(), sem_timedwait(), and
 * sem_getvalue() on named and unnamed semaphores. A sem_timedwait() on a named semaphore must also
 * time out at its deadline while a periodic signal caught with SA_RESTART keeps restarting it.
 */

//==================================================================================================
// Imports
//==================================================================================================

#include <assert.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <pthread.h>
#include <semaphore.h>
#include <signal.h>
#include <stdio.h>
#include <string.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

//==================================================================================================
// Constants
//==================================================================================================

/* Timeout of the waits that must time out, in milliseconds. */
#define TIMEOUT_MS 200

/* Time that a process sleeps to let another one block, in milliseconds. */
#define SETTLE_MS 100

/* Timeout of the waits that a periodic signal keeps restarting, in milliseconds. */
#define RESTART_TIMEOUT_MS 500

/* Time after which the periodic signal stops, so that a wait that each restart extends ends too,
 * long past its deadline, in milliseconds. */
#define RESTART_STOP_MS 4000

/* Time by which a wait that a periodic signal keeps restarting may end past its deadline, in
 * milliseconds. */
#define RESTART_SLACK_MS 1000

//==================================================================================================
// Helpers
//==================================================================================================

/* Number of SIGALRM signals caught. */
static volatile sig_atomic_t alarms = 0;

/* Timer that keeps restarting a wait. */
static timer_t restarter;

/* Time of CLOCK_MONOTONIC at which `restarter` stops. */
static struct timespec restarter_stop;

/* Counts a SIGALRM signal. */
static void on_alarm(int signum)
{
    (void)signum;
    alarms++;
}

/* Returns whether the time `now` reached the time `when` of the same clock. */
static int reached(struct timespec now, struct timespec when)
{
    return ((now.tv_sec > when.tv_sec) ||
            ((now.tv_sec == when.tv_sec) && (now.tv_nsec >= when.tv_nsec)));
}

/* Counts a SIGALRM signal of `restarter`, and stops `restarter` once `restarter_stop` passed. */
static void on_restart(int signum)
{
    (void)signum;
    int saved_errno = errno;
    alarms++;
    struct timespec now;
    if ((clock_gettime(CLOCK_MONOTONIC, &now) == 0) && reached(now, restarter_stop)) {
        struct itimerspec disarm;
        memset(&disarm, 0, sizeof(disarm));
        (void)timer_settime(restarter, 0, &disarm, NULL);
    }
    errno = saved_errno;
}

/* Returns the time of `clock` `ms` milliseconds from now. */
static struct timespec time_after(clockid_t clock, long ms)
{
    struct timespec ts;
    assert(clock_gettime(clock, &ts) == 0);
    ts.tv_sec += ms / 1000;
    ts.tv_nsec += (ms % 1000) * 1000000L;
    if (ts.tv_nsec >= 1000000000L) {
        ts.tv_sec += 1;
        ts.tv_nsec -= 1000000000L;
    }
    return (ts);
}

/* Returns the time from `start` to `end`, in milliseconds. */
static long ms_between(struct timespec start, struct timespec end)
{
    return (((end.tv_sec - start.tv_sec) * 1000L) + ((end.tv_nsec - start.tv_nsec) / 1000000L));
}

/* Sleeps for `ms` milliseconds. */
static void sleep_ms(long ms)
{
    struct timespec ts = time_after(CLOCK_MONOTONIC, ms);
    int error = 0;
    while ((error = clock_nanosleep(CLOCK_MONOTONIC, TIMER_ABSTIME, &ts, NULL)) != 0) {
        assert(error == EINTR);
    }
}

/* Creates the named semaphore `name` with the value `value`. */
static sem_t *create(const char *name, unsigned value)
{
    sem_t *sem = sem_open(name, O_CREAT | O_EXCL, 0600, value);
    assert(sem != SEM_FAILED);
    return (sem);
}

/* Asserts that the value of `sem` is `expected`. */
static void assert_value(sem_t *sem, int expected)
{
    int value = -1;
    assert(sem_getvalue(sem, &value) == 0);
    assert(value == expected);
}

/* Waits for the child `pid` and asserts that it exited with status 0. */
static void join_child(pid_t pid)
{
    int status = 0;
    assert(waitpid(pid, &status, 0) == pid);
    assert(WIFEXITED(status) && WEXITSTATUS(status) == 0);
}

/* Posts the semaphore `arg` once the thread that created this one had time to block on it. */
static void *post_later(void *arg)
{
    sleep_ms(SETTLE_MS);
    assert(sem_post((sem_t *)arg) == 0);
    return (NULL);
}

/* Closes the named semaphore `sem`, and unlinks `name`. */
static void destroy(sem_t *sem, const char *name)
{
    assert(sem_close(sem) == 0);
    assert(sem_unlink(name) == 0);
}

//==================================================================================================
// Tests
//==================================================================================================

/* Tests the life cycle of a named semaphore within one process. */
static void test_open_close_unlink(void)
{
    fprintf(stderr, "testing sem_open()/sem_close()/sem_unlink() ... ");

    sem_t *sem = create("/sem-basic", 2);
    assert(sem_trywait(sem) == 0);
    assert(sem_wait(sem) == 0);
    errno = 0;
    assert(sem_trywait(sem) == -1 && errno == EAGAIN);
    assert(sem_post(sem) == 0);

    // Opening a semaphore that the process has open returns the same address, with or without the
    // leading slash, and ignores the value of O_CREAT. Each open must be closed.
    assert(sem_open("/sem-basic", 0) == sem);
    assert(sem_open("sem-basic", O_CREAT, 0600, 7) == sem);
    assert_value(sem, 1);
    assert(sem_close(sem) == 0);
    assert(sem_close(sem) == 0);
    assert(sem_post(sem) == 0);
    assert(sem_close(sem) == 0);

    // The semaphore persists until it is unlinked, and the processes that have it open keep using
    // it afterwards.
    sem = sem_open("/sem-basic", 0);
    assert(sem != SEM_FAILED);
    assert_value(sem, 2);
    assert(sem_unlink("/sem-basic") == 0);
    errno = 0;
    assert(sem_unlink("/sem-basic") == -1 && errno == ENOENT);
    errno = 0;
    assert(sem_open("/sem-basic", 0) == SEM_FAILED && errno == ENOENT);
    sem_t *other = create("/sem-basic", 5);
    assert(other != sem);
    assert_value(other, 5);
    assert(sem_wait(sem) == 0);
    assert_value(sem, 1);
    assert(sem_close(sem) == 0);
    destroy(other, "/sem-basic");

    fprintf(stderr, "passed\n");
}

/* Tests that named semaphore operations reject invalid arguments. */
static void test_invalid_arguments(void)
{
    fprintf(stderr, "testing named semaphore errors ... ");

    sem_t *sem = create("/sem-errors", 0);
    errno = 0;
    assert(sem_open("/sem-errors", O_CREAT | O_EXCL, 0600, 0) == SEM_FAILED && errno == EEXIST);
    destroy(sem, "/sem-errors");

    const char *invalid[] = {"/", "", "/a/b", "/.", "/.."};
    for (size_t i = 0; i < sizeof(invalid) / sizeof(invalid[0]); i++) {
        errno = 0;
        assert(sem_open(invalid[i], O_CREAT, 0600, 0) == SEM_FAILED && errno == EINVAL);
        errno = 0;
        assert(sem_unlink(invalid[i]) == -1 && errno == EINVAL);
    }

    // The name may hold NAME_MAX bytes besides its leading slash.
    char name[NAME_MAX + 3];
    name[0] = '/';
    memset(&name[1], 'n', NAME_MAX + 1);
    name[NAME_MAX + 2] = '\0';
    errno = 0;
    assert(sem_open(name, O_CREAT, 0600, 0) == SEM_FAILED && errno == ENAMETOOLONG);
    name[NAME_MAX + 1] = '\0';
    destroy(create(name, 0), name);

    errno = 0;
    assert(sem_open("/sem-errors", O_CREAT, 0600, SEM_VALUE_MAX + 1U) == SEM_FAILED &&
           errno == EINVAL);
    sem = create("/sem-errors", SEM_VALUE_MAX);
    errno = 0;
    assert(sem_post(sem) == -1 && errno == EOVERFLOW);
    destroy(sem, "/sem-errors");

    sem_t unnamed;
    assert(sem_init(&unnamed, 0, 0) == 0);
    errno = 0;
    assert(sem_close(&unnamed) == -1 && errno == EINVAL);
    assert(sem_destroy(&unnamed) == 0);

    fprintf(stderr, "passed\n");
}

/* Tests that a child inherits the named semaphores of its parent, and that each process ends a
 * blocking sem_wait() of the other. */
static void test_fork(void)
{
    fprintf(stderr, "testing named semaphores across fork() ... ");

    sem_t *request = create("/sem-request", 0);
    sem_t *reply = create("/sem-reply", 0);
    pid_t pid = fork();
    assert(pid >= 0);
    if (pid == 0) {
        // The child has the semaphores of its parent open, at the same addresses.
        if ((sem_open("/sem-request", 0) != request) || (sem_close(request) != 0) ||
            (sem_wait(request) != 0)) {
            _exit(1);
        }
        sleep_ms(SETTLE_MS);
        _exit((sem_post(reply) == 0) ? 0 : 2);
    }

    sleep_ms(SETTLE_MS);
    assert(sem_post(request) == 0);
    assert(sem_wait(reply) == 0);
    join_child(pid);
    assert_value(request, 0);
    destroy(request, "/sem-request");
    destroy(reply, "/sem-reply");

    fprintf(stderr, "passed\n");
}

/* Tests that a caught signal interrupts sem_wait() without consuming a later post. */
static void test_eintr(void)
{
    fprintf(stderr, "testing sem_wait() interrupted by a signal ... ");

    struct sigaction action, previous;
    memset(&action, 0, sizeof(action));
    action.sa_handler = on_alarm;
    assert(sigemptyset(&action.sa_mask) == 0);
    assert(sigaction(SIGALRM, &action, &previous) == 0);

    sem_t *sem = create("/sem-eintr", 0);
    alarms = 0;
    alarm(1);
    errno = 0;
    assert(sem_wait(sem) == -1 && errno == EINTR);
    assert(alarms == 1);
    assert(sem_post(sem) == 0);
    assert_value(sem, 1);

    assert(sigaction(SIGALRM, &previous, NULL) == 0);
    destroy(sem, "/sem-eintr");

    fprintf(stderr, "passed\n");
}

/* Tests sem_timedwait(), sem_trywait(), and sem_getvalue() on named and unnamed semaphores. */
static void test_timedwait(void)
{
    fprintf(stderr, "testing sem_timedwait() ... ");

    sem_t unnamed;
    assert(sem_init(&unnamed, 0, 0) == 0);
    sem_t *named = create("/sem-timed", 0);
    sem_t *both[] = {named, &unnamed};
    for (size_t i = 0; i < sizeof(both) / sizeof(both[0]); i++) {
        struct timespec start = time_after(CLOCK_MONOTONIC, 0);
        struct timespec deadline = time_after(CLOCK_REALTIME, TIMEOUT_MS);
        errno = 0;
        assert(sem_timedwait(both[i], &deadline) == -1 && errno == ETIMEDOUT);
        struct timespec end = time_after(CLOCK_MONOTONIC, 0);
        long elapsed = (end.tv_sec - start.tv_sec) * 1000L;
        elapsed += (end.tv_nsec - start.tv_nsec) / 1000000L;
        assert(elapsed >= TIMEOUT_MS / 2);

        // A deadline that passed does not prevent taking an available semaphore.
        errno = 0;
        assert(sem_timedwait(both[i], &deadline) == -1 && errno == ETIMEDOUT);
        assert(sem_post(both[i]) == 0);
        assert_value(both[i], 1);
        assert(sem_timedwait(both[i], &deadline) == 0);
        errno = 0;
        assert(sem_trywait(both[i]) == -1 && errno == EAGAIN);
        struct timespec invalid = {0, 1000000000L};
        errno = 0;
        assert(sem_timedwait(both[i], &invalid) == -1 && errno == EINVAL);
        struct timespec before_epoch = {-1, 900000000L};
        errno = 0;
        assert(sem_timedwait(both[i], &before_epoch) == -1 && errno == ETIMEDOUT);

        // A deadline past the 32-bit seconds of the kernel waits for a post.
        struct timespec far = {(time_t)1 << 32, 0};
        pthread_t thread;
        assert(pthread_create(&thread, NULL, post_later, both[i]) == 0);
        assert(sem_timedwait(both[i], &far) == 0);
        assert(pthread_join(thread, NULL) == 0);
        assert_value(both[i], 0);
    }

    // A post from another process ends a timed wait before its deadline.
    pid_t pid = fork();
    assert(pid >= 0);
    if (pid == 0) {
        sleep_ms(SETTLE_MS);
        _exit((sem_post(named) == 0) ? 0 : 1);
    }
    struct timespec deadline = time_after(CLOCK_REALTIME, 10 * 1000);
    assert(sem_timedwait(named, &deadline) == 0);
    join_child(pid);
    assert(sem_destroy(&unnamed) == 0);
    destroy(named, "/sem-timed");

    fprintf(stderr, "passed\n");
}

/* Waits for the named semaphore `sem`, which nothing posts, until RESTART_TIMEOUT_MS from now,
 * while `restarter` interrupts the wait every `period_ns` nanoseconds with a signal caught with
 * SA_RESTART, and checks that the wait fails at its deadline. */
static void timedwait_restarted(sem_t *sem, long period_ns)
{
    struct itimerspec period;
    memset(&period, 0, sizeof(period));
    period.it_value.tv_nsec = period_ns;
    period.it_interval = period.it_value;
    struct itimerspec disarm;
    memset(&disarm, 0, sizeof(disarm));

    alarms = 0;
    struct timespec start = time_after(CLOCK_MONOTONIC, 0);
    restarter_stop = time_after(CLOCK_MONOTONIC, RESTART_STOP_MS);
    struct timespec deadline = time_after(CLOCK_REALTIME, RESTART_TIMEOUT_MS);
    assert(timer_settime(restarter, 0, &period, NULL) == 0);
    errno = 0;
    int result = sem_timedwait(sem, &deadline);
    int error = errno;
    struct timespec end = time_after(CLOCK_MONOTONIC, 0);
    struct timespec now = time_after(CLOCK_REALTIME, 0);
    assert(timer_settime(restarter, 0, &disarm, NULL) == 0);
    int caught = alarms;
    long waited = ms_between(start, end);
    fprintf(stderr, "(%ld ms, %d signals) ", waited, caught);

    // The wait fails once its deadline passed, and not once the signal stops. The signal
    // interrupted it more than once, so that a restarted wait was restarted again.
    assert(result == -1 && error == ETIMEDOUT);
    assert(reached(now, deadline));
    assert(waited <= RESTART_TIMEOUT_MS + RESTART_SLACK_MS);
    assert(caught >= 2);
}

/* Tests that sem_timedwait() on a named semaphore times out at its deadline while a periodic
 * signal caught with SA_RESTART keeps interrupting it: each restart keeps the deadline, also when a
 * signal is due whenever the kernel checks the deadline, as one every millisecond is. */
static void test_timedwait_restart(void)
{
    fprintf(stderr, "testing sem_timedwait() restarted by a periodic signal ... ");

    struct sigaction action, previous;
    memset(&action, 0, sizeof(action));
    action.sa_handler = on_restart;
    action.sa_flags = SA_RESTART;
    assert(sigemptyset(&action.sa_mask) == 0);
    assert(sigaction(SIGALRM, &action, &previous) == 0);
    struct sigevent event;
    memset(&event, 0, sizeof(event));
    event.sigev_notify = SIGEV_SIGNAL;
    event.sigev_signo = SIGALRM;
    assert(timer_create(CLOCK_MONOTONIC, &event, &restarter) == 0);

    sem_t *sem = create("/sem-restart", 0);
    timedwait_restarted(sem, 100 * 1000000L);
    timedwait_restarted(sem, 1000000L);
    assert(timer_delete(restarter) == 0);
    assert(sigaction(SIGALRM, &previous, NULL) == 0);
    destroy(sem, "/sem-restart");

    fprintf(stderr, "passed\n");
}

/* Tests that process exit closes the named semaphores of the process and drops its waits. */
static void test_exit_cleanup(void)
{
    fprintf(stderr, "testing named semaphores at process exit ... ");

    // A post must not go to a thread of a killed process.
    sem_t *sem = create("/sem-exit", 0);
    pid_t pid = fork();
    assert(pid >= 0);
    if (pid == 0) {
        (void)sem_wait(sem);
        _exit(1);
    }
    sleep_ms(SETTLE_MS);
    assert(kill(pid, SIGKILL) == 0);
    assert(waitpid(pid, NULL, 0) == pid);
    assert(sem_post(sem) == 0);
    assert_value(sem, 1);

    // Each child creates semaphores until the namespace is full, unlinks them, and exits with them
    // open: unless exit destroys them, the second child finds no space left.
    int created = -1;
    for (int round = 0; round < 2; round++) {
        int fds[2];
        assert(pipe(fds) == 0);
        pid = fork();
        assert(pid >= 0);
        if (pid == 0) {
            int count = 0;
            char name[32];
            for (;; count++) {
                snprintf(name, sizeof(name), "/sem-fill-%d", count);
                if ((sem_open(name, O_CREAT | O_EXCL, 0600, 0) == SEM_FAILED) ||
                    (sem_unlink(name) != 0)) {
                    break;
                }
            }
            int status = (errno == ENOSPC) ? count : -errno;
            _exit((write(fds[1], &status, sizeof(status)) == (ssize_t)sizeof(status)) ? 0 : 1);
        }
        int status = 0;
        assert(read(fds[0], &status, sizeof(status)) == (ssize_t)sizeof(status));
        assert((close(fds[0]) == 0) && (close(fds[1]) == 0));
        join_child(pid);
        assert((status > 0) && ((created == -1) || (status == created)));
        created = status;
    }
    destroy(sem, "/sem-exit");

    fprintf(stderr, "passed\n");
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

/**
 * @brief Tests POSIX semaphores.
 *
 * @param argc Number of command-line arguments (unused).
 * @param argv List of command-line arguments (unused).
 *
 * @returns Always returns zero. If a test fails, the program will abort.
 */
int main(int argc, const char *argv[])
{
    (void)argc;
    (void)argv;

    test_open_close_unlink();
    test_invalid_arguments();
    test_fork();
    test_eintr();
    test_timedwait();
    test_timedwait_restart();
    test_exit_cleanup();

    return (0);
}
