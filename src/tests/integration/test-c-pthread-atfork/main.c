/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

/*
 * Conformance tests of pthread_atfork().
 *
 * POSIX specifies that fork() calls the prepare handlers in the reverse order of their
 * registration before it duplicates the process, and then the parent or child handlers in the order
 * of registration, in the parent and in the child respectively. The cases:
 *
 *   1. Order: three sets of handlers, and one without handlers, record their calls in a log, which
 *      the parent and the child check. The child then registers a fourth set and forks a
 *      grandchild, which checks that it inherited the handlers of its parent.
 *   2. Library: the handlers lock and unlock a mutex, allocate memory, and write to the standard
 *      output, so fork() must not hold the locks of the library while they run.
 *   3. dlclose: the constructor of lib/libatfork.so registers handlers, and the library is closed
 *      with dlclose() before fork(), which must still call them: the library stays loaded.
 *
 * alarm() bounds the run, so that a handler that deadlocks fails the run instead of hanging it. The
 * program exits with the status of the first failure, whose tens tell the case and whose units
 * tell the kind of failure.
 */

#include <dlfcn.h>
#include <errno.h>
#include <pthread.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

/* How long the whole run may take. */
#define WATCHDOG_SECONDS 60

/* Kinds of failure, which ten times the number of the case is added to. */
#define FAILURE_SETUP 1 /* pthread_atfork() or another setup step failed. */
#define FAILURE_FORK 2  /* fork() failed. */
#define FAILURE_ORDER 3 /* The handlers did not run in the expected order. */
#define FAILURE_CHILD 4 /* A child failed. */

/* Exit status of the run when the watchdog expires. */
#define STATUS_WATCHDOG 99

/* Library whose constructor registers fork handlers (see libs/atfork.c). */
#define ATFORK_LIBRARY "lib/libatfork.so"

/* Calls of the handlers, in order. */
static char calls[32];

/* Number of calls in the log. */
static size_t ncalls;

/* Mutex that the handlers of case 2 lock across fork(). */
static pthread_mutex_t mutex = PTHREAD_MUTEX_INITIALIZER;

/* Prints a message on the standard output, without buffering it. */
static void report(const char *message)
{
    (void)write(STDOUT_FILENO, message, strlen(message));
}

/* Records a call of a handler. */
static void record(char call)
{
    if (ncalls < (sizeof(calls) - 1)) {
        calls[ncalls++] = call;
        calls[ncalls] = '\0';
    }
}

/* Records a call of a handler of ATFORK_LIBRARY, which resolves it from the executable. */
void atfork_library_record(char call)
{
    record(call);
}

/* Clears the log of calls. */
static void clear_calls(void)
{
    ncalls = 0;
    calls[0] = '\0';
}

/* Checks the log of calls, and clears it. */
static int check_calls(const char *who, const char *expected)
{
    int failure = (strcmp(calls, expected) == 0) ? 0 : FAILURE_ORDER;
    char message[128];
    (void)snprintf(message, sizeof(message), "%s: calls=\"%s\", expected=\"%s\"\n", who, calls,
                   expected);
    report(message);
    clear_calls();
    return (failure);
}

/* Defines a handler that records a call. */
#define RECORDER(name, call)                                                                       \
    static void name(void)                                                                         \
    {                                                                                              \
        record(call);                                                                              \
    }

RECORDER(prepare_a, 'a')
RECORDER(parent_a, 'A')
RECORDER(child_a, '1')
RECORDER(prepare_b, 'b')
RECORDER(parent_b, 'B')
RECORDER(child_b, '2')
RECORDER(prepare_c, 'c')
RECORDER(parent_c, 'C')
RECORDER(child_c, '3')
RECORDER(prepare_d, 'd')
RECORDER(parent_d, 'D')
RECORDER(child_d, '4')

/* Waits for a child, and checks that it exited with status zero. */
static int reap(pid_t pid)
{
    int status = 0;
    pid_t reaped;
    do {
        reaped = waitpid(pid, &status, 0);
    } while ((reaped < 0) && (errno == EINTR));
    if ((reaped != pid) || !WIFEXITED(status) || (WEXITSTATUS(status) != 0)) {
        report("child failed\n");
        return (FAILURE_CHILD);
    }
    return (0);
}

/* Forks a grandchild, which checks that it inherited the handlers. Runs in a child. */
static int fork_grandchild(void)
{
    if (pthread_atfork(prepare_d, parent_d, child_d) != 0) {
        return (FAILURE_SETUP);
    }
    clear_calls();
    pid_t pid = fork();
    if (pid == 0) {
        _exit(check_calls("grandchild", "dcba1234"));
    }
    if (pid < 0) {
        return (FAILURE_FORK);
    }
    int failure = check_calls("child", "dcbaABCD");
    int reaped = reap(pid);
    return ((failure != 0) ? failure : reaped);
}

