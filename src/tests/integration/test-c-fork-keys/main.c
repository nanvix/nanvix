/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

/*
 * Regression tests: the thread of a child of fork() keeps the thread-specific data and the
 * cancellation cleanup handlers of the thread that forked, and only those.
 *
 * The child of fork() has a single thread, a copy of the thread that called fork(), which keeps the
 * thread-specific values of that thread. The values and the cleanup handlers of the other threads
 * of the parent belong to threads that do not exist in the child:
 *
 *   1. The main thread sets a key and forks. The child reads the value of the main thread, and so
 *      does a grandchild that the child forks, while a thread that the child creates reads NULL.
 *      The child can still set the key.
 *   2. Another thread sets the key and forks, while the main thread holds another value. The child
 *      reads the value of the thread that forked, while a thread that the child creates reads NULL.
 *   3. Another thread pushes a cleanup handler and forks, while the main thread has a cleanup
 *      handler pending. The child runs the handler of the thread that forked when it pops it, and
 *      then has no handler left to pop.
 *
 * Children are polled with waitpid(WNOHANG) until a deadline and killed if they hang, and alarm()
 * bounds the whole run, so that a regression fails instead of hanging. The cases run in turn, and
 * the program exits with the status of the first failure, whose tens tell the case and whose units
 * tell the kind of failure.
 */

#include <errno.h>
#include <pthread.h>
#include <signal.h>
#include <stdarg.h>
#include <stdint.h>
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
#define CHILD_LOST_VALUE 1        /* The thread of the child lost the value of its parent thread. */
#define CHILD_THREAD_FAILED 2     /* Creating or joining a thread failed. */
#define CHILD_LEAKED_VALUE 3      /* A thread that the child created read a value. */
#define CHILD_SET_FAILED 4        /* Setting the key failed. */
#define CHILD_GRANDCHILD_FAILED 5 /* The grandchild failed. */
#define CHILD_HANDLER_LOST 6      /* Popping did not run the handler of the thread that forked. */
#define CHILD_HANDLER_LEAKED 7    /* Popping ran the handler of another thread. */

/* Values that the threads set for the key. */
#define MAIN_VALUE ((void *)(uintptr_t)0x1111)
#define OTHER_VALUE ((void *)(uintptr_t)0x2222)
#define CHILD_VALUE ((void *)(uintptr_t)0x3333)

/* Cleanup handlers of case 3, which index the counts of their runs. */
#define MAIN_HANDLER 0
#define OTHER_HANDLER 1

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

/* Makes the calling case fail if the calling thread does not read the expected value of the key. */
#define EXPECT_VALUE(expected)                                                                     \
    do {                                                                                           \
        void *value_ = pthread_getspecific(key);                                                   \
        if (value_ != (expected)) {                                                                \
            report("line %d: the key holds %lx, expected %lx\n", __LINE__,                        \
                   (unsigned long)(uintptr_t)value_, (unsigned long)(uintptr_t)(expected));       \
            return (FAILURE_CALL);                                                                 \
        }                                                                                          \
    } while (0)

/* Key of the thread-specific data of the cases. */
static pthread_key_t key;

/* Number of runs of each cleanup handler of case 3. */
static volatile int handler_runs[2];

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

/* Start routine of the threads that a child creates, which returns the value that they read. */
static void *read_value(void *argument)
{
    (void)argument;
    return (pthread_getspecific(key));
}

/*
 * Checks, in a child, that its thread reads the expected value for the key, that a thread that the
 * child creates reads none, and that the thread of the child can still set the key.
 */
static int check_child(void *expected)
{
    if (pthread_getspecific(key) != expected) {
        return (CHILD_LOST_VALUE);
    }
    pthread_t thread;
    void *value = NULL;
    if ((pthread_create(&thread, NULL, read_value, NULL) != 0) ||
        (pthread_join(thread, &value) != 0)) {
        return (CHILD_THREAD_FAILED);
    }
    if (value != NULL) {
        return (CHILD_LEAKED_VALUE);
    }
    if ((pthread_setspecific(key, CHILD_VALUE) != 0) || (pthread_getspecific(key) != CHILD_VALUE)) {
        return (CHILD_SET_FAILED);
    }
    return (0);
}

/* Body of the grandchild of case 1. */
static int grandchild_of_main(void)
{
    return ((pthread_getspecific(key) == MAIN_VALUE) ? 0 : CHILD_LOST_VALUE);
}

/* Body of the child of case 1, which the main thread forked. */
static int child_of_main(void)
{
    if (pthread_getspecific(key) != MAIN_VALUE) {
        return (CHILD_LOST_VALUE);
    }
    if (fork_and_reap(grandchild_of_main) != 0) {
        return (CHILD_GRANDCHILD_FAILED);
    }
    return (check_child(MAIN_VALUE));
}

