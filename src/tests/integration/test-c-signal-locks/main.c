/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

/*
 * Regression tests: a signal handler that interrupts its thread while the thread holds the heap or
 * the request state must fail fast instead of hanging the process. The kernel delivers caught
 * signals when an interrupt returns to user mode too, so a handler may run inside the critical
 * sections of these locks, which their holders take without blocking signals. Each case sends
 * caught signals to a busy thread at a high rate:
 *
 *   1. The thread allocates and frees memory back to back, and the handler forks a child. fork()
 *      must succeed, or fail with EAGAIN when the handler interrupted the holder of the heap,
 *      instead of waiting forever in its fork handlers for the heap.
 *   2. The thread writes a byte to a pipe and reads it back, back to back, which takes the request
 *      state for each request, and the handler forks a child, as in case 1.
 *   3. In a child, the thread allocates and frees memory back to back, and the handler allocates
 *      memory, which POSIX does not allow in a signal handler. The child must exit normally, or
 *      exit with the status of abort() when the handler interrupted the holder of the heap, instead
 *      of hanging. The child blocks SIGABRT, so that the allocator falls back to that status:
 *      Nanvix reports a process that a signal kills as one that exits with status EINTR, which a
 *      crash would give too.
 *
 * Every wait is bounded, so that a regression fails instead of hanging: handlers are waited for
 * until a deadline, children are polled with waitpid(WNOHANG) until a deadline and killed if they
 * hang, and alarm() bounds the whole run. The program exits with the status of the first failure,
 * whose tens tell the case and whose units tell the kind of failure.
 */

#include <errno.h>
#include <pthread.h>
#include <signal.h>
#include <stdarg.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define NANOSECONDS_PER_SECOND 1000000000LL
#define NANOSECONDS_PER_MILLISECOND 1000000LL

/* Number of signals that a case sends. */
#define ROUNDS 64

/* Size of the blocks that the busy thread and the handler of case 3 allocate. */
#define BLOCK_SIZE 48

/* How long a handler or a busy thread may take to make progress. */
#define DEADLINE_NS (10LL * NANOSECONDS_PER_SECOND)

/* How long the child of case 3 may take to serve its signals. */
#define CHILD_DEADLINE_NS (60LL * NANOSECONDS_PER_SECOND)

/* How long the whole run may take. */
#define WATCHDOG_SECONDS 240

/* Exit status of a process that abort() terminates, when SIGABRT does not. */
#define STATUS_ABORTED 134

/* Kinds of failure, which ten times the number of the case is added to. */
#define FAILURE_SETUP 1 /* A setup step failed. */
#define FAILURE_FORK 2  /* fork() failed with an error other than EAGAIN. */
#define FAILURE_HUNG 3  /* A handler, a busy thread, or a child missed its deadline. */
#define FAILURE_CHILD 4 /* A child failed. */

/* Exit status of the run when the watchdog expires. */
#define STATUS_WATCHDOG 99

/* Number of the case that runs. */
static volatile sig_atomic_t current_case;

/* Asks the busy thread to stop. */
static atomic_int stop_busy_thread;

/* Number of iterations that the busy thread completed. */
static atomic_uint busy_iterations;

/* Whether an operation of the busy thread failed. */
static atomic_int busy_thread_failed;

/* Operation that the busy thread runs back to back. */
static int (*busy_operation)(void);

/* Number of signals that the handler served. */
static atomic_uint signals_handled;

/* Number of calls to fork() in the handler that succeeded, and that failed with EAGAIN. */
static atomic_uint forks_done;
static atomic_uint forks_refused;

/* First failure that the handler met, or zero. */
static atomic_int handler_failure;

/* Pipe that the busy thread of case 2 writes to and reads from. */
static int busy_pipe[2] = {-1, -1};

/* Last blocks that the busy thread and the handler allocated, so that the compiler keeps them. */
static void *volatile busy_block;
static void *volatile handler_block;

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

/* Ends the run at once, because a thread hangs with a lock, so that no other case can run. */
static void abort_run(int failure)
{
    _exit((10 * current_case) + failure);
}

/* Ends the run once the watchdog expires. */
static void expire(int signum)
{
    (void)signum;
    _exit(STATUS_WATCHDOG);
}

/* Returns the time of the monotonic clock, in nanoseconds. */
static long long now_ns(void)
{
    struct timespec now = {0};
    (void)clock_gettime(CLOCK_MONOTONIC, &now);
    return (((long long)now.tv_sec * NANOSECONDS_PER_SECOND) + now.tv_nsec);
}

