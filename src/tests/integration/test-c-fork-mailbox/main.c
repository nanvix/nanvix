/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

/*
 * Regression test: fork() must not fail while a reply to another thread is buffered.
 *
 * A system daemon replies to the thread that sent the request, and the kernel buffers the reply in
 * the mailbox of the process until that thread runs again and takes it. Worker threads write blocks
 * to pipes and read them back, back to back, so that a reply of vfsd to one of them is often
 * buffered when the main thread forks. Such a reply must not make fork() fail: it stays with the
 * parent, and it must still reach the worker that waits for it.
 *
 * The main thread forks ROUNDS children, without retrying a failed fork(), and each child exits at
 * once. Each worker checks every block that it reads back, so a reply that is lost or that reaches
 * another thread fails the test. Every wait is bounded, so that a regression fails instead of
 * hanging: the workers must make progress before each fork() and after the last one, children are
 * polled with waitpid(WNOHANG) until a deadline and killed if they hang, and alarm() bounds the
 * whole run. The program exits with 0 on success, or with the status of the first failure.
 */

#include <errno.h>
#include <pthread.h>
#include <signal.h>
#include <stdarg.h>
#include <stdatomic.h>
#include <stdio.h>
#include <string.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define NANOSECONDS_PER_SECOND 1000000000LL
#define NANOSECONDS_PER_MILLISECOND 1000000LL

/* Number of children that the main thread forks. */
#define ROUNDS 32

/* Number of worker threads. */
#define WORKERS 4

/* Length of the blocks that the workers write and read back. */
#define BLOCK_LENGTH 64u

/* How long a child or the workers may take to make progress. */
#define DEADLINE_NS (10LL * NANOSECONDS_PER_SECOND)

/* How long the whole run may take. */
#define WATCHDOG_SECONDS 120

/* Exit statuses of the run. */
#define FAILURE_SETUP 1    /* A setup step failed. */
#define FAILURE_FORK 2     /* fork() failed. */
#define FAILURE_HUNG 3     /* A child or the workers missed a deadline. */
#define FAILURE_CHILD 4    /* A child failed. */
#define FAILURE_WORKER 5   /* An operation of a worker failed, or a block came back corrupted. */
#define STATUS_WATCHDOG 99 /* The watchdog expired. */

/* A worker thread. */
struct worker {
    /* Thread of the worker. */
    pthread_t thread;
    /* Pipe that the worker writes its blocks to and reads them back from. */
    int pipe[2];
    /* Index of the worker, which tags its blocks. */
    unsigned int index;
};

/* Worker threads. */
static struct worker workers[WORKERS];

/* Asks the workers to stop. */
static atomic_int stop_workers;

/* Number of blocks that the workers read back intact. */
static atomic_uint exchanges;

/* First failure of a worker, or zero. */
static atomic_int worker_failure;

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

