/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

/*
 * Regression tests: fork() must not hand a child a lock that another thread of the parent holds,
 * nor memory that another thread of the parent is mapping or unmapping.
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
 *   7. A thread fills buffers with getentropy() back to back, and the main thread forks children
 *      that fill a buffer. The kernel serves getentropy(), which takes no lock of the library.
 *   8. A thread fills buffers with getentropy() and locks a mutex back to back, and the main
 *      thread sends it signals whose handler forks a child, as in case 3. The handler must not run
 *      while its thread holds the lock of the registry of mutexes.
 *   9. A thread unmaps the 4 MiB tail of a mapping, with munmap() and mremap() in turn, and grows
 *      the mapping back over it in place, back to back. Both unmap the tail with the lock of the
 *      mapped segments released, one kernel call per page, so a child may be duplicated while
 *      the tail is half unmapped. The main thread forks children that grow the mapping back over
 *      its tail, which needs all the pages and addresses of the tail, and write to each page.
 *  10. A thread looks up, sets, and removes environment variables back to back, in an environment
 *      that holds many variables, which keeps the locks of the environment busy. The main thread
 *      forks children that do the same once, as a child reads the environment before execv().
 *  11. A thread registers a C++ destructor with __cxa_atexit() and runs it with __cxa_finalize()
 *      back to back, next to many other registrations, which keeps the registry of the handlers of
 *      atexit() busy. The main thread forks children that do the same once and call exit(), which
 *      runs the handlers that they inherited.
 *  12. A thread fails to open a library with an invalid mode and takes the error with dlerror()
 *      back to back, which keeps the state of dlerror() busy. The main thread forks children that
 *      do the same once.
 *  13. A thread runs the operations of cases 10 and 11 and takes the state of dlerror() back to
 *      back, and the main thread sends it signals whose handler forks a child, as in case 3. The
 *      handler must not run while its thread holds a lock of the environment, of the registry of
 *      atexit(), or of dlerror().
 *  14. A thread maps and unmaps 4 MiB with mmap() and munmap() back to back. mmap() maps the pages
 *      of the range that it reserved with the lock of the mapped segments released, and adds the
 *      new segment afterwards, so a child may be duplicated in between. The main thread forks
 *      children that unmap the range of the thread, if they have it, and map 4 MiB, which must get
 *      the same range, as the address space allocator hands it out again once it is free, and
 *      write to each page.
 *  15. A thread loads and unloads a shared library back to back. dlclose() unmaps the segments of
 *      the library and releases its range with the locks of the dynamic loader released, once it
 *      removed the library from the loaded ones, so a child may be duplicated in between. The main
 *      thread forks children that load a copy of the library under another name, which must get
 *      the range of the library, unless the child has the library loaded. The loader keeps no
 *      descriptor of a library, and opens its file close-on-fork, so each child must first get from
 *      dup() the lowest descriptor that was free before the thread started, whether it has the
 *      library loaded or not.
 *  16. The main thread creates and joins threads with 16 MiB stacks, and another thread forks
 *      children while the main thread is inside pthread_create(), which reserves and maps the
 *      stack of a thread before it registers the thread. On a single processor, the thread that
 *      forks runs then only if the main thread is preempted there, so the main thread uses up its
 *      time slice, which the thread that forks measures, before it creates each thread. Each child
 *      creates a thread with the same attributes, whose stack must get the range of the stacks of
 *      the main thread, as the address space allocator hands it out again once it is free. Only
 *      the thread that forks keeps its stack in a child, and the main thread has no stack of the
 *      registry of threads, so a child releases no other stack than the one of the thread of the
 *      main thread.
 *  17. As case 14, with shared mappings, whose pages the children share instead of copying them on
 *      write. A child duplicated while mmap() maps the range shares the pages that are mapped by
 *      then, and must unmap them, which leaves them mapped in the parent, and release the range.
 *  18. A thread opens a shared library by a bare name and closes it back to back, and the main
 *      thread sends it signals whose handler forks a child. The loader resolves the name by opening
 *      and closing files, which the child does not inherit, as they are close-on-fork, and blocks
 *      the signals while one is open. The child duplicates a descriptor, which may get the number
 *      of one of them, and goes on with what the thread was doing: the descriptor must still be
 *      open once the library is open.
 *  19. A thread loads and unloads back to back a shared library whose destructor the main thread
 *      holds, and the main thread forks a child while the destructor runs, inside dlclose(),
 *      before dlclose() removed the library from the loaded ones. The destructor tells when it
 *      runs, so the fork does not depend on the scheduler preempting the thread there. The thread
 *      does not exist in a child, so the child must get the library as it was before the call,
 *      loaded and open once: each child opens it once more and closes it twice, which must unload
 *      it. Loading the library again must then get its range, as every page and address of the
 *      range must be free.
 *  20. As case 19, but the main thread sends the thread a signal while it runs the destructor,
 *      whose handler forks a child. The thread that forks goes on with the call in the child, which
 *      must unload the library, as in the parent: loading it again must then get its range.
 *
 * Every wait is bounded, so that a regression fails instead of hanging: children are polled with
 * waitpid(WNOHANG) until a deadline and killed if they hang, and alarm() fires if a case goes too
 * long without starting a round, so that a case that progresses slowly, on a slow host, does not
 * fail. The cases run in turn, those whose signal handlers fork last, and the program exits with
 * the status of the first failure, whose tens tell the case and whose units tell the kind of
 * failure.
 *
 * Given an argument <part>/<parts>, the program runs only the cases whose number is congruent to
 * <part> modulo <parts>, so that the test runner can run the cases in parts, which each end well
 * within the time that the runner gives an attempt. Without an argument, it runs every case. A part
 * without any case fails, as it would test nothing.
 */

#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <pthread.h>
#include <semaphore.h>
#include <signal.h>
#include <stdarg.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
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

/* How long the thread that forks in case 16 waits for the main thread to create a thread. */
#define CREATION_WAIT_NS (2LL * NANOSECONDS_PER_SECOND)

/*
 * Length of the stacks of case 16. Mapping them takes the main thread longer than a tick of the
 * clock, so that the tick that ends its time slice comes while it maps the stack.
 */
#define STACK_LENGTH (16u * 1024u * 1024u)

/* Time slice that case 16 assumes until it measured one, in milliseconds. */
#define TIME_SLICE_MAX_MS 200LL

/* Phases of the main thread of case 16, which the thread that forks reads once it runs. */
#define PHASE_IDLE 0     /* The main thread neither uses up its time slice nor creates a thread. */
#define PHASE_SPINNING 1 /* The main thread uses up its time slice. */
#define PHASE_CREATING 2 /* The main thread is inside pthread_create(). */

