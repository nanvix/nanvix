/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

/*
 * Regression tests: fork() must not hand a child a lock that another thread of the parent holds,
 * nor memory that another thread of the parent is unmapping.
 *
 * The child of fork() has a single thread, so a lock that another thread of the parent held when
 * the kernel duplicated the process would stay held in the child, with no thread left to release
 * it. fork() therefore takes the locks of the mmap() family and of the thread registry before it
 * duplicates the process. Each case keeps one of these locks busy from another thread:
 *
 *   1. A thread changes the protection of a 4 MiB mapping back to back, which holds the lock of
 *      the mapped segments across one kernel call per page. The main thread forks children that
 *      map a page, as execv() does to stage a new image, and reports the latency of fork().
 *   2. A thread creates and joins threads with 4 MiB stacks back to back, which holds the lock of
 *      the registry of threads while it releases each stack page by page. The main thread forks
 *      children that create and join a thread, and map a page.
 *   3. A thread changes the protection of a 4 MiB mapping and maps and unmaps a page back to back,
 *      and the main thread sends it signals whose handler forks a child. The handler must not run
 *      while its thread holds the lock of the mapped segments or of the address space allocator,
 *      which its fork() takes.
 *   4. A thread unmaps the 4 MiB tail of a mapping, with munmap() and mremap() in turn, and grows
 *      the mapping back over it in place, back to back. Both unmap the tail with the lock of the
 *      mapped segments released, one kernel call per page, so a child may be duplicated while
 *      the tail is half unmapped. The main thread forks children that grow the mapping back over
 *      its tail, which needs all the pages and addresses of the tail, and write to each page.
 *
 * Every wait is bounded, so that a regression fails instead of hanging: children are polled with
 * waitpid(WNOHANG) until a deadline and killed if they hang, and alarm() bounds the whole run. The
 * cases run in turn, and the program exits with the status of the first failure, whose tens tell
 * the case and whose units tell the kind of failure.
 */

#include <errno.h>
#include <limits.h>
#include <pthread.h>
#include <signal.h>
#include <stdarg.h>
#include <stdatomic.h>
#include <stdio.h>
#include <sys/mman.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define NANOSECONDS_PER_SECOND 1000000000LL
#define NANOSECONDS_PER_MILLISECOND 1000000LL
#define NANOSECONDS_PER_MICROSECOND 1000LL

/* Length of the mappings and stacks that keep the locks busy (1024 pages). */
#define REGION_LENGTH (4u * 1024u * 1024u)

/* Length of the mapping that each child makes. */
#define PAGE_LENGTH 4096u

/* Length of the part of the mapping of case 4 that stays mapped while its tail is unmapped. */
#define HEAD_LENGTH PAGE_LENGTH

/* Number of children that a case forks, or of signals that it sends. */
#define ROUNDS 32

/* How long a child, a signal handler, or a busy thread may take to make progress. */
#define DEADLINE_NS (10LL * NANOSECONDS_PER_SECOND)

/* How long the whole run may take. */
#define WATCHDOG_SECONDS 200

/* Kinds of failure, which ten times the number of the case is added to. */
#define FAILURE_SETUP 1 /* A setup step failed. */
#define FAILURE_FORK 2  /* fork() failed. */
#define FAILURE_HUNG 3  /* A child, a signal handler, or a busy thread missed its deadline. */
#define FAILURE_CHILD 4 /* A child failed. */

/* Exit status of the run when the watchdog expires. */
#define STATUS_WATCHDOG 99

/* Exit statuses of a child that fails. */
#define CHILD_MMAP_FAILED 1   /* mmap() failed. */
#define CHILD_THREAD_FAILED 2 /* pthread_create() or pthread_join() failed. */
#define CHILD_MUNMAP_FAILED 3 /* munmap() failed. */
#define CHILD_MREMAP_FAILED 4 /* mremap() could not grow a mapping in place. */

/* Number of the case that runs. */
static volatile sig_atomic_t current_case;