/* Ends the run at once, because a worker failed or hangs, so that it cannot be joined. */
static void abort_run(int status)
{
    report("FAILED, aborting the run (status=%d)\n", status);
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

/*
 * Ends the run once the watchdog expires. It writes nothing: write() may take a lock that the
 * interrupted thread holds, and would then never return. The exit status tells the expiry apart.
 */
static void expire(int signum)
{
    (void)signum;
    _exit(STATUS_WATCHDOG);
}

/* Fills a block with a pattern that depends on the worker that writes it and on the round. */
static void fill_block(unsigned char *block, unsigned int worker, unsigned int round)
{
    for (unsigned int i = 0; i < BLOCK_LENGTH; i++) {
        block[i] = (unsigned char)((worker * 61u) + (round * 31u) + i);
    }
}

/* Writes a whole block to a pipe. Returns 0 on success and -1 on failure. */
static int write_block(int fd, const unsigned char *block)
{
    size_t written = 0;
    while (written < BLOCK_LENGTH) {
        ssize_t count = write(fd, block + written, BLOCK_LENGTH - written);
        if ((count < 0) && (errno == EINTR)) {
            continue;
        }
        if (count <= 0) {
            return (-1);
        }
        written += (size_t)count;
    }
    return (0);
}

/* Reads a whole block from a pipe. Returns 0 on success and -1 on failure or end of file. */
static int read_block(int fd, unsigned char *block)
{
    size_t received = 0;
    while (received < BLOCK_LENGTH) {
        ssize_t count = read(fd, block + received, BLOCK_LENGTH - received);
        if ((count < 0) && (errno == EINTR)) {
            continue;
        }
        if (count <= 0) {
            return (-1);
        }
        received += (size_t)count;
    }
    return (0);
}

/* Writes blocks to the pipe of a worker and reads them back, until the worker is asked to stop. */
static void *exchange_blocks(void *argument)
{
    struct worker *worker = argument;
    unsigned char sent[BLOCK_LENGTH];
    unsigned char received[BLOCK_LENGTH];
    for (unsigned int round = 0; !atomic_load(&stop_workers); round++) {
        fill_block(sent, worker->index, round);
        if ((write_block(worker->pipe[1], sent) != 0) ||
            (read_block(worker->pipe[0], received) != 0)) {
            report("worker %u: I/O failed (round=%u, errno=%d)\n", worker->index, round, errno);
            atomic_store(&worker_failure, FAILURE_WORKER);
            break;
        }
        if (memcmp(sent, received, BLOCK_LENGTH) != 0) {
            report("worker %u: block of round %u came back corrupted\n", worker->index, round);
            atomic_store(&worker_failure, FAILURE_WORKER);
            break;
        }
        atomic_fetch_add(&exchanges, 1);
    }
    return (NULL);
}

/* Waits until the workers read back another block intact, until a deadline. */
static void wait_for_exchange(void)
{
    unsigned int count = atomic_load(&exchanges);
    long long deadline = now_ns() + DEADLINE_NS;
    while (atomic_load(&exchanges) <= count) {
        int failure = atomic_load(&worker_failure);
        if (failure != 0) {
            abort_run(failure);
        }
        if (now_ns() >= deadline) {
            report("workers made no progress (exchanges=%u)\n", count);
            abort_run(FAILURE_HUNG);
        }
        pause_briefly();
    }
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

/* Forks children while the workers exchange blocks, without retrying a failed fork(). */
static int fork_children(void)
{
    for (int round = 0; round < ROUNDS; round++) {
        /* Fork while the workers are busy, so that a reply to one of them is likely buffered. */
        wait_for_exchange();
        pid_t pid = fork();
        if (pid == 0) {
            _exit(0);
        }
        if (pid < 0) {
            int error = errno;
            report("fork() failed (round=%d, errno=%d)\n", round, error);
            return (FAILURE_FORK);
        }
        int failure = reap(pid);
        if (failure != 0) {
            report("child of round %d failed\n", round);
            return (failure);
        }
    }

    /* The replies that were buffered when the last child was forked must reach the workers. */
    wait_for_exchange();
    report("forked %d children (exchanges=%u)\n", ROUNDS, atomic_load(&exchanges));
    return (0);
}

/* Starts the workers, each with a pipe of its own. */
static void start_workers(void)
{
    for (unsigned int i = 0; i < WORKERS; i++) {
        workers[i].index = i;
        if (pipe(workers[i].pipe) != 0) {
            report("pipe() failed (errno=%d)\n", errno);
            abort_run(FAILURE_SETUP);
        }
        if (pthread_create(&workers[i].thread, NULL, exchange_blocks, &workers[i]) != 0) {
            report("pthread_create() failed\n");
            abort_run(FAILURE_SETUP);
        }
    }
}

/* Stops the workers, joins them, and closes their pipes. Returns the first failure, or zero. */
static int stop_workers_and_join(void)
{
    atomic_store(&stop_workers, 1);
    int failure = 0;
    for (unsigned int i = 0; i < WORKERS; i++) {
        if (pthread_join(workers[i].thread, NULL) != 0) {
            report("pthread_join() failed (worker=%u)\n", i);
            failure = FAILURE_SETUP;
        }
        if (((close(workers[i].pipe[0]) != 0) || (close(workers[i].pipe[1]) != 0)) &&
            (failure == 0)) {
            report("close() failed (worker=%u, errno=%d)\n", i, errno);
            failure = FAILURE_SETUP;
        }
    }
    int worker = atomic_load(&worker_failure);
    return ((worker != 0) ? worker : failure);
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

    start_workers();
    int status = fork_children();
    int stopped = stop_workers_and_join();
    status = (status != 0) ? status : stopped;

    (void)alarm(0);
    if (status != 0) {
        report("FAILED (status=%d)\n", status);
        _exit(status);
    }
    report("ok\n");
    return (0);
}