/*
 * How long a case may go without starting a round, in which it forks a child or has a signal
 * handler fork one, or without ending after its last round. The deadlines of the waits of a round
 * add up to at most CREATION_WAIT_NS + FORK_RETRY_DEADLINE_NS + DEADLINE_NS, when case 16 waits for
 * the moment to fork, retries fork(), and waits for the child, so a case that makes no progress for
 * longer hangs in a wait that no deadline bounds, such as pthread_join() or sem_wait(). As the
 * bound applies to a round, it holds however many rounds a case has: case 16 may wait
 * CREATION_WAIT_NS before each of its ROUNDS forks, more than a minute in all.
 */
#define ROUND_WATCHDOG_SECONDS 60

/* The watchdog must outlast the deadlines of a round, so that it expires only if the case hangs. */
_Static_assert((ROUND_WATCHDOG_SECONDS * NANOSECONDS_PER_SECOND) >
                   (CREATION_WAIT_NS + FORK_RETRY_DEADLINE_NS + DEADLINE_NS),
               "the watchdog expires before the deadlines of a round");

/* Kinds of failure, which ten times the number of the case is added to. */
#define FAILURE_SETUP 1    /* A setup step failed. */
#define FAILURE_FORK 2     /* fork() failed. */
#define FAILURE_HUNG 3     /* A child, a signal handler, or a busy thread missed its deadline. */
#define FAILURE_CHILD 4    /* A child failed. */
#define FAILURE_WATCHDOG 5 /* The case made no progress for ROUND_WATCHDOG_SECONDS. */

/* Exit statuses of a child that fails. */
#define CHILD_MMAP_FAILED 1           /* mmap() failed. */
#define CHILD_THREAD_FAILED 2         /* pthread_create() or pthread_join() failed. */
#define CHILD_DESCRIPTOR_FAILED 3     /* dup() or close() failed. */
#define CHILD_THREAD_OBJECTS_FAILED 4 /* An operation of the threads library failed. */
#define CHILD_LIBRARY_FAILED 5        /* dlopen(), dlsym(), dladdr() or dlclose() failed. */
#define CHILD_ENTROPY_FAILED 6        /* getentropy() failed. */
#define CHILD_MUNMAP_FAILED 7         /* munmap() failed. */
#define CHILD_MREMAP_FAILED 8         /* mremap() could not grow a mapping in place. */
#define CHILD_ENVIRONMENT_FAILED 9    /* setenv(), getenv() or unsetenv() failed. */
#define CHILD_ATEXIT_FAILED 10        /* __cxa_atexit() failed. */
#define CHILD_DLERROR_FAILED 11       /* dlerror() did not report a failed dlopen(). */
#define CHILD_RANGE_TAKEN 12          /* A range that the busy thread maps or unloads was taken. */
#define CHILD_STACK_MOVED 13          /* A thread did not get the range of the stacks of case 16. */
#define CHILD_DESCRIPTOR_LEAKED 14    /* A child of case 15 inherited a descriptor of the loader. */
#define CHILD_DESCRIPTOR_CLOSED 15    /* The loader closed a descriptor of a child of case 18. */
#define CHILD_LIBRARY_PINNED 16       /* A child of case 19 or 20 kept the library loaded. */

/* Shared library that cases 6 and 15 open, and a symbol that it defines. */
#define LIBRARY_PATH "lib/libmul.so"
#define LIBRARY_SYMBOL "add"

/* Bare name of the shared library, which case 18 opens, and which the loader resolves. */
#define LIBRARY_NAME "libmul.so"

/* Copy of the shared library under another name, which the children of case 15 open. */
#define LIBRARY_COPY_PATH "lib/libmul-pie.so"

/*
 * Shared library whose destructor the main thread can hold, which cases 19 and 20 open, and its
 * function that attaches the gate of the destructor (see libs/slowdtor.c).
 */
#define SLOW_LIBRARY_PATH "lib/libslowdtor.so"
#define SLOW_LIBRARY_SYMBOL "slow_destructor_attach"

/* Error of dlopen() in a child of a thread that was running the constructors of the library. */
#define CONSTRUCTORS_INTERRUPTED "constructors interrupted by fork()"

/* Number of random bytes that the operation of case 7 requests. */
#define ENTROPY_LENGTH 256

/* Number of variables that case 10 adds to the environment, so that each operation scans them. */
#define ENVIRONMENT_VARIABLES 256

/* Variable that the operation of case 10 sets, reads, and removes. */
#define BUSY_VARIABLE "FORK_LOCKS_BUSY"

/* Variable that the operation of case 10 looks up, and that is never set. */
#define MISSING_VARIABLE "FORK_LOCKS_MISSING"

/* Number of destructors that case 11 registers beforehand, so that each finalization scans them. */
#define ATEXIT_FILLERS 16

/* Registers a destructor to run at exit, or once its shared object is finalized. */
extern int __cxa_atexit(void (*destructor)(void *), void *argument, void *dso_handle);

/* Runs the destructors registered for a shared object, or all of them if it is null. */
extern void __cxa_finalize(void *dso_handle);

/* Number of the case that runs. */
static volatile sig_atomic_t current_case;

/* Part of the cases that the program runs, among part_count parts (see select_part()). */
static int selected_part = 1;
static int part_count = 1;

/* Number of cases of the part that ran. */
static int cases_run;

/* Asks the busy thread to stop. */
static atomic_int stop_busy_thread;

/* Number of iterations that the busy thread completed. */
static atomic_uint busy_iterations;

/* Whether an operation of the busy thread failed. */
static atomic_int busy_thread_failed;

/* Operation that the busy thread of cases 4 to 8 and 10 to 13 runs back to back. */
static int (*busy_operation)(void);

/* Mutex that the busy thread of case 8 locks. */
static pthread_mutex_t busy_mutex = PTHREAD_MUTEX_INITIALIZER;

/* Objects whose addresses identify the destructors that case 11 registers, as DSO handles do. */
static char filler_object;
static char busy_object;

/* Number of signals that the handler of cases 3, 8 and 13 served. */
static atomic_uint signals_handled;

/* First failure that the handler of cases 3, 8 and 13 met, or zero. */
static atomic_int handler_failure;

/* Number of children that the handler forked. */
static atomic_uint forks_done;

/* Mapping of case 9, whose tail the busy thread unmaps and maps again. */
static unsigned char *regrown_region;

/* Range that the busy thread of cases 14 and 17 maps and unmaps, once it settled. */
static atomic_uintptr_t mapped_range;

