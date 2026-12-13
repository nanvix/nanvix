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
 *      which its fork() takes. If fork() fails with EAGAIN in the handler, the main thread signals
 *      the thread again, until the handler forks a child.
 *   4. A thread duplicates and closes a descriptor back to back, which keeps the descriptor cache
 *      busy. The main thread forks children that duplicate and close a descriptor, as a child
 *      does with dup2() and close() before it calls execv(). fork() fails with EAGAIN while a
 *      reply to the thread waits in the mailbox of the process, so the cases retry it.
 *   5. A thread creates, uses, and destroys a mutex, a condition variable, a read-write lock, a
 *      key of thread-specific data, and a cleanup handler back to back, which keeps the registries
 *      of the threads library busy. The main thread forks children that do the same once.
 *   6. A thread opens a shared library, looks up a symbol and its object, and closes the library
 *      back to back, which keeps the locks of the dynamic loader busy. The main thread forks
 *      children that do the same once.
 *   7. A thread fills buffers with getentropy() back to back, which keeps the state of its
 *      generator busy. The main thread forks children that fill a buffer.
 *   8. A thread fills buffers with getentropy() and locks a mutex back to back, and the main
 *      thread sends it signals whose handler forks a child, as in case 3. The handler must not run
 *      while its thread holds the lock of the generator or of the registry of mutexes.
 *   9. A thread unmaps the 4 MiB tail of a mapping, with munmap() and mremap() in turn, and grows
 *      the mapping back over it in place, back to back. Both unmap the tail with the lock of the
 *      mapped segments released, one kernel call per page, so a child may be duplicated while
 *      the tail is half unmapped. The main thread forks children that grow the mapping back over
 *      its tail, which needs all the pages and addresses of the tail, and write to each page.
 *
 * Every wait is bounded, so that a regression fails instead of hanging: children are polled with
 * waitpid(WNOHANG) until a deadline and killed if they hang, and alarm() bounds the whole run. The
 * cases run in turn, those whose signal handlers fork last, and the program exits with the status
 * of the first failure, whose tens tell the case and whose units tell the kind of failure.
 */

#include <dlfcn.h>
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

/* Length of the part of the mapping of case 9 that stays mapped while its tail is unmapped. */
#define HEAD_LENGTH PAGE_LENGTH

/* Number of children that a case forks, or of signals that it sends. */
#define ROUNDS 32

/* How long a child, a signal handler, or a busy thread may take to make progress. */
#define DEADLINE_NS (10LL * NANOSECONDS_PER_SECOND)

/* How long fork() may keep failing with EAGAIN before a case gives up. */
#define FORK_RETRY_DEADLINE_NS (30LL * NANOSECONDS_PER_SECOND)

/* How long the whole run may take. */
#define WATCHDOG_SECONDS 300

/* Kinds of failure, which ten times the number of the case is added to. */
#define FAILURE_SETUP 1 /* A setup step failed. */
#define FAILURE_FORK 2  /* fork() failed. */
#define FAILURE_HUNG 3  /* A child, a signal handler, or a busy thread missed its deadline. */
#define FAILURE_CHILD 4 /* A child failed. */

/* Exit status of the run when the watchdog expires. */
#define STATUS_WATCHDOG 99

/* Exit statuses of a child that fails. */
#define CHILD_MMAP_FAILED 1           /* mmap() failed. */
#define CHILD_THREAD_FAILED 2         /* pthread_create() or pthread_join() failed. */
#define CHILD_DESCRIPTOR_FAILED 3     /* dup() or close() failed. */
#define CHILD_THREAD_OBJECTS_FAILED 4 /* An operation of the threads library failed. */
#define CHILD_LIBRARY_FAILED 5        /* dlopen(), dlsym(), dladdr() or dlclose() failed. */
#define CHILD_ENTROPY_FAILED 6        /* getentropy() failed. */
#define CHILD_MUNMAP_FAILED 7         /* munmap() failed. */
#define CHILD_MREMAP_FAILED 8         /* mremap() could not grow a mapping in place. */

/* Shared library that case 6 opens, and a symbol that it defines. */
#define LIBRARY_PATH "lib/libmul.so"
#define LIBRARY_SYMBOL "add"