/* Sleeps for a millisecond, so that polling leaves the processor to the other threads. */
static void pause_briefly(void)
{
    struct timespec delay = {.tv_sec = 0, .tv_nsec = NANOSECONDS_PER_MILLISECOND};
    (void)nanosleep(&delay, NULL);
}

/* Waits until a counter exceeds a value, until a deadline. Returns zero on success. */
static int wait_for_count(atomic_uint *counter, unsigned int value)
{
    long long deadline = now_ns() + DEADLINE_NS;
    while (atomic_load(counter) <= value) {
        if (now_ns() >= deadline) {
            return (FAILURE_HUNG);
        }
        pause_briefly();
    }
    return (0);
}

/* Allocates and frees a block, which takes the heap twice. */
static int allocate_and_free(void)
{
    busy_block = malloc(BLOCK_SIZE);
    if (busy_block == NULL) {
        return (-1);
    }
    free(busy_block);
    return (0);
}

/*
 * Writes a byte to a pipe and reads it back, which takes the request state for each request. A
 * signal may interrupt either call before it transfers the byte, which then fails with EINTR.
 */
static int write_and_read(void)
{
    char byte = 'x';
    ssize_t count;
    while (((count = write(busy_pipe[1], &byte, 1)) < 0) && (errno == EINTR)) {
    }
    if (count != 1) {
        return (-1);
    }
    while (((count = read(busy_pipe[0], &byte, 1)) < 0) && (errno == EINTR)) {
    }
    return ((count == 1) ? 0 : -1);
}

/* Runs the busy operation back to back. */
static void *churn(void *argument)
{
    (void)argument;
    while (!atomic_load(&stop_busy_thread)) {
        if (busy_operation() != 0) {
            atomic_store(&busy_thread_failed, 1);
            break;
        }
        atomic_fetch_add(&busy_iterations, 1);
    }
    return (NULL);
}

/* Forks a child that exits at once, and waits for it. Handles the signals of cases 1 and 2. */
static void fork_in_handler(int signum)
{
    (void)signum;
    int saved_errno = errno;
    pid_t pid = fork();
    if (pid == 0) {
        _exit(0);
    }
    if (pid > 0) {
        int status = 0;
        pid_t reaped;
        do {
            reaped = waitpid(pid, &status, 0);
        } while ((reaped < 0) && (errno == EINTR));
        if ((reaped != pid) || !WIFEXITED(status) || (WEXITSTATUS(status) != 0)) {
            atomic_store(&handler_failure, FAILURE_CHILD);
        }
        atomic_fetch_add(&forks_done, 1);
    } else if (errno == EAGAIN) {
        atomic_fetch_add(&forks_refused, 1);
    } else {
        atomic_store(&handler_failure, FAILURE_FORK);
    }
    atomic_fetch_add(&signals_handled, 1);
    errno = saved_errno;
}

/* Allocates and frees a block, which POSIX does not allow. Handles the signals of case 3. */
static void allocate_in_handler(int signum)
{
    (void)signum;
    handler_block = malloc(BLOCK_SIZE);
    free(handler_block);
    atomic_fetch_add(&signals_handled, 1);
}

/*
 * Sends signals to a thread that runs an operation back to back, whose handler is given. If a
 * handler hangs, its thread keeps the locks that it interrupted, so the run is aborted.
 */