/* Case 1: the main thread sets the key and forks. */
static int test_main_thread_forks(void)
{
    EXPECT(pthread_setspecific(key, MAIN_VALUE), 0);
    int failure = fork_and_reap(child_of_main);
    if (failure != 0) {
        return (failure);
    }

    /* The child changed only its own copy of the value. */
    EXPECT_VALUE(MAIN_VALUE);
    return (0);
}

/* Body of the child of case 2, which another thread than the main thread forked. */
static int child_of_other_thread(void)
{
    return (check_child(OTHER_VALUE));
}

/* Sets the key and forks the child of case 2. Runs in another thread than the main thread. */
static void *set_and_fork(void *argument)
{
    (void)argument;
    if (pthread_setspecific(key, OTHER_VALUE) != 0) {
        report("pthread_setspecific() failed in the thread that forks\n");
        return ((void *)(uintptr_t)FAILURE_CALL);
    }
    int failure = fork_and_reap(child_of_other_thread);
    if ((failure == 0) && (pthread_getspecific(key) != OTHER_VALUE)) {
        report("the thread that forked lost its value\n");
        failure = FAILURE_CALL;
    }
    return ((void *)(uintptr_t)failure);
}

/* Case 2: another thread than the main thread sets the key and forks. */
static int test_other_thread_forks(void)
{
    EXPECT(pthread_setspecific(key, MAIN_VALUE), 0);
    pthread_t thread;
    void *result = NULL;
    EXPECT(pthread_create(&thread, NULL, set_and_fork, NULL), 0);
    EXPECT(pthread_join(thread, &result), 0);
    if ((int)(uintptr_t)result != 0) {
        return ((int)(uintptr_t)result);
    }
    EXPECT_VALUE(MAIN_VALUE);
    return (0);
}

/* Cleanup handler of case 3, which counts its runs. */
static void count_run(void *argument)
{
    handler_runs[(uintptr_t)argument]++;
}

/* Body of the child of case 3, whose thread has the cleanup handler of the thread that forked. */
static int pop_in_child(void)
{
    _pthread_cleanup_pop(1);
    if (handler_runs[OTHER_HANDLER] != 1) {
        return (CHILD_HANDLER_LOST);
    }
    _pthread_cleanup_pop(1);
    if (handler_runs[MAIN_HANDLER] != 0) {
        return (CHILD_HANDLER_LEAKED);
    }
    return (0);
}

/* Pushes a cleanup handler and forks the child of case 3. Runs in another thread than main. */
static void *push_and_fork(void *argument)
{
    (void)argument;
    _pthread_cleanup_push(count_run, (void *)(uintptr_t)OTHER_HANDLER);
    int failure = fork_and_reap(pop_in_child);
    _pthread_cleanup_pop(0);
    return ((void *)(uintptr_t)failure);
}

/* Case 3: another thread than the main thread pushes a cleanup handler and forks. */
static int test_cleanup_handlers(void)
{
    handler_runs[MAIN_HANDLER] = 0;
    handler_runs[OTHER_HANDLER] = 0;
    _pthread_cleanup_push(count_run, (void *)(uintptr_t)MAIN_HANDLER);

    pthread_t thread;
    void *result = NULL;
    int failure = FAILURE_CALL;
    if ((pthread_create(&thread, NULL, push_and_fork, NULL) == 0) &&
        (pthread_join(thread, &result) == 0)) {
        failure = (int)(uintptr_t)result;
    } else {
        report("cannot create or join the thread that forks\n");
    }
    _pthread_cleanup_pop(0);

    /* The handlers ran in the child only. */
    if ((failure == 0) &&
        ((handler_runs[MAIN_HANDLER] != 0) || (handler_runs[OTHER_HANDLER] != 0))) {
        report("a cleanup handler ran in the parent\n");
        failure = FAILURE_CALL;
    }
    return (failure);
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

    if (pthread_key_create(&key, NULL) != 0) {
        report("pthread_key_create() failed\n");
        return (FAILURE_CALL);
    }

    int status = 0;
    status = run_case(1, "main thread forks", test_main_thread_forks, status);
    status = run_case(2, "other thread forks", test_other_thread_forks, status);
    status = run_case(3, "cleanup handlers", test_cleanup_handlers, status);

    if ((pthread_key_delete(key) != 0) && (status == 0)) {
        report("pthread_key_delete() failed\n");
        status = FAILURE_CALL;
    }

    (void)alarm(0);
    if (status != 0) {
        report("FAILED (status=%d)\n", status);
        return (status);
    }
    report("ok\n");
    return (0);
}