/* Number of random bytes that the operation of case 7 requests. */
#define ENTROPY_LENGTH 256

/* Number of the case that runs. */
static volatile sig_atomic_t current_case;

/* Asks the busy thread to stop. */
static atomic_int stop_busy_thread;

/* Number of iterations that the busy thread completed. */
static atomic_uint busy_iterations;

/* Whether an operation of the busy thread failed. */
static atomic_int busy_thread_failed;

/* Operation that the busy thread of cases 4 to 8 runs back to back. */
static int (*busy_operation)(void);

/* Mutex that the busy thread of case 8 locks. */
static pthread_mutex_t busy_mutex = PTHREAD_MUTEX_INITIALIZER;

/* Number of signals that the handler of cases 3 and 8 served. */
static atomic_uint signals_handled;

/* First failure that the handler of cases 3 and 8 met, or zero. */
static atomic_int handler_failure;

/* Number of children that the handler forked. */
static atomic_uint forks_done;

/* Mapping of case 9, whose tail the busy thread unmaps and maps again. */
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

/*
 * Ends the run at once, because a thread of the parent hangs, so that no other case can run. It
 * writes nothing, because the hung thread may hold the descriptor cache, which write() takes.
 */
static void abort_run(int failure)
{
    int status = (10 * current_case) + failure;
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

/* Ends the run once the watchdog expires, without writing anything, as abort_run() does. */
static void expire(int signum)
{
    (void)signum;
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
 * Unmaps the tail of the mapping of case 9, if the child has it, grows the mapping back over it in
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

/* Duplicates and closes a descriptor, which takes the descriptor cache. */
static int duplicate_descriptor(void)
{
    int fd = dup(STDOUT_FILENO);
    return (((fd < 0) || (close(fd) != 0)) ? CHILD_DESCRIPTOR_FAILED : 0);
}

/* Cleanup handler that does nothing. */
static void ignore(void *argument)
{
    (void)argument;
}

/* Creates, uses, and destroys objects of the threads library, which takes its registries. */
static int use_thread_objects(void)
{
    pthread_mutex_t mutex;
    pthread_cond_t cond;
    pthread_rwlock_t rwlock;
    pthread_key_t key;
    int value = 0;
    if ((pthread_mutex_init(&mutex, NULL) != 0) || (pthread_mutex_lock(&mutex) != 0) ||
        (pthread_mutex_unlock(&mutex) != 0) || (pthread_mutex_destroy(&mutex) != 0) ||
        (pthread_cond_init(&cond, NULL) != 0) || (pthread_cond_signal(&cond) != 0) ||
        (pthread_cond_destroy(&cond) != 0) || (pthread_rwlock_init(&rwlock, NULL) != 0) ||
        (pthread_rwlock_rdlock(&rwlock) != 0) || (pthread_rwlock_unlock(&rwlock) != 0) ||
        (pthread_rwlock_destroy(&rwlock) != 0) || (pthread_key_create(&key, NULL) != 0)) {
        return (CHILD_THREAD_OBJECTS_FAILED);
    }
    int stored = (pthread_setspecific(key, &value) == 0) && (pthread_getspecific(key) == &value);
    if ((pthread_key_delete(key) != 0) || !stored) {
        return (CHILD_THREAD_OBJECTS_FAILED);
    }
    _pthread_cleanup_push(ignore, NULL);
    _pthread_cleanup_pop(0);
    return (0);
}

/* Opens the shared library, looks up a symbol and its object, and closes the library. */
static int use_library(void)
{
    void *handle = dlopen(LIBRARY_PATH, RTLD_NOW);
    if (handle == NULL) {
        return (CHILD_LIBRARY_FAILED);
    }
    Dl_info_t info;
    void *symbol = dlsym(handle, LIBRARY_SYMBOL);
    int failed = (symbol == NULL) || (dladdr(symbol, &info) != 0);
    return (((dlclose(handle) != 0) || failed) ? CHILD_LIBRARY_FAILED : 0);
}

/* Fills a buffer with random bytes, which takes the state of the generator of getentropy(). */
static int fill_entropy(void)
{
    unsigned char buffer[ENTROPY_LENGTH];
    return ((getentropy(buffer, sizeof(buffer)) != 0) ? CHILD_ENTROPY_FAILED : 0);
}

/* Fills a buffer with random bytes, and locks and unlocks a mutex. */
static int fill_entropy_and_lock(void)
{
    if ((pthread_mutex_lock(&busy_mutex) != 0) || (pthread_mutex_unlock(&busy_mutex) != 0)) {
        return (CHILD_THREAD_OBJECTS_FAILED);
    }
    return (fill_entropy());
}

/* Runs the busy operation back to back, which keeps the locks that it takes busy. */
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
        abort_run(atomic_load(&busy_thread_failed) ? FAILURE_SETUP : FAILURE_HUNG);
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

/*
 * Forks, and retries while fork() fails with EAGAIN, until a deadline. The kernel does not duplicate
 * a process whose mailbox holds a message that a thread did not receive yet, such as the reply to a
 * descriptor operation of a busy thread.
 */
static pid_t fork_retrying(unsigned int *retries)
{
    long long deadline = now_ns() + FORK_RETRY_DEADLINE_NS;
    pid_t pid;
    while (((pid = fork()) < 0) && (errno == EAGAIN) && (now_ns() < deadline)) {
        (*retries)++;
        pause_briefly();
    }
    return (pid);
}

/* Forks children that run a routine while the busy thread runs, and reports the fork() latency. */
static int fork_children(int (*routine)(void))
{
    long long minimum = LLONG_MAX;
    long long maximum = 0;
    long long total = 0;
    unsigned int retries = 0;
    for (int round = 0; round < ROUNDS; round++) {
        long long start = now_ns();
        pid_t pid = fork_retrying(&retries);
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

    report("fork() latency: min=%lld us, avg=%lld us, max=%lld us (rounds=%d, retries=%u, busy "
           "iterations=%u)\n",
           minimum / NANOSECONDS_PER_MICROSECOND, (total / ROUNDS) / NANOSECONDS_PER_MICROSECOND,
           maximum / NANOSECONDS_PER_MICROSECOND, ROUNDS, retries, atomic_load(&busy_iterations));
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

/* Forks children that run an operation while a thread runs it back to back. */
static int fork_while_busy(int (*operation)(void))
{
    pthread_t thread;
    busy_operation = operation;
    int failure = start_busy_thread(&thread, churn, NULL);
    if (failure != 0) {
        return (failure);
    }
    failure = fork_children(operation);
    int stopped = stop_busy_thread_and_join(thread);
    return ((failure != 0) ? failure : stopped);
}

/* Case 4: forks children that duplicate a descriptor while a thread duplicates descriptors. */
static int test_descriptor_cache(void)
{
    return (fork_while_busy(duplicate_descriptor));
}

/* Case 5: forks children that use objects of the threads library while a thread uses others. */
static int test_thread_objects(void)
{
    return (fork_while_busy(use_thread_objects));
}

/*
 * Case 6: forks children that use a shared library while a thread uses it. The library stays open
 * meanwhile, so that its constructors ran before the first fork.
 */
static int test_dynamic_loader(void)
{
    void *handle = dlopen(LIBRARY_PATH, RTLD_NOW);
    if (handle == NULL) {
        report("dlopen() failed (path=%s)\n", LIBRARY_PATH);
        return (FAILURE_SETUP);
    }
    int failure = fork_while_busy(use_library);
    if ((dlclose(handle) != 0) && (failure == 0)) {
        report("dlclose() failed\n");
        failure = FAILURE_SETUP;
    }
    return (failure);
}

/* Case 7: forks children that call getentropy() while a thread calls it. */
static int test_entropy(void)
{
    return (fork_while_busy(fill_entropy));
}

/* Case 9: forks children that grow a mapping back over its tail while a thread unmaps the tail. */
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

/* Forks a child that exits at once, and waits for it. Handles the signals of cases 3 and 8. */
static void fork_in_handler(int signum)
{
    (void)signum;
    int saved_errno = errno;
    pid_t pid = fork();
    if (pid == 0) {
        _exit(0);
    }
    if (pid < 0) {
        /* The main thread signals the thread again if the process cannot be duplicated now. */
        if (errno != EAGAIN) {
            atomic_store(&handler_failure, FAILURE_FORK);
        }
    } else {
        int status = 0;
        pid_t reaped;
        do {
            reaped = waitpid(pid, &status, 0);
        } while ((reaped < 0) && (errno == EINTR));
        if ((reaped != pid) || !WIFEXITED(status) || (WEXITSTATUS(status) != 0)) {
            atomic_store(&handler_failure, FAILURE_CHILD);
        }
        atomic_fetch_add(&forks_done, 1);
    }
    atomic_fetch_add(&signals_handled, 1);
    errno = saved_errno;
}

/*
 * Signals the busy thread, once it went back to its loop, until the handler forks a child. fork()
 * fails with EAGAIN in a handler that interrupted its thread at a point where the process cannot be
 * duplicated, such as while a reply to the thread waits in the mailbox of the process. Returns
 * zero, or the failure that the handler met.
 */
static int signal_until_forked(pthread_t thread, unsigned int round)
{
    unsigned int forked = atomic_load(&forks_done);
    long long deadline = now_ns() + DEADLINE_NS;
    while (atomic_load(&forks_done) == forked) {
        if (now_ns() >= deadline) {
            report("fork() in the handler kept failing with EAGAIN (round=%u)\n", round);
            return (FAILURE_FORK);
        }
        /* Let the thread go back to its loop, so that the signal interrupts it there. */
        if (wait_for_count(&busy_iterations, atomic_load(&busy_iterations)) != 0) {
            abort_run(FAILURE_HUNG);
        }
        unsigned int handled = atomic_load(&signals_handled);
        if (pthread_kill(thread, SIGUSR1) != 0) {
            report("pthread_kill() failed (round=%u)\n", round);
            return (FAILURE_SETUP);
        }
        if (wait_for_count(&signals_handled, handled) != 0) {
            abort_run(FAILURE_HUNG);
        }
        int failure = atomic_load(&handler_failure);
        if (failure != 0) {
            return (failure);
        }
    }
    return (0);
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
        failure = signal_until_forked(thread, round);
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

/*
 * Case 8: a signal handler forks while its thread fills buffers with getentropy() and locks a
 * mutex. If the handler hangs, its thread keeps the locks of fork(), so the run is aborted.
 */
static int test_fork_in_handler_registries(void)
{
    struct sigaction action = {0};
    action.sa_handler = fork_in_handler;
    if ((sigemptyset(&action.sa_mask) != 0) || (sigaction(SIGUSR1, &action, NULL) != 0)) {
        report("sigaction() failed (errno=%d)\n", errno);
        return (FAILURE_SETUP);
    }

    pthread_t thread;
    busy_operation = fill_entropy_and_lock;
    int failure = start_busy_thread(&thread, churn, NULL);
    if (failure != 0) {
        return (failure);
    }
    atomic_store(&signals_handled, 0);
    atomic_store(&handler_failure, 0);
    for (unsigned int round = 0; (round < ROUNDS) && (failure == 0); round++) {
        failure = signal_until_forked(thread, round);
    }
    if (failure != 0) {
        report("handler failed\n");
    }

    int stopped = stop_busy_thread_and_join(thread);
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
    status = run_case(4, "descriptor cache", test_descriptor_cache, status);
    status = run_case(5, "thread objects", test_thread_objects, status);
    status = run_case(6, "dynamic loader", test_dynamic_loader, status);
    status = run_case(7, "getentropy", test_entropy, status);
    status = run_case(9, "unmapping", test_unmapping, status);
    /* Run last: a handler that hangs keeps the locks of fork(), so it aborts the run. */
    status = run_case(3, "fork in signal handler", test_fork_in_handler, status);
    status = run_case(8, "fork in signal handler, registries", test_fork_in_handler_registries,
                      status);

    (void)alarm(0);
    if (status != 0) {
        report("FAILED (status=%d)\n", status);
        _exit(status);
    }
    report("ok\n");
    return (0);
}