/* Case 1: the handlers run in the order that POSIX specifies. */
static int test_order(void)
{
    if ((pthread_atfork(prepare_a, parent_a, child_a) != 0) ||
        (pthread_atfork(NULL, NULL, NULL) != 0) ||
        (pthread_atfork(prepare_b, parent_b, child_b) != 0) ||
        (pthread_atfork(prepare_c, parent_c, child_c) != 0)) {
        report("pthread_atfork() failed\n");
        return (FAILURE_SETUP);
    }

    clear_calls();
    pid_t pid = fork();
    if (pid == 0) {
        int failure = check_calls("child", "cba123");
        _exit((failure != 0) ? failure : fork_grandchild());
    }
    if (pid < 0) {
        report("fork() failed\n");
        return (FAILURE_FORK);
    }
    int failure = check_calls("parent", "cbaABC");
    int reaped = reap(pid);
    return ((failure != 0) ? failure : reaped);
}

/* Allocates memory and writes to the standard output from a handler. */
static void use_library(const char *who)
{
    char *buffer = malloc(64);
    if (buffer != NULL) {
        (void)snprintf(buffer, 64, "%s handler ran\n", who);
        report(buffer);
        free(buffer);
    }
}

static void prepare_lock(void)
{
    use_library("prepare");
    (void)pthread_mutex_lock(&mutex);
}

static void parent_unlock(void)
{
    (void)pthread_mutex_unlock(&mutex);
    use_library("parent");
}

/* The kernel drops the mutexes of a child, so this unlock may find the mutex unlocked already. */
static void child_unlock(void)
{
    (void)pthread_mutex_unlock(&mutex);
    use_library("child");
}

/* Case 2: the handlers may use the library, so fork() does not hold its locks while they run. */
static int test_library(void)
{
    if (pthread_atfork(prepare_lock, parent_unlock, child_unlock) != 0) {
        report("pthread_atfork() failed\n");
        return (FAILURE_SETUP);
    }
    pid_t pid = fork();
    if (pid == 0) {
        int usable = (pthread_mutex_lock(&mutex) == 0) && (pthread_mutex_unlock(&mutex) == 0);
        _exit(usable ? 0 : FAILURE_CHILD);
    }
    if (pid < 0) {
        report("fork() failed\n");
        return (FAILURE_FORK);
    }
    int failure = 0;
    if ((pthread_mutex_lock(&mutex) != 0) || (pthread_mutex_unlock(&mutex) != 0)) {
        report("the mutex is not usable in the parent\n");
        failure = FAILURE_SETUP;
    }
    int reaped = reap(pid);
    return ((failure != 0) ? failure : reaped);
}

/* Case 3: fork() calls the handlers of a closed library, which therefore stays loaded. */
static int test_dlclose(void)
{
    clear_calls();
    void *handle = dlopen(ATFORK_LIBRARY, RTLD_NOW | RTLD_LOCAL);
    if ((handle == NULL) || (ncalls != 0) || (dlclose(handle) != 0)) {
        report("cannot load and close " ATFORK_LIBRARY "\n");
        return (FAILURE_SETUP);
    }
    pid_t pid = fork();
    if (pid == 0) {
        _exit(check_calls("child", "lcba1239"));
    }
    if (pid < 0) {
        report("fork() failed\n");
        return (FAILURE_FORK);
    }
    int failure = check_calls("parent", "lcbaABCL");
    int reaped = reap(pid);
    return ((failure != 0) ? failure : reaped);
}

/* Ends the run once the watchdog expires. */
static void expire(int signum)
{
    (void)signum;
    static const char message[] = "watchdog expired\n";
    (void)write(STDOUT_FILENO, message, sizeof(message) - 1);
    _exit(STATUS_WATCHDOG);
}

/* Runs a case, reports its outcome, and returns the exit status of the run so far. */
static int run_case(int number, const char *name, int (*test)(void), int status)
{
    char message[128];
    int failure = test();
    int case_status = (failure != 0) ? ((10 * number) + failure) : 0;
    (void)snprintf(message, sizeof(message), "case %d (%s): %s (status=%d)\n", number, name,
                   (failure != 0) ? "FAILED" : "passed", case_status);
    report(message);
    return ((status != 0) ? status : case_status);
}

int main(void)
{
    struct sigaction watchdog = {0};
    watchdog.sa_handler = expire;
    if ((sigemptyset(&watchdog.sa_mask) != 0) || (sigaction(SIGALRM, &watchdog, NULL) != 0)) {
        report("cannot install the watchdog\n");
        return (FAILURE_SETUP);
    }
    (void)alarm(WATCHDOG_SECONDS);

    int status = 0;
    status = run_case(1, "order", test_order, status);
    status = run_case(2, "library", test_library, status);
    status = run_case(3, "dlclose", test_dlclose, status);

    (void)alarm(0);
    if (status != 0) {
        report("FAILED\n");
        return (status);
    }
    report("ok\n");
    return (0);
}