/* Asks the busy thread to stop. */
static atomic_int stop_busy_thread;

/* Number of iterations that the busy thread completed. */
static atomic_uint busy_iterations;

/* Whether an operation of the busy thread failed. */
static atomic_int busy_thread_failed;

/* Number of signals that the handler of case 3 served. */
static atomic_uint signals_handled;

/* First failure that the handler of case 3 met, or zero. */
static atomic_int handler_failure;

/* Mapping of case 4, whose tail the busy thread unmaps and maps again. */
static unsigned char *regrown_region;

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

/* Ends the run at once, because a thread of the parent hangs, so that no other case can run. */
static void abort_run(int failure)
{
    int status = (10 * current_case) + failure;
    report("case %d: FAILED, aborting the run (status=%d)\n", (int)current_case, status);
    _exit(status);
}

/* Returns the time of the monotonic clock, in nanoseconds. */
static long long now_ns(void)
{
    struct timespec now;
    if (clock_gettime(CLOCK_MONOTONIC, &now) != 0) {
        report("clock_gettime() failed (errno=%d)\n", errno);
        abort_run(FAILURE_SETUP);
    }
    return (((long long)now.tv_sec * NANOSECONDS_PER_SECOND) + now.tv_nsec);
}

/* Sleeps for a millisecond, so that polling leaves the processor to the other threads. */
static void pause_briefly(void)
{
    struct timespec delay = {.tv_sec = 0, .tv_nsec = NANOSECONDS_PER_MILLISECOND};
    (void)nanosleep(&delay, NULL);
}

/* Waits until a counter exceeds a value, until a deadline. */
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

/* Ends the run once the watchdog expires. */
static void expire(int signum)
{
    (void)signum;
    char message[] = "watchdog expired in case ?\n";
    message[sizeof(message) - 3] = (char)('0' + current_case);
    (void)write(STDOUT_FILENO, message, sizeof(message) - 1);
    _exit(STATUS_WATCHDOG);
}