/* Kind of the mappings of cases 14 and 17, and of their children: MAP_PRIVATE or MAP_SHARED. */
static int mapping_kind = MAP_PRIVATE;

/* Base address of the library that the busy thread of case 15 loads, once it settled. */
static atomic_uintptr_t library_base;

/*
 * Address of the symbol of the library that the busy thread of cases 15, 19 and 20 loads, once it
 * settled.
 */
static atomic_uintptr_t library_symbol;

/* Gate of the destructor of the library of cases 19 and 20, as libs/slowdtor.c declares it. */
struct slow_destructor_gate {
    atomic_int entered; /* Set by the destructor while it runs. */
    atomic_int held;    /* Set by the main thread to hold the destructor. */
    atomic_int expired; /* Set by the destructor if it stopped waiting while held. */
};

/* Gate that the busy thread of cases 19 and 20 attaches to the library each time it loads it. */
static struct slow_destructor_gate destructor_gate;

/*
 * Number of iterations that the busy thread of cases 19 and 20 had completed when the main thread
 * last released the destructor of the library.
 */
static unsigned int destructor_released_at;

/* Lowest descriptor that was free before the busy thread of case 15 started. */
static int free_descriptor;

/* Whether the process is a child that the signal handler of case 18 or 20 forked. */
static atomic_int forked_by_handler;

/* Descriptor that the signal handler of case 18 or 20 duplicated in a child, or -1. */
static int handler_descriptor = -1;

/* Attributes of the threads of case 16, whose stacks are STACK_LENGTH bytes long. */
static pthread_attr_t stack_attributes;

/* Address of a local variable of the last thread of case 16, which lies in its stack. */
static atomic_uintptr_t stack_address;

/* Address that the threads of the main thread of case 16 publish, once their stacks settled. */
static atomic_uintptr_t settled_stack_address;

/* Phase of the main thread of case 16. */
static atomic_int creation_phase;

/* Time at which the main thread of case 16 started to use up its time slice, in milliseconds. */
static atomic_llong spin_start_ms;

/* Time slice of the main thread of case 16, in milliseconds, as the thread that forks measured it. */
static atomic_llong time_slice_ms;

/* Posted by the thread that forks in case 16 once it waits for the main thread to create a thread. */
static sem_t forker_waiting;

/* Posted by the main thread of case 16 once it uses up its time slice before creating a thread. */
static sem_t spin_started;

/* Number of children of case 16 forked while the main thread was inside pthread_create(). */
static atomic_uint forks_during_creation;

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