static int signal_busy_thread(int (*operation)(void), void (*handler)(int))
{
    struct sigaction action = {0};
    action.sa_handler = handler;
    if ((sigemptyset(&action.sa_mask) != 0) || (sigaction(SIGUSR1, &action, NULL) != 0)) {
        report("sigaction() failed (errno=%d)\n", errno);
        return (FAILURE_SETUP);
    }
    atomic_store(&stop_busy_thread, 0);
    atomic_store(&busy_iterations, 0);
    atomic_store(&busy_thread_failed, 0);
    atomic_store(&signals_handled, 0);
    atomic_store(&forks_done, 0);
    atomic_store(&forks_refused, 0);
    atomic_store(&handler_failure, 0);
    busy_operation = operation;
    pthread_t thread;
    if (pthread_create(&thread, NULL, churn, NULL) != 0) {
        report("pthread_create() failed\n");
        return (FAILURE_SETUP);
    }
    int failure = 0;
    for (unsigned int round = 0; (round < ROUNDS) && (failure == 0); round++) {
        /* Let the thread go back to its loop, so that the signal interrupts it there. */
        if (wait_for_count(&busy_iterations, atomic_load(&busy_iterations)) != 0) {
            abort_run(atomic_load(&busy_thread_failed) ? FAILURE_SETUP : FAILURE_HUNG);
        }
        if (pthread_kill(thread, SIGUSR1) != 0) {
            report("pthread_kill() failed (round=%u)\n", round);
            failure = FAILURE_SETUP;
            break;
        }
        if (wait_for_count(&signals_handled, round) != 0) {
            abort_run(FAILURE_HUNG);
        }
        failure = atomic_load(&handler_failure);
    }
    atomic_store(&stop_busy_thread, 1);
    if ((pthread_join(thread, NULL) != 0) || atomic_load(&busy_thread_failed)) {
        report("the busy thread failed\n");
        failure = (failure != 0) ? failure : FAILURE_SETUP;
    }
    report("signals handled: %u, forks: %u, refused with EAGAIN: %u (busy iterations=%u)\n",
           atomic_load(&signals_handled), atomic_load(&forks_done), atomic_load(&forks_refused),
           atomic_load(&busy_iterations));
    return (failure);
}

/* Case 1: the handler forks while its thread allocates memory. */
static int test_fork_heap(void)
{
    return (signal_busy_thread(allocate_and_free, fork_in_handler));
}

/* Case 2: the handler forks while its thread makes requests. */
static int test_fork_request_state(void)
{
    if (pipe(busy_pipe) != 0) {
        report("pipe() failed (errno=%d)\n", errno);
        return (FAILURE_SETUP);
    }
    int failure = signal_busy_thread(write_and_read, fork_in_handler);
    (void)close(busy_pipe[0]);
    (void)close(busy_pipe[1]);
    return (failure);
}

/*
 * Case 3: in a child, the handler allocates memory while its thread allocates memory. The child
 * must serve its signals, or be aborted, before a deadline.
 */
static int test_allocate_heap(void)
{
    pid_t pid = fork();
    if (pid == 0) {
        sigset_t abort_signal;
        if ((sigemptyset(&abort_signal) != 0) || (sigaddset(&abort_signal, SIGABRT) != 0) ||
            (sigprocmask(SIG_BLOCK, &abort_signal, NULL) != 0)) {
            _exit(FAILURE_SETUP);
        }
        _exit(signal_busy_thread(allocate_and_free, allocate_in_handler));
    }
    if (pid < 0) {
        report("fork() failed (errno=%d)\n", errno);
        return (FAILURE_FORK);
    }
    long long deadline = now_ns() + CHILD_DEADLINE_NS;
    int status = 0;
    pid_t reaped;
    while ((reaped = waitpid(pid, &status, WNOHANG)) != pid) {
        if (((reaped < 0) && (errno != EINTR)) || (now_ns() >= deadline)) {
            report("child %d hung, killing it\n", (int)pid);
            (void)kill(pid, SIGKILL);
            while ((waitpid(pid, &status, 0) < 0) && (errno == EINTR)) {
            }
            return (FAILURE_HUNG);
        }
        pause_briefly();
    }
    if (WIFEXITED(status) && (WEXITSTATUS(status) == STATUS_ABORTED)) {
        report("child aborted (status=%d)\n", status);
        return (0);
    }
    if (WIFEXITED(status) && (WEXITSTATUS(status) == 0)) {
        report("child served its signals\n");
        return (0);
    }
    report("child failed (status=%d)\n", status);
    return (FAILURE_CHILD);
}

/* Runs a case, reports its outcome, and returns the exit status of the run so far. */
static int run_case(int number, const char *name, int (*test)(void), int status)
{
    current_case = number;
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
        return (FAILURE_SETUP);
    }
    (void)alarm(WATCHDOG_SECONDS);

    int status = 0;
    /* Run first: its child, not this process, hangs if the heap deadlocks. */
    status = run_case(3, "allocation in signal handler", test_allocate_heap, status);
    status = run_case(1, "fork in signal handler, heap", test_fork_heap, status);
    status = run_case(2, "fork in signal handler, request state", test_fork_request_state, status);

    (void)alarm(0);
    if (status != 0) {
        report("FAILED (status=%d)\n", status);
        _exit(status);
    }
    report("ok\n");
    return (0);
}