/* Maps a page, as execv() does to stage a new image. Runs in a child. */
static int map_page(void)
{
    void *page =
        mmap(NULL, PAGE_LENGTH, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    return ((page == MAP_FAILED) ? CHILD_MMAP_FAILED : 0);
}

/* Start routine of the threads that the tests create and join. */
static void *return_argument(void *argument)
{
    return (argument);
}

/* Creates and joins a thread, and maps a page. Runs in a child. */
static int create_thread_and_map_page(void)
{
    pthread_t thread;
    if ((pthread_create(&thread, NULL, return_argument, NULL) != 0) ||
        (pthread_join(thread, NULL) != 0)) {
        return (CHILD_THREAD_FAILED);
    }
    return (map_page());
}

/*
 * Unmaps the tail of the mapping of case 4, if the child has it, grows the mapping back over it in
 * place, which needs all the pages and addresses of the tail, and writes to each page of the tail.
 * Runs in a child.
 */
static int regrow_tail(void)
{
    unsigned char *region = regrown_region;
    if (munmap(region + HEAD_LENGTH, REGION_LENGTH) != 0) {
        return (CHILD_MUNMAP_FAILED);
    }
    if (mremap(region, HEAD_LENGTH, HEAD_LENGTH + REGION_LENGTH, 0) != region) {
        return (CHILD_MREMAP_FAILED);
    }
    for (size_t offset = HEAD_LENGTH; offset < (HEAD_LENGTH + REGION_LENGTH); offset += PAGE_LENGTH) {
        region[offset] = 1;
    }
    return (0);
}

/* Changes the protection of a mapping back to back, which keeps the lock of the segments busy. */
static void *toggle_protection(void *region)
{
    while (!atomic_load(&stop_busy_thread)) {
        if ((mprotect(region, REGION_LENGTH, PROT_READ) != 0) ||
            (mprotect(region, REGION_LENGTH, PROT_READ | PROT_WRITE) != 0)) {
            atomic_store(&busy_thread_failed, 1);
            break;
        }
        atomic_fetch_add(&busy_iterations, 1);
    }
    return (NULL);
}

/* Like toggle_protection(), but also maps and unmaps a page, which reserves address space. */
static void *toggle_protection_and_map(void *region)
{
    while (!atomic_load(&stop_busy_thread)) {
        void *page =
            mmap(NULL, PAGE_LENGTH, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
        if ((page == MAP_FAILED) || (munmap(page, PAGE_LENGTH) != 0) ||
            (mprotect(region, REGION_LENGTH, PROT_READ) != 0) ||
            (mprotect(region, REGION_LENGTH, PROT_READ | PROT_WRITE) != 0)) {
            atomic_store(&busy_thread_failed, 1);
            break;
        }
        atomic_fetch_add(&busy_iterations, 1);
    }
    return (NULL);
}

/* Creates and joins threads with large stacks back to back, which keeps the registry busy. */
static void *churn_threads(void *argument)
{
    (void)argument;
    /* Nanvix rejects attributes whose storage looks initialized already, so clear them first. */
    pthread_attr_t attributes = {0};
    if ((pthread_attr_init(&attributes) != 0) ||
        (pthread_attr_setstacksize(&attributes, REGION_LENGTH) != 0)) {
        atomic_store(&busy_thread_failed, 1);
        return (NULL);
    }
    while (!atomic_load(&stop_busy_thread)) {
        pthread_t thread;
        if ((pthread_create(&thread, &attributes, return_argument, NULL) != 0) ||
            (pthread_join(thread, NULL) != 0)) {
            atomic_store(&busy_thread_failed, 1);
            break;
        }
        atomic_fetch_add(&busy_iterations, 1);
    }
    (void)pthread_attr_destroy(&attributes);
    return (NULL);
}

/*
 * Unmaps the tail of a mapping and grows the mapping back over it in place, back to back. Every
 * other iteration shrinks the mapping with mremap() instead of unmapping its tail with munmap().
 */
static void *shrink_and_regrow(void *argument)
{
    unsigned char *region = argument;
    for (unsigned int iteration = 0; !atomic_load(&stop_busy_thread); iteration++) {
        int shrunk =
            ((iteration % 2) == 0)
                ? munmap(region + HEAD_LENGTH, REGION_LENGTH)
                : ((mremap(region, HEAD_LENGTH + REGION_LENGTH, HEAD_LENGTH, 0) == region) ? 0 : -1);
        if ((shrunk != 0) ||
            (mremap(region, HEAD_LENGTH, HEAD_LENGTH + REGION_LENGTH, 0) != region)) {
            atomic_store(&busy_thread_failed, 1);
            break;
        }
        atomic_fetch_add(&busy_iterations, 1);
    }
    return (NULL);
}

/* Starts a busy thread, and waits until it completed an iteration. */
static int start_busy_thread(pthread_t *thread, void *(*routine)(void *), void *argument)
{
    atomic_store(&stop_busy_thread, 0);
    atomic_store(&busy_iterations, 0);
    atomic_store(&busy_thread_failed, 0);
    if (pthread_create(thread, NULL, routine, argument) != 0) {
        report("pthread_create() failed\n");
        return (FAILURE_SETUP);
    }
    if (wait_for_count(&busy_iterations, 0) != 0) {
        report("busy thread made no progress (failed=%d)\n", atomic_load(&busy_thread_failed));
        abort_run(FAILURE_HUNG);
    }
    return (0);
}

/* Stops a busy thread, and checks that its operations succeeded. */
static int stop_busy_thread_and_join(pthread_t thread)
{
    atomic_store(&stop_busy_thread, 1);
    if (pthread_join(thread, NULL) != 0) {
        report("pthread_join() failed\n");
        return (FAILURE_SETUP);
    }
    if (atomic_load(&busy_thread_failed)) {
        report("an operation of the busy thread failed\n");
        return (FAILURE_SETUP);
    }
    return (0);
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
            report("child %d failed (status=%d)\n", (int)pid, status);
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

/* Forks children that run a routine while the busy thread runs, and reports the fork() latency. */
static int fork_children(int (*routine)(void))
{
    long long minimum = LLONG_MAX;
    long long maximum = 0;
    long long total = 0;
    for (int round = 0; round < ROUNDS; round++) {
        long long start = now_ns();
        pid_t pid = fork();
        if (pid == 0) {
            _exit(routine());
        }
        int error = errno;
        long long latency = now_ns() - start;
        if (pid < 0) {
            report("fork() failed (round=%d, errno=%d)\n", round, error);
            return (FAILURE_FORK);
        }
        minimum = (latency < minimum) ? latency : minimum;
        maximum = (latency > maximum) ? latency : maximum;
        total += latency;

        int failure = reap(pid);
        if (failure != 0) {
            report("child of round %d failed\n", round);
            return (failure);
        }
    }

    report("fork() latency: min=%lld us, avg=%lld us, max=%lld us (rounds=%d, busy iterations=%u)\n",
           minimum / NANOSECONDS_PER_MICROSECOND, (total / ROUNDS) / NANOSECONDS_PER_MICROSECOND,
           maximum / NANOSECONDS_PER_MICROSECOND, ROUNDS, atomic_load(&busy_iterations));
    return (0);
}

/* Maps the region whose protection a busy thread changes. */
static void *map_region(void)
{
    void *region =
        mmap(NULL, REGION_LENGTH, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (region == MAP_FAILED) {
        report("mmap() failed (errno=%d)\n", errno);
    }
    return (region);
}

/* Case 1: forks children that map a page while a thread changes the protection of a mapping. */
static int test_segments(void)
{
    void *region = map_region();
    if (region == MAP_FAILED) {
        return (FAILURE_SETUP);
    }

    pthread_t thread;
    int failure = start_busy_thread(&thread, toggle_protection, region);
    if (failure != 0) {
        return (failure);
    }
    failure = fork_children(map_page);
    int stopped = stop_busy_thread_and_join(thread);
    if ((munmap(region, REGION_LENGTH) != 0) && (stopped == 0)) {
        report("munmap() failed (errno=%d)\n", errno);
        stopped = FAILURE_SETUP;
    }
    return ((failure != 0) ? failure : stopped);
}

/* Case 2: forks children that create a thread while a thread creates and joins threads. */
static int test_thread_registry(void)
{
    pthread_t thread;
    int failure = start_busy_thread(&thread, churn_threads, NULL);
    if (failure != 0) {
        return (failure);
    }
    failure = fork_children(create_thread_and_map_page);
    int stopped = stop_busy_thread_and_join(thread);
    return ((failure != 0) ? failure : stopped);
}

/* Case 4: forks children that grow a mapping back over its tail while a thread unmaps the tail. */
static int test_unmapping(void)
{
    void *region = mmap(NULL, HEAD_LENGTH + REGION_LENGTH, PROT_READ | PROT_WRITE,
                        MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (region == MAP_FAILED) {
        report("mmap() failed (errno=%d)\n", errno);
        return (FAILURE_SETUP);
    }
    regrown_region = region;

    pthread_t thread;
    int failure = start_busy_thread(&thread, shrink_and_regrow, region);
    if (failure != 0) {
        return (failure);
    }
    failure = fork_children(regrow_tail);
    int stopped = stop_busy_thread_and_join(thread);
    if ((munmap(region, HEAD_LENGTH + REGION_LENGTH) != 0) && (stopped == 0)) {
        report("munmap() failed (errno=%d)\n", errno);
        stopped = FAILURE_SETUP;
    }
    return ((failure != 0) ? failure : stopped);
}

/* Forks a child that exits at once, and waits for it. Handles the signals of case 3. */
static void fork_in_handler(int signum)
{
    (void)signum;
    int saved_errno = errno;
    pid_t pid = fork();
    if (pid == 0) {
        _exit(0);
    }
    if (pid < 0) {
        atomic_store(&handler_failure, FAILURE_FORK);
    } else {
        int status = 0;
        pid_t reaped;
        do {
            reaped = waitpid(pid, &status, 0);
        } while ((reaped < 0) && (errno == EINTR));
        if ((reaped != pid) || !WIFEXITED(status) || (WEXITSTATUS(status) != 0)) {
            atomic_store(&handler_failure, FAILURE_CHILD);
        }
    }
    atomic_fetch_add(&signals_handled, 1);
    errno = saved_errno;
}

/*
 * Case 3: a signal handler forks while its thread changes the protection of a mapping and maps
 * pages. If the handler hangs, its thread keeps the locks of fork(), so the run is aborted.
 */
static int test_fork_in_handler(void)
{
    struct sigaction action = {0};
    action.sa_handler = fork_in_handler;
    if ((sigemptyset(&action.sa_mask) != 0) || (sigaction(SIGUSR1, &action, NULL) != 0)) {
        report("sigaction() failed (errno=%d)\n", errno);
        return (FAILURE_SETUP);
    }
    void *region = map_region();
    if (region == MAP_FAILED) {
        return (FAILURE_SETUP);
    }

    pthread_t thread;
    int failure = start_busy_thread(&thread, toggle_protection_and_map, region);
    if (failure != 0) {
        return (failure);
    }
    atomic_store(&signals_handled, 0);
    atomic_store(&handler_failure, 0);
    for (unsigned int round = 0; (round < ROUNDS) && (failure == 0); round++) {
        /* Let the thread go back to its loop, so that the signal interrupts it there. */
        if (wait_for_count(&busy_iterations, atomic_load(&busy_iterations)) != 0) {
            report("busy thread made no progress before signal %u\n", round);
            abort_run(FAILURE_HUNG);
        }
        if (pthread_kill(thread, SIGUSR1) != 0) {
            report("pthread_kill() failed (round=%u)\n", round);
            failure = FAILURE_SETUP;
            break;
        }
        if (wait_for_count(&signals_handled, round) != 0) {
            report("handler of signal %u hung\n", round);
            abort_run(FAILURE_HUNG);
        }
        failure = atomic_load(&handler_failure);
    }
    if (failure != 0) {
        report("handler failed\n");
    }

    int stopped = stop_busy_thread_and_join(thread);
    if ((munmap(region, REGION_LENGTH) != 0) && (stopped == 0)) {
        report("munmap() failed (errno=%d)\n", errno);
        stopped = FAILURE_SETUP;
    }
    if (failure == 0) {
        report("signals handled: %u (busy iterations=%u)\n", atomic_load(&signals_handled),
               atomic_load(&busy_iterations));
    }
    return ((failure != 0) ? failure : stopped);
}

/* Runs a case, reports its outcome, and returns the exit status of the run so far. */
static int run_case(int number, const char *name, int (*test)(void), int status)
{
    current_case = number;
    report("case %d (%s): started\n", number, name);
    long long start = now_ns();
    int failure = test();
    long long elapsed = (now_ns() - start) / NANOSECONDS_PER_MILLISECOND;
    if (failure != 0) {
        int case_status = (10 * number) + failure;
        report("case %d (%s): FAILED (status=%d, elapsed=%lld ms)\n", number, name, case_status,
               elapsed);
        return ((status != 0) ? status : case_status);
    }
    report("case %d (%s): passed (elapsed=%lld ms)\n", number, name, elapsed);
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
    status = run_case(1, "segments", test_segments, status);
    status = run_case(2, "thread registry", test_thread_registry, status);
    status = run_case(4, "unmapping", test_unmapping, status);
    /* Runs last: a handler that hangs keeps the locks of fork(), so it aborts the run. */
    status = run_case(3, "fork in signal handler", test_fork_in_handler, status);

    (void)alarm(0);
    if (status != 0) {
        report("FAILED (status=%d)\n", status);
        _exit(status);
    }
    report("ok\n");
    return (0);
}