/* Returns the time of the monotonic clock, in milliseconds. */
static long long now_ms(void)
{
    return (now_ns() / NANOSECONDS_PER_MILLISECOND);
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

/* Ends the run once the watchdog of the case that runs expires. */
static void expire(int signum)
{
    (void)signum;
    abort_run(FAILURE_WATCHDOG);
}

/* Arms the watchdog of the case that runs, or arms it again once the case made progress. */
static void arm_watchdog(void)
{
    (void)alarm(ROUND_WATCHDOG_SECONDS);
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

/*
 * Unmaps the range that the busy thread of cases 14 and 17 maps, if the child has it, and maps as
 * much, which must get the same range, as every page and address of the range must be free. Writes
 * to each page. Runs in a child.
 */
static int remap_range(void)
{
    unsigned char *range = (unsigned char *)atomic_load(&mapped_range);
    if (munmap(range, REGION_LENGTH) != 0) {
        return (CHILD_MUNMAP_FAILED);
    }
    unsigned char *remapped =
        mmap(NULL, REGION_LENGTH, PROT_READ | PROT_WRITE, mapping_kind | MAP_ANONYMOUS, -1, 0);
    if (remapped == MAP_FAILED) {
        return (CHILD_MMAP_FAILED);
    }
    if (remapped != range) {
        return (CHILD_RANGE_TAKEN);
    }
    for (size_t offset = 0; offset < REGION_LENGTH; offset += PAGE_LENGTH) {
        remapped[offset] = 1;
    }
    return (0);
}

/* Returns the lowest free descriptor, which dup() returns, or -1 if dup() or close() fail. */
static int lowest_free_descriptor(void)
{
    int fd = dup(STDOUT_FILENO);
    return (((fd < 0) || (close(fd) != 0)) ? -1 : fd);
}

/*
 * Checks that the child has the descriptors that the parent had before the busy thread of case 15
 * started, and opens a copy of the library that the thread loads and unloads, which must get the
 * range of the library, as every page and address of the range must be free, unless the child has
 * the library loaded. Runs in a child.
 */
static int load_library_copy(void)
{
    int fd = lowest_free_descriptor();
    if (fd < 0) {
        return (CHILD_DESCRIPTOR_FAILED);
    }
    if (fd != free_descriptor) {
        return (CHILD_DESCRIPTOR_LEAKED);
    }
    void *handle = dlopen(LIBRARY_COPY_PATH, RTLD_NOW);
    if (handle == NULL) {
        return (CHILD_LIBRARY_FAILED);
    }
    Dl_info_t info;
    void *symbol = dlsym(handle, LIBRARY_SYMBOL);
    int failure = ((symbol == NULL) || (dladdr(symbol, &info) != 0)) ? CHILD_LIBRARY_FAILED : 0;
    if ((failure == 0) && ((uintptr_t)info.dli_fbase != atomic_load(&library_base)) &&
        (dladdr((void *)atomic_load(&library_symbol), &info) != 0)) {
        failure = CHILD_RANGE_TAKEN;
    }
    if ((dlclose(handle) != 0) && (failure == 0)) {
        failure = CHILD_LIBRARY_FAILED;
    }
    return (failure);
}

/*
 * Checks that the library that the busy thread of cases 19 and 20 loads and unloads is unloaded,
 * and that loading it again gets its range, as every page and address of the range must be free.
 * Runs in a child, which exits with the library loaded, so that its destructor does not run once
 * more.
 */
static int check_slow_library_unloaded(void)
{
    Dl_info_t info;
    void *symbol = (void *)atomic_load(&library_symbol);
    if (dladdr(symbol, &info) == 0) {
        return (CHILD_LIBRARY_PINNED);
    }
    void *handle = dlopen(SLOW_LIBRARY_PATH, RTLD_NOW);
    if (handle == NULL) {
        return (CHILD_LIBRARY_FAILED);
    }
    return ((dlsym(handle, SLOW_LIBRARY_SYMBOL) == symbol) ? 0 : CHILD_RANGE_TAKEN);
}

/*
 * Unloads the library that the busy thread of case 19 loads and unloads, if the child has it
 * loaded: the child must have the library as it was before the thread called dlclose(), open once,
 * so that opening it once more and closing it twice unloads it. The gate of the destructor, which
 * the main thread held when it forked, is released first, so that the destructor does not wait in
 * the child. Runs in a child.
 */
static int unload_slow_library(void)
{
    atomic_store(&destructor_gate.held, 0);
    Dl_info_t info;
    if (dladdr((void *)atomic_load(&library_symbol), &info) == 0) {
        void *handle = dlopen(SLOW_LIBRARY_PATH, RTLD_NOW);
        if (handle == NULL) {
            /* The thread was running the constructors of the library, which no thread finishes. */
            const char *error = dlerror();
            return (((error != NULL) && (strcmp(error, CONSTRUCTORS_INTERRUPTED) == 0))
                        ? 0
                        : CHILD_LIBRARY_FAILED);
        }
        if ((dlclose(handle) != 0) || (dlclose(handle) != 0)) {
            return (CHILD_LIBRARY_FAILED);
        }
    }
    return (check_slow_library_unloaded());
}

/* Start routine of the threads of case 16, which publishes the address of a local variable. */
static void *publish_stack_address(void *argument)
{
    (void)argument;
    volatile unsigned char marker = 0;
    atomic_store(&stack_address, (uintptr_t)&marker);
    return (NULL);
}

/*
 * Creates and joins a thread with the attributes of case 16, and records the time that the calling
 * thread spends in pthread_create() as its phase. Returns the address that the thread published,
 * which lies in its stack, or zero if the thread could not be created or joined.
 */
static uintptr_t create_stack_thread(void)
{
    pthread_t thread;
    atomic_store(&stack_address, 0);
    atomic_store(&creation_phase, PHASE_CREATING);
    int created = pthread_create(&thread, &stack_attributes, publish_stack_address, NULL);
    atomic_store(&creation_phase, PHASE_IDLE);
    if ((created != 0) || (pthread_join(thread, NULL) != 0)) {
        return (0);
    }
    return (atomic_load(&stack_address));
}

/*
 * Creates and joins a thread with the attributes of case 16, whose stack must get the range of the
 * stacks of the threads of the main thread, as every page and address of the range must be free.
 * Runs in a child.
 */
static int create_thread_on_settled_stack(void)
{
    uintptr_t address = create_stack_thread();
    if (address == 0) {
        return (CHILD_THREAD_FAILED);
    }
    return ((address == atomic_load(&settled_stack_address)) ? 0 : CHILD_STACK_MOVED);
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

/*
 * Maps and unmaps a range back to back. From the second mapping on, which settles the range, the
 * allocator hands out the same range each time, as it is the only range that the process maps and
 * unmaps: the first mapping may lower the end of the allocated space when it is unmapped.
 */
static void *map_and_unmap(void *argument)
{
    (void)argument;
    for (unsigned int iteration = 0; !atomic_load(&stop_busy_thread); iteration++) {
        unsigned char *range =
            mmap(NULL, REGION_LENGTH, PROT_READ | PROT_WRITE, mapping_kind | MAP_ANONYMOUS, -1, 0);
        if (range == MAP_FAILED) {
            atomic_store(&busy_thread_failed, 1);
            break;
        }
        if (iteration == 1) {
            atomic_store(&mapped_range, (uintptr_t)range);
        }
        int moved = (iteration > 1) && ((uintptr_t)range != atomic_load(&mapped_range));
        if (moved) {
            report("the range moved (iteration=%u, range=%p)\n", iteration, (void *)range);
        }
        if ((munmap(range, REGION_LENGTH) != 0) || moved) {
            atomic_store(&busy_thread_failed, 1);
            break;
        }
        atomic_fetch_add(&busy_iterations, 1);
    }
    return (NULL);
}

/* Loads and unloads the shared library back to back. The library settles as in map_and_unmap(). */
static void *load_and_unload(void *argument)
{
    (void)argument;
    for (unsigned int iteration = 0; !atomic_load(&stop_busy_thread); iteration++) {
        void *handle = dlopen(LIBRARY_PATH, RTLD_NOW);
        if (handle == NULL) {
            atomic_store(&busy_thread_failed, 1);
            break;
        }
        Dl_info_t info;
        void *symbol = dlsym(handle, LIBRARY_SYMBOL);
        int failed = (symbol == NULL) || (dladdr(symbol, &info) != 0);
        if (!failed && (iteration == 1)) {
            atomic_store(&library_base, (uintptr_t)info.dli_fbase);
            atomic_store(&library_symbol, (uintptr_t)symbol);
        }
        int moved = !failed && (iteration > 1) &&
                    ((uintptr_t)symbol != atomic_load(&library_symbol));
        if (moved) {
            report("the library moved (iteration=%u, symbol=%p)\n", iteration, symbol);
        }
        if ((dlclose(handle) != 0) || failed || moved) {
            atomic_store(&busy_thread_failed, 1);
            break;
        }
        atomic_fetch_add(&busy_iterations, 1);
    }
    return (NULL);
}

/* Checks that the descriptor that the signal handler of case 18 duplicated is open, in a child. */
static int check_handler_descriptor(void)
{
    if (handler_descriptor < 0) {
        return (CHILD_DESCRIPTOR_FAILED);
    }
    return ((fcntl(handler_descriptor, F_GETFD) < 0) ? CHILD_DESCRIPTOR_CLOSED : 0);
}

/*
 * Opens the shared library by a bare name and closes it back to back. In a child that the signal
 * handler of case 18 forked, the thread checks the descriptor that the handler duplicated once the
 * library is open, and ends the process.
 */
static void *open_by_name(void *argument)
{
    (void)argument;
    while (!atomic_load(&stop_busy_thread)) {
        void *handle = dlopen(LIBRARY_NAME, RTLD_NOW);
        if (atomic_load(&forked_by_handler)) {
            _exit(check_handler_descriptor());
        }
        if ((handle == NULL) || (dlclose(handle) != 0)) {
            atomic_store(&busy_thread_failed, 1);
            break;
        }
        atomic_fetch_add(&busy_iterations, 1);
    }
    return (NULL);
}

/*
 * Loads and unloads the library of cases 19 and 20 back to back, and attaches the gate of its
 * destructor each time it loads it. The library settles as in map_and_unmap(). In a child that the
 * signal handler of case 20 forked, the thread ends the process once dlclose() returned.
 */
static void *load_and_unload_slowly(void *argument)
{
    (void)argument;
    for (unsigned int iteration = 0; !atomic_load(&stop_busy_thread); iteration++) {
        void *handle = dlopen(SLOW_LIBRARY_PATH, RTLD_NOW);
        if (handle == NULL) {
            atomic_store(&busy_thread_failed, 1);
            break;
        }
        void *symbol = dlsym(handle, SLOW_LIBRARY_SYMBOL);
        if (symbol != NULL) {
            int (*attach)(struct slow_destructor_gate *) =
                (int (*)(struct slow_destructor_gate *))symbol;
            (void)attach(&destructor_gate);
        }
        if ((symbol != NULL) && (iteration == 1)) {
            atomic_store(&library_symbol, (uintptr_t)symbol);
        }
        int moved = (symbol != NULL) && (iteration > 1) &&
                    ((uintptr_t)symbol != atomic_load(&library_symbol));
        if (moved) {
            report("the library moved (iteration=%u, symbol=%p)\n", iteration, symbol);
        }
        int closed = dlclose(handle);
        if (atomic_load(&forked_by_handler)) {
            _exit((closed != 0) ? CHILD_LIBRARY_FAILED : check_slow_library_unloaded());
        }
        if ((closed != 0) || (symbol == NULL) || moved) {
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

/* Fills a buffer with random bytes from getentropy(). */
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

/* Looks up, sets, and removes environment variables, which takes the locks of the environment. */
static int use_environment(void)
{
    if ((getenv(MISSING_VARIABLE) != NULL) || (setenv(BUSY_VARIABLE, "busy", 1) != 0)) {
        return (CHILD_ENVIRONMENT_FAILED);
    }
    const char *value = getenv(BUSY_VARIABLE);
    if ((value == NULL) || (unsetenv(BUSY_VARIABLE) != 0)) {
        return (CHILD_ENVIRONMENT_FAILED);
    }
    return (0);
}

/* Destructor that the operations of case 11 register, which does nothing. */
static void ignore_at_exit(void *argument)
{
    (void)argument;
}

/* Registers a destructor and runs it, which takes the registry of the handlers of atexit(). */
static int register_and_finalize(void)
{
    if (__cxa_atexit(ignore_at_exit, NULL, &busy_object) != 0) {
        return (CHILD_ATEXIT_FAILED);
    }
    __cxa_finalize(&busy_object);
    return (0);
}

/* Registers a destructor and runs it, and exits, which runs the inherited handlers. In a child. */
static int register_finalize_and_exit(void)
{
    exit(register_and_finalize());
}

/* Fails to open a library, and takes the error, which takes the state of dlerror(). */
static int report_library_error(void)
{
    /* A mode without RTLD_LAZY, RTLD_NOW, or RTLD_GLOBAL is invalid. */
    if ((dlopen(LIBRARY_PATH, 0) != NULL) || (dlerror() == NULL)) {
        return (CHILD_DLERROR_FAILED);
    }
    return (0);
}

/*
 * Runs the operations of cases 10 and 11, and takes the state of dlerror(). It uses the heap only
 * inside these locks, which block signals: the heap does not, so a handler that forks while its
 * thread holds the heap cannot succeed.
 */
static int use_libc_state(void)
{
    int failure = use_environment();
    if (failure == 0) {
        failure = register_and_finalize();
    }
    (void)dlerror();
    return (failure);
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

/*
 * Forks children that run a routine while the busy thread runs, and reports the fork() latency.
 * Before each fork, calls a function that waits for the moment to fork, if there is one, and once
 * the process is duplicated, calls another one in the parent, if there is one.
 */
static int fork_children_when(void (*wait_to_fork)(void), void (*forked)(void),
                              int (*routine)(void))
{
    long long minimum = LLONG_MAX;
    long long maximum = 0;
    long long total = 0;
    unsigned int retries = 0;
    for (int round = 0; round < ROUNDS; round++) {
        arm_watchdog();
        if (wait_to_fork != NULL) {
            wait_to_fork();
        }
        long long start = now_ns();
        pid_t pid = fork_retrying(&retries);
        if (pid == 0) {
            _exit(routine());
        }
        int error = errno;
        long long latency = now_ns() - start;
        if (forked != NULL) {
            forked();
        }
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

/* Forks children that run a routine while the busy thread runs, and reports the fork() latency. */
static int fork_children(int (*routine)(void))
{
    return (fork_children_when(NULL, NULL, routine));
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

/* Returns the name of a variable that case 10 adds to the environment. */
static const char *filler_variable(int index)
{
    static char name[32];
    (void)snprintf(name, sizeof(name), "FORK_LOCKS_FILLER_%d", index);
    return (name);
}

/*
 * Case 10: forks children that use the environment while a thread uses it. Many variables are added
 * to the environment first, so that each operation of the thread holds its locks for long.
 */
static int test_environment(void)
{
    for (int i = 0; i < ENVIRONMENT_VARIABLES; i++) {
        if (setenv(filler_variable(i), "filler", 1) != 0) {
            report("setenv() failed (index=%d, errno=%d)\n", i, errno);
            return (FAILURE_SETUP);
        }
    }
    int failure = fork_while_busy(use_environment);
    for (int i = 0; i < ENVIRONMENT_VARIABLES; i++) {
        if ((unsetenv(filler_variable(i)) != 0) && (failure == 0)) {
            report("unsetenv() failed (index=%d, errno=%d)\n", i, errno);
            failure = FAILURE_SETUP;
        }
    }
    return (failure);
}

/*
 * Case 11: forks children that register and run a destructor, and exit, while a thread registers
 * and runs destructors. Other destructors are registered first, so that each finalization of the
 * thread scans them while it holds the registry.
 */
static int test_atexit(void)
{
    for (int i = 0; i < ATEXIT_FILLERS; i++) {
        if (__cxa_atexit(ignore_at_exit, NULL, &filler_object) != 0) {
            report("__cxa_atexit() failed (index=%d)\n", i);
            __cxa_finalize(&filler_object);
            return (FAILURE_SETUP);
        }
    }
    pthread_t thread;
    busy_operation = register_and_finalize;
    int failure = start_busy_thread(&thread, churn, NULL);
    if (failure == 0) {
        failure = fork_children(register_finalize_and_exit);
        int stopped = stop_busy_thread_and_join(thread);
        failure = (failure != 0) ? failure : stopped;
    }
    __cxa_finalize(&filler_object);
    return (failure);
}

/* Case 12: forks children that fail to open a library while a thread fails to open it. */
static int test_dlerror(void)
{
    return (fork_while_busy(report_library_error));
}

/*
 * Forks children that run a routine while a thread maps or loads a range back to back, once the
 * range settled, which takes two iterations of the thread.
 */
static int fork_once_settled(void *(*busy_routine)(void *), int (*routine)(void))
{
    pthread_t thread;
    int failure = start_busy_thread(&thread, busy_routine, NULL);
    if (failure != 0) {
        return (failure);
    }
    if (wait_for_count(&busy_iterations, 1) != 0) {
        abort_run(atomic_load(&busy_thread_failed) ? FAILURE_SETUP : FAILURE_HUNG);
    }
    failure = fork_children(routine);
    int stopped = stop_busy_thread_and_join(thread);
    return ((failure != 0) ? failure : stopped);
}

/* Case 14: forks children that map a range again while a thread maps and unmaps it. */
static int test_mapping(void)
{
    return (fork_once_settled(map_and_unmap, remap_range));
}

/*
 * Case 15: forks children that load a copy of a library while a thread loads and unloads it. The
 * lowest free descriptor is recorded before the thread starts.
 */
static int test_unloading(void)
{
    free_descriptor = lowest_free_descriptor();
    if (free_descriptor < 0) {
        report("dup() or close() failed (errno=%d)\n", errno);
        return (FAILURE_SETUP);
    }
    return (fork_once_settled(load_and_unload, load_library_copy));
}

/*
 * Lets the destructor of the library of cases 19 and 20 that the main thread holds, if any, return,
 * and records how many iterations the busy thread completed by then. If a destructor stopped
 * waiting while the main thread held it, a fork may have landed after the call to dlclose() that
 * ran it, so the run is aborted. A destructor that did not mark the gate as expired yet had not
 * returned, so it still ran when the main thread forked.
 */
static void release_destructor(void)
{
    if (atomic_load(&destructor_gate.expired)) {
        abort_run(FAILURE_HUNG);
    }
    destructor_released_at = atomic_load(&busy_iterations);
    atomic_store(&destructor_gate.held, 0);
}

/*
 * Holds the destructor of the library of cases 19 and 20 the next time that the busy thread runs
 * it, and waits until the thread runs it. A destructor that the main thread still holds is released
 * first, and the thread completes the call to dlclose() that it released before the next one is
 * held. While the destructor waits, the thread is inside dlclose(), so a fork lands there without
 * depending on the scheduler preempting the thread there. The flag through which the destructor
 * tells that it runs is cleared after the destructor is held, as a destructor that found the gate
 * open may set it before it returns, and a held one sets it again. If the thread misses a deadline,
 * it failed or hangs, and no fork can land inside dlclose(), so the run is aborted.
 */
static void wait_for_destructor(void)
{
    if (atomic_load(&destructor_gate.held)) {
        release_destructor();
    }
    if (wait_for_count(&busy_iterations, destructor_released_at) != 0) {
        abort_run(atomic_load(&busy_thread_failed) ? FAILURE_SETUP : FAILURE_HUNG);
    }
    atomic_store(&destructor_gate.held, 1);
    atomic_store(&destructor_gate.entered, 0);
    long long deadline = now_ns() + DEADLINE_NS;
    while (!atomic_load(&destructor_gate.entered)) {
        if (now_ns() >= deadline) {
            abort_run(atomic_load(&busy_thread_failed) ? FAILURE_SETUP : FAILURE_HUNG);
        }
        pause_briefly();
    }
}

/*
 * Case 19: forks children that unload a library while a thread loads and unloads it, once the
 * library settled, each while the thread runs the destructor of the library, inside dlclose().
 */
static int test_closing(void)
{
    pthread_t thread;
    int failure = start_busy_thread(&thread, load_and_unload_slowly, NULL);
    if (failure != 0) {
        return (failure);
    }
    if (wait_for_count(&busy_iterations, 1) != 0) {
        abort_run(atomic_load(&busy_thread_failed) ? FAILURE_SETUP : FAILURE_HUNG);
    }
    destructor_released_at = 0;
    failure = fork_children_when(wait_for_destructor, release_destructor, unload_slow_library);
    release_destructor();
    int stopped = stop_busy_thread_and_join(thread);
    return ((failure != 0) ? failure : stopped);
}

/*
 * Waits until the main thread of case 16 is inside pthread_create(), or until a deadline. This
 * thread waits until the main thread wakes it up, before the main thread uses up its time slice
 * and creates a thread. On a single processor, this thread then runs once the main thread is
 * preempted, or blocks to join its thread. If the time slice of the main thread ended before it
 * created its thread, this thread measures the time slice. If the main thread joins its thread, its
 * time slice did not end while it created the thread, so the main thread uses up more of it next
 * time.
 */
static void wait_for_creation(void)
{
    long long deadline = now_ns() + CREATION_WAIT_NS;
    while (!atomic_load(&busy_thread_failed) && (now_ns() < deadline)) {
        if ((sem_post(&forker_waiting) != 0) || (sem_wait(&spin_started) != 0)) {
            return;
        }
        int phase = atomic_load(&creation_phase);
        if (phase == PHASE_CREATING) {
            atomic_fetch_add(&forks_during_creation, 1);
            return;
        }
        long long slice = now_ms() - atomic_load(&spin_start_ms);
        if (phase == PHASE_IDLE) {
            slice = atomic_load(&time_slice_ms) + 1;
        }
        atomic_store(&time_slice_ms, slice);
    }
}

/*
 * Forks children that create a thread with the attributes of case 16, once the stacks of the
 * threads of the main thread settled, which takes two threads, and then asks the main thread to
 * stop. Returns the failure, or zero, as the value of the thread.
 */
static void *fork_once_stacks_settled(void *argument)
{
    (void)argument;
    int failure;
    if (wait_for_count(&busy_iterations, 1) != 0) {
        failure = atomic_load(&busy_thread_failed) ? FAILURE_SETUP : FAILURE_HUNG;
    } else {
        failure = fork_children_when(wait_for_creation, NULL, create_thread_on_settled_stack);
    }
    atomic_store(&stop_busy_thread, 1);
    (void)sem_post(&forker_waiting);
    return ((void *)(intptr_t)failure);
}

/*
 * Creates and joins a thread with the attributes of case 16 at the end of a time slice of the main
 * thread, once the thread that forks waits for it, unless asked to stop. The main thread sleeps
 * first, while the thread that forks waits, so that it gets a whole time slice once it wakes up.
 * Then it wakes up the thread that forks, and uses up its time slice but its last tick, before it
 * creates the thread, so that it is preempted while it maps the stack of the thread. Returns the
 * address that the thread published, or zero if the thread could not be created or joined, or if
 * asked to stop.
 */
static uintptr_t create_stack_thread_at_slice_end(void)
{
    if ((sem_wait(&forker_waiting) != 0) || atomic_load(&stop_busy_thread)) {
        return (0);
    }
    pause_briefly();
    long long start = now_ms();
    atomic_store(&spin_start_ms, start);
    atomic_store(&creation_phase, PHASE_SPINNING);
    if (sem_post(&spin_started) != 0) {
        return (0);
    }
    while (now_ms() < (start + atomic_load(&time_slice_ms) - 1)) {
    }
    return (create_stack_thread());
}

/*
 * Creates and joins threads with the attributes of case 16, until asked to stop. From the second
 * thread on, which settles the range, the allocator hands out the same range to each stack, as it
 * is the only range that the process reserves and releases meanwhile: the first stack may lower the
 * end of the allocated space when it is released. Wakes up the thread that forks if a thread fails,
 * so that it stops waiting.
 */
static void create_stack_threads(void)
{
    for (unsigned int iteration = 0; !atomic_load(&stop_busy_thread); iteration++) {
        uintptr_t address =
            (iteration > 1) ? create_stack_thread_at_slice_end() : create_stack_thread();
        if (atomic_load(&stop_busy_thread)) {
            break;
        }
        if (iteration == 1) {
            atomic_store(&settled_stack_address, address);
        }
        int moved = (iteration > 1) && (address != atomic_load(&settled_stack_address));
        if ((address == 0) || moved) {
            report("a thread failed or its stack moved (iteration=%u, address=%p)\n", iteration,
                   (void *)address);
            atomic_store(&busy_thread_failed, 1);
            (void)sem_post(&spin_started);
            break;
        }
        atomic_fetch_add(&busy_iterations, 1);
    }
}

/*
 * Case 16: forks children that create a thread while the main thread creates and joins threads. The
 * main thread creates them, rather than a busy thread, whose stack the children would release.
 */
static int test_pending_stack(void)
{
    if ((pthread_attr_init(&stack_attributes) != 0) ||
        (pthread_attr_setstacksize(&stack_attributes, STACK_LENGTH) != 0)) {
        report("cannot set the attributes of the threads\n");
        return (FAILURE_SETUP);
    }
    if (sem_init(&forker_waiting, 0, 0) != 0) {
        report("sem_init() failed (errno=%d)\n", errno);
        (void)pthread_attr_destroy(&stack_attributes);
        return (FAILURE_SETUP);
    }
    if (sem_init(&spin_started, 0, 0) != 0) {
        report("sem_init() failed (errno=%d)\n", errno);
        (void)sem_destroy(&forker_waiting);
        (void)pthread_attr_destroy(&stack_attributes);
        return (FAILURE_SETUP);
    }
    atomic_store(&stop_busy_thread, 0);
    atomic_store(&busy_iterations, 0);
    atomic_store(&busy_thread_failed, 0);
    atomic_store(&creation_phase, PHASE_IDLE);
    atomic_store(&time_slice_ms, TIME_SLICE_MAX_MS);
    atomic_store(&forks_during_creation, 0);
    pthread_t forker;
    int failure = 0;
    if (pthread_create(&forker, NULL, fork_once_stacks_settled, NULL) != 0) {
        report("pthread_create() failed\n");
        failure = FAILURE_SETUP;
    } else {
        create_stack_threads();
        void *result = NULL;
        if (pthread_join(forker, &result) != 0) {
            report("pthread_join() failed\n");
            failure = FAILURE_SETUP;
        } else {
            failure = (int)(intptr_t)result;
        }
    }
    if ((failure == 0) && atomic_load(&busy_thread_failed)) {
        report("an operation of the main thread failed\n");
        failure = FAILURE_SETUP;
    }
    if (failure == 0) {
        report("forks during pthread_create(): %u of %d (time slice=%lld ms)\n",
               atomic_load(&forks_during_creation), ROUNDS, atomic_load(&time_slice_ms));
    }
    (void)sem_destroy(&spin_started);
    (void)sem_destroy(&forker_waiting);
    (void)pthread_attr_destroy(&stack_attributes);
    return (failure);
}

/* Case 17: like case 14, with shared mappings. */
static int test_shared_mapping(void)
{
    mapping_kind = MAP_SHARED;
    int failure = fork_once_settled(map_and_unmap, remap_range);
    mapping_kind = MAP_PRIVATE;
    return (failure);
}

/* Forks a child that exits at once, and waits for it. Handles the signals of cases 3, 8 and 13. */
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
    arm_watchdog();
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
 * Sends signals whose handler forks a child to a thread that runs an operation back to back. If the
 * handler hangs, its thread keeps the locks of fork(), so the run is aborted.
 */
static int fork_in_handler_while_busy(int (*operation)(void))
{
    struct sigaction action = {0};
    action.sa_handler = fork_in_handler;
    if ((sigemptyset(&action.sa_mask) != 0) || (sigaction(SIGUSR1, &action, NULL) != 0)) {
        report("sigaction() failed (errno=%d)\n", errno);
        return (FAILURE_SETUP);
    }

    pthread_t thread;
    busy_operation = operation;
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

/*
 * Case 8: a signal handler forks while its thread fills buffers with getentropy() and locks a
 * mutex. If the handler hangs, its thread keeps the locks of fork(), so the run is aborted.
 */
static int test_fork_in_handler_registries(void)
{
    return (fork_in_handler_while_busy(fill_entropy_and_lock));
}

/*
 * Case 13: a signal handler forks while its thread uses the environment, the registry of the
 * handlers of atexit(), and the state of dlerror(). If the handler hangs, its thread keeps the
 * locks of fork(), so the run is aborted.
 */
static int test_fork_in_handler_libc(void)
{
    return (fork_in_handler_while_busy(use_libc_state));
}

/*
 * Forks a child that duplicates a descriptor and goes on with what the thread was doing, and waits
 * for the child. Handles the signals of cases 18 and 20.
 */
static void fork_and_go_on(int signum)
{
    (void)signum;
    int saved_errno = errno;
    pid_t pid = fork();
    if (pid == 0) {
        handler_descriptor = dup(STDOUT_FILENO);
        atomic_store(&forked_by_handler, 1);
    } else if (pid < 0) {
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
 * Case 18: a signal handler forks while its thread opens a library by a bare name, and the child
 * goes on with what the thread was doing. If the handler hangs, its thread keeps the locks of
 * fork(), so the run is aborted.
 */
static int test_probing_in_handler(void)
{
    struct sigaction action = {0};
    action.sa_handler = fork_and_go_on;
    if ((sigemptyset(&action.sa_mask) != 0) || (sigaction(SIGUSR1, &action, NULL) != 0)) {
        report("sigaction() failed (errno=%d)\n", errno);
        return (FAILURE_SETUP);
    }

    pthread_t thread;
    int failure = start_busy_thread(&thread, open_by_name, NULL);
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
    return ((failure != 0) ? failure : stopped);
}

/*
 * Signals the busy thread of case 20 while it runs the destructor of the library, inside dlclose(),
 * until the handler forks a child. Returns zero, or the failure that the handler met.
 */
static int signal_while_closing(pthread_t thread, unsigned int round)
{
    arm_watchdog();
    unsigned int forked = atomic_load(&forks_done);
    long long deadline = now_ns() + DEADLINE_NS;
    while (atomic_load(&forks_done) == forked) {
        if (now_ns() >= deadline) {
            report("fork() in the handler kept failing with EAGAIN (round=%u)\n", round);
            return (FAILURE_FORK);
        }
        wait_for_destructor();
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
    release_destructor();
    return (0);
}

/*
 * Handles the signals of case 20 as fork_and_go_on() does, and releases, in the child, the
 * destructor that the thread runs, which the main thread held, so that the child goes on with the
 * call.
 */
static void fork_and_release(int signum)
{
    fork_and_go_on(signum);
    if (atomic_load(&forked_by_handler)) {
        atomic_store(&destructor_gate.held, 0);
    }
}

/*
 * Case 20: a signal handler forks while its thread runs the destructor of a library, inside
 * dlclose(), and the child goes on with the call. If the handler hangs, its thread keeps the locks
 * of fork(), so the run is aborted.
 */
static int test_closing_in_handler(void)
{
    struct sigaction action = {0};
    action.sa_handler = fork_and_release;
    if ((sigemptyset(&action.sa_mask) != 0) || (sigaction(SIGUSR1, &action, NULL) != 0)) {
        report("sigaction() failed (errno=%d)\n", errno);
        return (FAILURE_SETUP);
    }

    pthread_t thread;
    int failure = start_busy_thread(&thread, load_and_unload_slowly, NULL);
    if (failure != 0) {
        return (failure);
    }
    if (wait_for_count(&busy_iterations, 1) != 0) {
        abort_run(atomic_load(&busy_thread_failed) ? FAILURE_SETUP : FAILURE_HUNG);
    }
    atomic_store(&signals_handled, 0);
    atomic_store(&handler_failure, 0);
    destructor_released_at = 0;
    for (unsigned int round = 0; (round < ROUNDS) && (failure == 0); round++) {
        failure = signal_while_closing(thread, round);
    }
    if (failure != 0) {
        report("handler failed\n");
    }
    release_destructor();

    int stopped = stop_busy_thread_and_join(thread);
    return ((failure != 0) ? failure : stopped);
}

/*
 * Runs a case under its watchdog, reports its outcome, and returns the exit status of the run so
 * far.
 */
static int run_case(int number, const char *name, int (*test)(void), int status)
{
    /* A case of another part of the cases runs in another run. */
    if ((number % part_count) != (selected_part % part_count)) {
        return (status);
    }
    cases_run++;
    current_case = number;
    report("case %d (%s): started\n", number, name);
    arm_watchdog();
    long long start = now_ns();
    int failure = test();
    long long elapsed = (now_ns() - start) / NANOSECONDS_PER_MILLISECOND;
    (void)alarm(0);
    if (failure != 0) {
        int case_status = (10 * number) + failure;
        report("case %d (%s): FAILED (status=%d, elapsed=%lld ms)\n", number, name, case_status,
               elapsed);
        return ((status != 0) ? status : case_status);
    }
    report("case %d (%s): passed (elapsed=%lld ms)\n", number, name, elapsed);
    return (status);
}

/*
 * Selects the part of the cases that the program runs from its argument, <part>/<parts>, if it has
 * one. Returns zero, or FAILURE_SETUP if the arguments are invalid.
 */
static int select_part(int argc, char *argv[])
{
    if (argc < 2) {
        return (0);
    }
    /* A number too large for an int fails the check below, even past the range of strtoll(). */
    char *end = argv[1];
    long long part = strtoll(argv[1], &end, 10);
    long long parts = 0;
    if (*end == '/') {
        parts = strtoll(end + 1, &end, 10);
    }
    if ((argc > 2) || (*end != '\0') || (part < 1) || (parts < part) || (parts > INT_MAX)) {
        report("invalid arguments (expected <part>/<parts>, with 1 <= part <= parts)\n");
        return (FAILURE_SETUP);
    }
    selected_part = (int)part;
    part_count = (int)parts;
    report("part %d of %d\n", selected_part, part_count);
    return (0);
}

int main(int argc, char *argv[])
{
    struct sigaction watchdog = {0};
    watchdog.sa_handler = expire;
    if ((sigemptyset(&watchdog.sa_mask) != 0) || (sigaction(SIGALRM, &watchdog, NULL) != 0)) {
        report("cannot install the watchdog (errno=%d)\n", errno);
        return (FAILURE_SETUP);
    }
    if (select_part(argc, argv) != 0) {
        return (FAILURE_SETUP);
    }

    int status = 0;
    status = run_case(1, "segments", test_segments, status);
    status = run_case(2, "thread registry", test_thread_registry, status);
    status = run_case(4, "descriptor cache", test_descriptor_cache, status);
    status = run_case(5, "thread objects", test_thread_objects, status);
    status = run_case(6, "dynamic loader", test_dynamic_loader, status);
    status = run_case(7, "getentropy", test_entropy, status);
    status = run_case(9, "unmapping", test_unmapping, status);
    status = run_case(10, "environment", test_environment, status);
    status = run_case(11, "atexit", test_atexit, status);
    status = run_case(12, "dlerror", test_dlerror, status);
    status = run_case(14, "mapping", test_mapping, status);
    status = run_case(15, "unloading", test_unloading, status);
    status = run_case(16, "pending stack", test_pending_stack, status);
    status = run_case(17, "shared mapping", test_shared_mapping, status);
    status = run_case(19, "closing", test_closing, status);
    /* Run last: a handler that hangs keeps the locks of fork(), so it aborts the run. */
    status = run_case(3, "fork in signal handler", test_fork_in_handler, status);
    status = run_case(8, "fork in signal handler, registries", test_fork_in_handler_registries,
                      status);
    status = run_case(13, "fork in signal handler, C library", test_fork_in_handler_libc, status);
    status = run_case(18, "probing in signal handler", test_probing_in_handler, status);
    status = run_case(20, "closing in signal handler", test_closing_in_handler, status);

    if (status != 0) {
        report("FAILED (status=%d)\n", status);
        _exit(status);
    }
    if (cases_run == 0) {
        report("FAILED (no case in part %d of %d)\n", selected_part, part_count);
        _exit(FAILURE_SETUP);
    }
    report("ok\n");
    return (0);
}
