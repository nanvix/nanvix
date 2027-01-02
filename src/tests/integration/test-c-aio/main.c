/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

/*
 * Tests POSIX asynchronous I/O: aio_read(), aio_write(), aio_error(), aio_return(), aio_suspend(),
 * aio_cancel(), aio_fsync(), and lio_listio(). A worker thread of the C library runs the requests of
 * a process one at a time, in the order in which they were queued. The suite covers reads and writes
 * at offsets, many requests in progress at once, pipes and descriptors opened with O_APPEND, the
 * errors that the calls report and those that end requests, the AIO_MAX limit, a signal that
 * targets the process while the worker waits, fork() with requests in progress, exec() with
 * requests in progress, which must wait for them, also for a read into a shared mapping of a file,
 * which exec() must then write back, waits for requests, their cancellation, close() and dup2() on
 * descriptors with requests in progress, also with a handler that forks while close() waits,
 * requests on a descriptor that closes, and whose number open() then reuses, before they run, the
 * duplicates of their descriptors that requests hold in internal descriptors of the C library,
 * record locks, which these duplicates do not give up, synchronizations, lists of requests, and the
 * notification of completions with SIGEV_THREAD, also with fork() and exec() while notifications
 * are pending, and along with a SIGEV_THREAD timer.
 *
 * The suite ELF is staged a second time in its RAMFS image as /bin/prog, which the exec() test
 * runs with argv[1] == "aio-exec" to check that the requests of the previous image completed, and
 * with argv[1] == "aio-exec-notify", with which it exits at once.
 */

//==================================================================================================
// Imports
//==================================================================================================

#include <aio.h>
#include <assert.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <pthread.h>
#include <signal.h>
#include <stdatomic.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/resource.h>
#include <sys/stat.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

//==================================================================================================
// Constants
//==================================================================================================

/* Path at which the suite ELF is staged in the test RAMFS. */
#define TARGET_PATH "/bin/prog"

/* argv[1] sentinel that selects the role that checks the requests of the previous image. */
#define EXEC_MARKER "aio-exec"

/* argv[1] sentinel that selects the role that exits at once, with status zero. */
#define EXEC_NOTIFY_MARKER "aio-exec-notify"

/* File that the tests read and write. */
#define FILE_PATH "aio.tmp"

/* File that the requests of the image that calls exec() write. */
#define EXEC_FILE_PATH "aio-exec.tmp"

/* File that the image that calls exec() maps, and that a request of it reads into. */
#define EXEC_MAP_PATH "aio-exec-map.tmp"

/* Size of the blocks of the tests with many requests, in bytes. */
#define BLOCK_SIZE 64

/* Number of blocks of the tests with many requests. */
#define NUM_BLOCKS 32

/* Interval at which a test polls for the completion of a request, in milliseconds. */
#define POLL_MS 1

/* Number of polls after which a request that has not completed fails the suite. */
#define POLL_LIMIT 10000

/* Time that a test sleeps to let the worker wait for data, in milliseconds. */
#define SETTLE_MS 100

/* Time that the exec() test sleeps to let its child wait in exec() for its requests, in
 * milliseconds. */
#define EXEC_SETTLE_MS 1000

/* Time after which SIGALRM ends a suite that hangs, in seconds. */
#define ALARM_SECONDS 120

/* Period of the timer of the test of a stream of notifications, in milliseconds. */
#define TICK_MS 10

/* Time that the function of that timer runs, longer than its period, in milliseconds. */
#define TICK_RUN_MS 15

/* Number of calls of the functions of the timer and of the stream that the test waits for. */
#define STREAM_CALLS 5

/* Time after which the test of a stream of notifications fails, in milliseconds. */
#define STREAM_TIMEOUT_MS 10000

/* First internal descriptor of the C library (MAX_OPEN_FDS), which programs cannot allocate, nor
 * target with dup2(), and from which the duplicates of the descriptors of requests are taken. */
#define INTERNAL_MIN_FD 2048

/* Number of internal descriptors that count_internal() probes, more than the requests and the shared
 * mapping of the exec() test hold. */
#define INTERNAL_PROBES 64

/* Descriptor flags of the duplicates of the descriptors of requests. */
#define HELD_FLAGS (FD_CLOEXEC | FD_CLOFORK)

/* Lowest descriptor that the C library took for the duplicates of the descriptors of requests
 * before it had internal descriptors (MAX_OPEN_FDS / 2). */
#define FORMER_HELD_FD 1024

/* File that the descriptors that a program makes on the numbers that requests used to hold refer
 * to. */
#define OTHER_PATH "aio-other.tmp"

//==================================================================================================
// Helpers
//==================================================================================================

/* Thread that ran the handler of SIGUSR1. */
static volatile pthread_t handler_thread;

/* Main thread of the suite. */
static pthread_t main_thread;

/* Number of calls of the functions of the notifications of completions (SIGEV_THREAD). */
static atomic_int notices;

/* Number of these calls that found a request of theirs in progress. */
static atomic_int early_notices;

/* Number of these calls that ran on the main thread. */
static atomic_int notices_on_main;

/* Number of calls of the function of the timer of the test of a stream of notifications. */
static atomic_int ticks;

/* Number of calls of the function of the stream of notifications. */
static atomic_int stream_calls;

/* Whether the stream of notifications stops at the next call of its function. */
static atomic_int stream_stop;

/* Whether the stream of notifications stopped. */
static atomic_int stream_stopped;

/* Whether the function of the stream of notifications calls pthread_exit() once it queued the next
 * list, so that a new helper thread takes over each time. */
static atomic_int stream_exits;

/* Empty list of lio_listio() that the stream of notifications queues. */
static struct aiocb *stream_list[] = {NULL};

/* Whether the handler of SIGUSR1 ran. */
static volatile sig_atomic_t caught = 0;

/* Records the thread that runs it. */
static void on_signal(int signum)
{
    (void)signum;
    handler_thread = pthread_self();
    caught = 1;
}

/* Value that fork() returned in fork_on_signal(), or -1 before it ran. */
static volatile sig_atomic_t forked = -1;

/* Forks, so that the child returns from the handler too. */
static void fork_on_signal(int signum)
{
    (void)signum;
    forked = (sig_atomic_t)fork();
}

/* Sleeps for `ms` milliseconds. */
static void sleep_ms(long ms)
{
    struct timespec ts = {ms / 1000, (ms % 1000) * 1000000L};
    while (nanosleep(&ts, &ts) == -1) {
        assert(errno == EINTR);
    }
}

/* Prepares `cb` for a request of `nbytes` bytes of `buf`, at `offset` of `fd`. */
static void prepare(struct aiocb *cb, int fd, void *buf, size_t nbytes, off_t offset)
{
    memset(cb, 0, sizeof(*cb));
    cb->aio_fildes = fd;
    cb->aio_buf = buf;
    cb->aio_nbytes = nbytes;
    cb->aio_offset = offset;
    cb->aio_sigevent.sigev_notify = SIGEV_NONE;
}

/* Waits until the request of `cb` completes, and returns its error status. */
static int wait_for(const struct aiocb *cb)
{
    int error = 0;
    for (int i = 0; (error = aio_error(cb)) == EINPROGRESS; i++) {
        assert(i < POLL_LIMIT);
        sleep_ms(POLL_MS);
    }
    return (error);
}

/* Waits until the request of `cb` completes, and checks that it transferred `nbytes` bytes. */
static void expect_done(struct aiocb *cb, ssize_t nbytes)
{
    assert(wait_for(cb) == 0);
    assert(aio_return(cb) == nbytes);
}

/* Creates the file `path`, empty, and opens it for reading and writing. */
static int create(const char *path)
{
    int fd = open(path, O_CREAT | O_TRUNC | O_RDWR, 0644);
    assert(fd >= 0);
    return (fd);
}

/* Waits for the child `pid`, which must exit with status zero. */
static void join_child(pid_t pid)
{
    int status = 0;
    assert(waitpid(pid, &status, 0) == pid);
    assert(WIFEXITED(status) && (WEXITSTATUS(status) == 0));
}

/* Returns the byte that fills block `i` of the exec() test. */
static char exec_byte(int i)
{
    return ((char)('a' + (i % 26)));
}

/* Returns the time of the monotonic clock, in milliseconds. */
static long now_ms(void)
{
    struct timespec ts;
    assert(clock_gettime(CLOCK_MONOTONIC, &ts) == 0);
    return (((long)ts.tv_sec * 1000L) + (ts.tv_nsec / 1000000L));
}

/* Writes a byte to the descriptor that `arg` points to, after SETTLE_MS. */
static void *write_later(void *arg)
{
    sleep_ms(SETTLE_MS);
    assert(write(*(const int *)arg, "d", 1) == 1);
    return (NULL);
}

/* Sends SIGUSR1 to the thread that `arg` points to, after SETTLE_MS. */
static void *signal_later(void *arg)
{
    sleep_ms(SETTLE_MS);
    assert(pthread_kill(*(const pthread_t *)arg, SIGUSR1) == 0);
    return (NULL);
}

/* Records a call of the function of a notification, which `cb` requests, unless it is null. */
static void record_notice(const struct aiocb *cb)
{
    if ((cb != NULL) && (aio_error(cb) == EINPROGRESS)) {
        atomic_fetch_add(&early_notices, 1);
    }
    if (pthread_equal(pthread_self(), main_thread)) {
        atomic_fetch_add(&notices_on_main, 1);
    }
}

/* Function of the notification of a request, whose control block `value` points to. */
static void on_request(union sigval value)
{
    record_notice(value.sival_ptr);
    atomic_fetch_add(&notices, 1);
}

/* Function of the notification of a list, whose control blocks `value` points to, up to a null. */
static void on_list(union sigval value)
{
    for (struct aiocb *const *list = value.sival_ptr; *list != NULL; list++) {
        record_notice(*list);
    }
    atomic_fetch_add(&notices, 1);
}

/* Makes `event` notify a completion by calling `function` with `value`. */
static void notify_thread(struct sigevent *event, void (*function)(union sigval), void *value)
{
    memset(event, 0, sizeof(*event));
    event->sigev_notify = SIGEV_THREAD;
    event->sigev_notify_function = function;
    event->sigev_value.sival_ptr = value;
}

/* Waits until the functions of `expected` notifications were called in all. */
static void wait_notices(int expected)
{
    for (int i = 0; atomic_load(&notices) < expected; i++) {
        assert(i < POLL_LIMIT);
        sleep_ms(POLL_MS);
    }
}

/* Function of the timer of the test of a stream of notifications, which runs longer than its
 * period, so that the timer has a notification queued whenever it returns. */
static void on_tick(union sigval value)
{
    (void)value;
    atomic_fetch_add(&ticks, 1);
    sleep_ms(TICK_RUN_MS);
}

/* Function of a stream of notifications: queues the empty list that `value` points to, with itself
 * as its notification, until the stream stops, and then exits if `stream_exits` is set. */
static void on_stream(union sigval value)
{
    atomic_fetch_add(&stream_calls, 1);
    if (atomic_load(&stream_stop)) {
        atomic_store(&stream_stopped, 1);
        return;
    }
    struct sigevent sig;
    notify_thread(&sig, on_stream, value.sival_ptr);
    assert(lio_listio(LIO_NOWAIT, value.sival_ptr, 1, &sig) == 0);
    if (atomic_load(&stream_exits)) {
        pthread_exit(NULL);
    }
}

/* Waits until the timer and the stream of notifications called their functions `ticks_min` and
 * `stream_min` times in all, at most until `deadline`, in milliseconds of the monotonic clock. */
static void wait_stream(int ticks_min, int stream_min, long deadline)
{
    while ((atomic_load(&ticks) < ticks_min) || (atomic_load(&stream_calls) < stream_min)) {
        assert(now_ms() < deadline);
        sleep_ms(POLL_MS);
    }
}

/*
 * Runs a stream of notifications along with a periodic SIGEV_THREAD timer, whose function runs
 * longer than its period, and checks that both keep calling their functions. The function of the
 * stream calls pthread_exit() each time if `exits` is set.
 */
static void run_stream(int exits)
{
    long deadline = now_ms() + STREAM_TIMEOUT_MS;
    atomic_store(&ticks, 0);
    atomic_store(&stream_calls, 0);
    atomic_store(&stream_stop, 0);
    atomic_store(&stream_stopped, 0);
    atomic_store(&stream_exits, exits);

    // The stream runs before the timer starts.
    struct sigevent sig;
    notify_thread(&sig, on_stream, stream_list);
    assert(lio_listio(LIO_NOWAIT, stream_list, 1, &sig) == 0);
    wait_stream(0, 1, deadline);
    struct sigevent tick;
    notify_thread(&tick, on_tick, NULL);
    timer_t timer;
    assert(timer_create(CLOCK_MONOTONIC, &tick, &timer) == 0);
    struct itimerspec period = {{0, TICK_MS * 1000000L}, {0, TICK_MS * 1000000L}};
    assert(timer_settime(timer, 0, &period, NULL) == 0);

    // The timer calls its function while the stream runs, and the stream goes on meanwhile.
    wait_stream(STREAM_CALLS, 0, deadline);
    wait_stream(STREAM_CALLS, atomic_load(&stream_calls) + STREAM_CALLS, deadline);

    atomic_store(&stream_stop, 1);
    while (!atomic_load(&stream_stopped)) {
        assert(now_ms() < deadline);
        sleep_ms(POLL_MS);
    }
    assert(timer_delete(timer) == 0);
    // The function of the timer may still run.
    sleep_ms(SETTLE_MS);
}

/* Returns a descriptor number that is not open. */
static int closed_fd(int fd)
{
    int closed = dup(fd);
    assert(closed >= 0);
    assert(close(closed) == 0);
    return (closed);
}

/* Returns the number of open descriptors among the first INTERNAL_PROBES internal descriptors, all
 * of which must have the descriptor flags HELD_FLAGS, or -1 if one of them has other flags. */
static int count_internal(void)
{
    int count = 0;
    for (int fd = INTERNAL_MIN_FD; fd < (INTERNAL_MIN_FD + INTERNAL_PROBES); fd++) {
        errno = 0;
        int flags = fcntl(fd, F_GETFD);
        if (flags == HELD_FLAGS) {
            count++;
        } else if ((flags != -1) || (errno != EBADF)) {
            return (-1);
        }
    }
    return (count);
}

/* Checks that the second read of a list, on the descriptor number `closed`, which is not open, fails
 * with EBADF, although the duplicate of the descriptor `fd` of the first read takes that number. */
static void expect_unopened(int fd, int closed)
{
    char got[2] = {0};
    struct aiocb cbs[2];
    prepare(&cbs[0], fd, &got[0], 1, 0);
    prepare(&cbs[1], closed, &got[1], 1, 0);
    cbs[0].aio_lio_opcode = LIO_READ;
    cbs[1].aio_lio_opcode = LIO_READ;
    struct aiocb *reads[] = {&cbs[0], &cbs[1]};
    errno = 0;
    assert((lio_listio(LIO_WAIT, reads, 2, NULL) == -1) && (errno == EIO));
    expect_done(&cbs[0], 1);
    assert(aio_error(&cbs[1]) == EBADF);
    assert(aio_return(&cbs[1]) == -1);
}

/* Requests that queue_during_close() queues: a read from a gate pipe, and a read behind it. */
static struct aiocb gated, late;

/* Queues `gated` and `late` after SETTLE_MS, and then writes two bytes to the descriptor that `arg`
 * points to. */
static void *queue_during_close(void *arg)
{
    sleep_ms(SETTLE_MS);
    assert(aio_read(&gated) == 0);
    assert(aio_read(&late) == 0);
    assert(write(*(const int *)arg, "od", 2) == 2);
    return (NULL);
}

//==================================================================================================
// Tests
//==================================================================================================

/* Tests reads and writes at offsets. */
static void test_read_write(void)
{
    fprintf(stderr, "testing aio_write()/aio_read() at offsets ... ");

    // Two writes in progress at once, with a hole between them.
    int fd = create(FILE_PATH);
    char hello[] = "hello";
    char world[] = "world";
    struct aiocb first, second;
    prepare(&first, fd, hello, 5, 0);
    prepare(&second, fd, world, 5, 10);
    assert(aio_write(&first) == 0);
    assert(aio_write(&second) == 0);
    expect_done(&first, 5);
    expect_done(&second, 5);
    char buffer[16];
    memset(buffer, 'x', sizeof(buffer));
    assert(pread(fd, buffer, sizeof(buffer), 0) == 15);
    assert(memcmp(buffer, "hello\0\0\0\0\0world", 15) == 0);

    // aio_return() retrieves the return status once, and aio_error() still reports the error status.
    errno = 0;
    assert((aio_return(&first) == -1) && (errno == EINVAL));
    assert(aio_error(&first) == 0);

    // Reads at offsets, and past the end of the file.
    char out[3][8];
    memset(out, 'x', sizeof(out));
    struct aiocb reads[3];
    prepare(&reads[0], fd, out[0], 5, 10);
    prepare(&reads[1], fd, out[1], 3, 2);
    prepare(&reads[2], fd, out[2], 8, 100);
    for (int i = 0; i < 3; i++) {
        assert(aio_read(&reads[i]) == 0);
    }
    expect_done(&reads[0], 5);
    expect_done(&reads[1], 3);
    expect_done(&reads[2], 0);
    assert(memcmp(out[0], "world", 5) == 0);
    assert(memcmp(out[1], "llo", 3) == 0);

    // A control block whose return status was retrieved queues another request, which may be empty.
    // Only its request members change, so that the request starts from the state that aio_return()
    // left in the control block.
    memset(out[0], 'x', sizeof(out[0]));
    first.aio_buf = out[0];
    first.aio_nbytes = 3;
    first.aio_offset = 12;
    assert(aio_read(&first) == 0);
    expect_done(&first, 3);
    assert(memcmp(out[0], "rldxx", 5) == 0);
    first.aio_nbytes = 0;
    assert(aio_read(&first) == 0);
    expect_done(&first, 0);

    assert(close(fd) == 0);
    assert(unlink(FILE_PATH) == 0);

    fprintf(stderr, "passed\n");
}

/* Tests many requests in progress at once. */
static void test_many(void)
{
    fprintf(stderr, "testing many requests in progress at once ... ");

    static char blocks[NUM_BLOCKS][BLOCK_SIZE];
    static char copies[NUM_BLOCKS][BLOCK_SIZE];
    static struct aiocb cbs[NUM_BLOCKS];

    // Writes queued in the reverse order of their offsets.
    int fd = create(FILE_PATH);
    for (int i = 0; i < NUM_BLOCKS; i++) {
        memset(blocks[i], 'A' + i, BLOCK_SIZE);
        prepare(&cbs[i], fd, blocks[i], BLOCK_SIZE, (off_t)(NUM_BLOCKS - 1 - i) * BLOCK_SIZE);
        assert(aio_write(&cbs[i]) == 0);
    }
    for (int i = 0; i < NUM_BLOCKS; i++) {
        expect_done(&cbs[i], BLOCK_SIZE);
    }

    // Reads of every block.
    memset(copies, 0, sizeof(copies));
    for (int i = 0; i < NUM_BLOCKS; i++) {
        prepare(&cbs[i], fd, copies[i], BLOCK_SIZE, (off_t)i * BLOCK_SIZE);
        assert(aio_read(&cbs[i]) == 0);
    }
    for (int i = 0; i < NUM_BLOCKS; i++) {
        expect_done(&cbs[i], BLOCK_SIZE);
        assert(memcmp(copies[i], blocks[NUM_BLOCKS - 1 - i], BLOCK_SIZE) == 0);
    }

    assert(close(fd) == 0);
    assert(unlink(FILE_PATH) == 0);

    fprintf(stderr, "passed\n");
}

/* Tests a pipe, which cannot seek, and a description opened with O_APPEND. */
static void test_streams(void)
{
    fprintf(stderr, "testing pipes and O_APPEND ... ");

    // A pipe ignores the offsets of the requests. The write is queued first, as the read would
    // otherwise hold the worker.
    int fds[2];
    assert(pipe(fds) == 0);
    char data[] = "pipe";
    char got[8] = {0};
    struct aiocb rd, wr;
    prepare(&wr, fds[1], data, 4, 1000);
    prepare(&rd, fds[0], got, 4, 1000);
    assert(aio_write(&wr) == 0);
    assert(aio_read(&rd) == 0);
    expect_done(&wr, 4);
    expect_done(&rd, 4);
    assert(memcmp(got, "pipe", 4) == 0);
    assert(close(fds[0]) == 0);
    assert(close(fds[1]) == 0);

    // Writes to a description opened with O_APPEND append, in the order of their requests.
    int fd = create(FILE_PATH);
    assert(write(fd, "xy", 2) == 2);
    assert(close(fd) == 0);
    fd = open(FILE_PATH, O_WRONLY | O_APPEND);
    assert(fd >= 0);
    char ab[] = "ab";
    char cd[] = "cd";
    struct aiocb first, second;
    prepare(&first, fd, ab, 2, 0);
    prepare(&second, fd, cd, 2, 0);
    assert(aio_write(&first) == 0);
    assert(aio_write(&second) == 0);
    expect_done(&first, 2);
    expect_done(&second, 2);
    // TODO (#3753): check the file whatever the file system, once the RAMFS keeps O_APPEND.
    int appends = ((fcntl(fd, F_GETFL) & O_APPEND) != 0);
    assert(close(fd) == 0);
    if (appends) {
        fd = open(FILE_PATH, O_RDONLY);
        assert(fd >= 0);
        char content[8] = {0};
        assert(read(fd, content, sizeof(content)) == 6);
        assert(memcmp(content, "xyabcd", 6) == 0);
        assert(close(fd) == 0);
    }
    assert(unlink(FILE_PATH) == 0);

    fprintf(stderr, "passed\n");
}

/* Tests the errors that the calls report, and those that end requests. */
static void test_errors(void)
{
    fprintf(stderr, "testing errors ... ");

    // Null control blocks, and one that describes no request.
    struct aiocb cb;
    memset(&cb, 0, sizeof(cb));
    errno = 0;
    assert((aio_read(NULL) == -1) && (errno == EINVAL));
    errno = 0;
    assert((aio_write(NULL) == -1) && (errno == EINVAL));
    errno = 0;
    assert((aio_error(NULL) == -1) && (errno == EINVAL));
    errno = 0;
    assert((aio_return(NULL) == -1) && (errno == EINVAL));
    errno = 0;
    assert((aio_error(&cb) == -1) && (errno == EINVAL));
    errno = 0;
    assert((aio_return(&cb) == -1) && (errno == EINVAL));

    // Invalid requests fail at once: a negative priority offset, a length beyond SSIZE_MAX, a null
    // buffer, and notifications that are not supported: SIGEV_SIGNAL, SIGEV_THREAD without a
    // function, and an unknown method.
    int fd = create(FILE_PATH);
    char byte = 'b';
    prepare(&cb, fd, &byte, 1, 0);
    cb.aio_reqprio = -1;
    errno = 0;
    assert((aio_write(&cb) == -1) && (errno == EINVAL));
    prepare(&cb, fd, &byte, (size_t)SSIZE_MAX + 1, 0);
    errno = 0;
    assert((aio_read(&cb) == -1) && (errno == EINVAL));
    prepare(&cb, fd, NULL, 1, 0);
    errno = 0;
    assert((aio_read(&cb) == -1) && (errno == EINVAL));
    const int methods[] = {SIGEV_SIGNAL, SIGEV_THREAD, 99};
    for (size_t i = 0; i < (sizeof(methods) / sizeof(methods[0])); i++) {
        prepare(&cb, fd, &byte, 1, 0);
        cb.aio_sigevent.sigev_notify = methods[i];
        cb.aio_sigevent.sigev_signo = SIGUSR1;
        errno = 0;
        assert((aio_write(&cb) == -1) && (errno == EINVAL));
    }

    // Errors of the transfer end the request: a descriptor that is not open, and a negative offset.
    int closed = dup(fd);
    assert(closed >= 0);
    assert(close(closed) == 0);
    prepare(&cb, closed, &byte, 1, 0);
    assert(aio_read(&cb) == 0);
    assert(wait_for(&cb) == EBADF);
    assert(aio_return(&cb) == -1);
    prepare(&cb, fd, &byte, 1, -1);
    assert(aio_write(&cb) == 0);
    assert(wait_for(&cb) == EINVAL);
    assert(aio_return(&cb) == -1);

    // An empty request checks its descriptor too, as read() and write() do.
    prepare(&cb, -1, NULL, 0, 0);
    assert(aio_read(&cb) == 0);
    assert(wait_for(&cb) == EBADF);
    assert(aio_return(&cb) == -1);
    prepare(&cb, -1, NULL, 0, 0);
    assert(aio_write(&cb) == 0);
    assert(wait_for(&cb) == EBADF);
    assert(aio_return(&cb) == -1);

    assert(close(fd) == 0);
    assert(unlink(FILE_PATH) == 0);

    fprintf(stderr, "passed\n");
}

/* Tests the AIO_MAX limit, and the order in which the requests run. */
static void test_limit(void)
{
    fprintf(stderr, "testing AIO_MAX and the order of requests ... ");

    assert(AIO_MAX >= _POSIX_AIO_MAX);
    assert(sysconf(_SC_AIO_MAX) == AIO_MAX);

    // The first read waits for data from the pipe, so the requests behind it stay queued.
    static struct aiocb cbs[AIO_MAX];
    static char bytes[AIO_MAX];
    int fds[2];
    assert(pipe(fds) == 0);
    for (int i = 0; i < AIO_MAX; i++) {
        prepare(&cbs[i], fds[0], &bytes[i], 1, 0);
        assert(aio_read(&cbs[i]) == 0);
    }
    struct aiocb extra;
    char byte = 0;
    prepare(&extra, fds[0], &byte, 1, 0);
    errno = 0;
    assert((aio_read(&extra) == -1) && (errno == EAGAIN));
    assert(aio_error(&cbs[AIO_MAX - 1]) == EINPROGRESS);
    errno = 0;
    assert((aio_return(&cbs[AIO_MAX - 1]) == -1) && (errno == EINVAL));

    // The requests run in the order in which they were queued, so each reads the byte at its index.
    char data[AIO_MAX];
    for (int i = 0; i < AIO_MAX; i++) {
        data[i] = (char)i;
    }
    assert(write(fds[1], data, AIO_MAX) == AIO_MAX);
    for (int i = 0; i < AIO_MAX; i++) {
        expect_done(&cbs[i], 1);
        assert(bytes[i] == (char)i);
    }

    assert(close(fds[0]) == 0);
    assert(close(fds[1]) == 0);

    fprintf(stderr, "passed\n");
}

/* Tests that a signal that targets the process while the worker waits runs on the main thread. */
static void test_signals(void)
{
    fprintf(stderr, "testing signals while the worker waits ... ");

    struct sigaction action, previous;
    memset(&action, 0, sizeof(action));
    action.sa_handler = on_signal;
    assert(sigemptyset(&action.sa_mask) == 0);
    assert(sigaction(SIGUSR1, &action, &previous) == 0);

    // The worker blocks the signals that it could catch: while the main thread blocks SIGUSR1 too,
    // the signal stays pending, and once the main thread unblocks it, the main thread runs the
    // handler. The read still completes afterwards.
    int fds[2];
    assert(pipe(fds) == 0);
    char byte = 0;
    struct aiocb cb;
    prepare(&cb, fds[0], &byte, 1, 0);
    assert(aio_read(&cb) == 0);
    sleep_ms(SETTLE_MS);
    sigset_t usr1, mask, pending;
    assert(sigemptyset(&usr1) == 0);
    assert(sigaddset(&usr1, SIGUSR1) == 0);
    assert(sigprocmask(SIG_BLOCK, &usr1, &mask) == 0);
    caught = 0;
    assert(kill(getpid(), SIGUSR1) == 0);
    sleep_ms(SETTLE_MS);
    assert(!caught);
    assert(sigpending(&pending) == 0);
    assert(sigismember(&pending, SIGUSR1) == 1);
    assert(sigprocmask(SIG_SETMASK, &mask, NULL) == 0);
    for (int i = 0; !caught; i++) {
        assert(i < POLL_LIMIT);
        sleep_ms(POLL_MS);
    }
    assert(pthread_equal(handler_thread, pthread_self()));
    assert(aio_error(&cb) == EINPROGRESS);
    assert(write(fds[1], "s", 1) == 1);
    expect_done(&cb, 1);
    assert(byte == 's');

    assert(close(fds[0]) == 0);
    assert(close(fds[1]) == 0);
    assert(sigaction(SIGUSR1, &previous, NULL) == 0);

    fprintf(stderr, "passed\n");
}

/* Tests fork() while requests are in progress. */
static void test_fork(void)
{
    fprintf(stderr, "testing fork() with requests in progress ... ");

    // A read waits for data from a pipe, with a write queued behind it.
    int fds[2];
    assert(pipe(fds) == 0);
    int fd = create(FILE_PATH);
    char byte = 0;
    char parent[] = "parent";
    struct aiocb rd, wr;
    prepare(&rd, fds[0], &byte, 1, 0);
    prepare(&wr, fd, parent, 6, 0);
    assert(aio_read(&rd) == 0);
    assert(aio_write(&wr) == 0);
    sleep_ms(SETTLE_MS);

    // The child has no request in progress and no worker, and its requests run on a worker of its
    // own.
    pid_t pid = fork();
    assert(pid >= 0);
    if (pid == 0) {
        char child[] = "child";
        char got[8] = {0};
        struct aiocb cw, cr;
        prepare(&cw, fd, child, 5, 100);
        prepare(&cr, fd, got, 5, 100);
        if ((aio_write(&cw) != 0) || (aio_read(&cr) != 0)) {
            _exit(1);
        }
        if ((wait_for(&cw) != 0) || (aio_return(&cw) != 5)) {
            _exit(2);
        }
        if ((wait_for(&cr) != 0) || (aio_return(&cr) != 5) || (memcmp(got, "child", 5) != 0)) {
            _exit(3);
        }
        _exit(0);
    }
    join_child(pid);

    // The child ran none of the requests of the parent, whose write is still queued here.
    const char zeros[6] = {0};
    char buffer[8] = {0};
    assert(pread(fd, buffer, 6, 0) == 6);
    assert(memcmp(buffer, zeros, 6) == 0);

    // The requests of the parent complete once data arrives.
    assert(aio_error(&rd) == EINPROGRESS);
    assert(aio_error(&wr) == EINPROGRESS);
    assert(write(fds[1], "f", 1) == 1);
    expect_done(&rd, 1);
    expect_done(&wr, 6);
    assert(byte == 'f');
    assert(pread(fd, buffer, 6, 0) == 6);
    assert(memcmp(buffer, "parent", 6) == 0);
    assert(pread(fd, buffer, 5, 100) == 5);
    assert(memcmp(buffer, "child", 5) == 0);

    assert(close(fds[0]) == 0);
    assert(close(fds[1]) == 0);
    assert(close(fd) == 0);
    assert(unlink(FILE_PATH) == 0);

    fprintf(stderr, "passed\n");
}

/* Tests exec() while requests are in progress, which waits until the worker ran them. */
static void test_exec(void)
{
    fprintf(stderr, "testing exec() with requests in progress ... ");

    // The child queues writes behind a read that waits for data from `gate`, and a read into a
    // shared mapping of a file behind them, reports through `ready` that they are queued, and calls
    // exec(), which must wait for them, and then write back the mapping: the data arrives later.
    int gate[2];
    int ready[2];
    assert(pipe(gate) == 0);
    assert(pipe(ready) == 0);
    pid_t pid = fork();
    assert(pid >= 0);
    if (pid == 0) {
        static char blocks[NUM_BLOCKS][BLOCK_SIZE];
        static struct aiocb cbs[NUM_BLOCKS];
        static char zeros[BLOCK_SIZE];
        static struct aiocb into_map;
        int fd = open(EXEC_FILE_PATH, O_CREAT | O_TRUNC | O_RDWR, 0644);
        if (fd < 0) {
            _exit(1);
        }

        // A request that completed leaves a worker that exited, which the next request joins.
        char first[] = "first";
        struct aiocb cb;
        prepare(&cb, fd, first, 5, 0);
        if ((aio_write(&cb) != 0) || (wait_for(&cb) != 0) || (aio_return(&cb) != 5)) {
            _exit(2);
        }

        // Requests in progress, whose writes the next image checks.
        char byte = 0;
        prepare(&cb, gate[0], &byte, 1, 0);
        if (aio_read(&cb) != 0) {
            _exit(3);
        }
        for (int i = 0; i < NUM_BLOCKS; i++) {
            memset(blocks[i], exec_byte(i), BLOCK_SIZE);
            prepare(&cbs[i], fd, blocks[i], BLOCK_SIZE, 5 + ((off_t)i * BLOCK_SIZE));
            if (aio_write(&cbs[i]) != 0) {
                _exit(3);
            }
        }

        // A read of the first block into a shared mapping of another file, which the next image
        // checks too.
        int mapped = open(EXEC_MAP_PATH, O_CREAT | O_TRUNC | O_RDWR, 0644);
        if ((mapped < 0) || (write(mapped, zeros, BLOCK_SIZE) != BLOCK_SIZE)) {
            _exit(6);
        }
        char *map = mmap(NULL, BLOCK_SIZE, PROT_READ | PROT_WRITE, MAP_SHARED, mapped, 0);
        if (map == MAP_FAILED) {
            _exit(6);
        }
        prepare(&into_map, fd, map, BLOCK_SIZE, 5);
        if (aio_read(&into_map) != 0) {
            _exit(6);
        }

        if (write(ready[1], "r", 1) != 1) {
            _exit(4);
        }
        char *const argv[] = {(char *)"prog", (char *)EXEC_MARKER, NULL};
        (void)execv(TARGET_PATH, argv);
        _exit(5);
    }
    // A child that fails before it reports closes the last writer of `ready`, so that this read ends,
    // and the exit status of the child tells why.
    assert(close(ready[1]) == 0);
    char byte = 0;
    if (read(ready[0], &byte, 1) == 1) {
        sleep_ms(EXEC_SETTLE_MS);
        assert(write(gate[1], "g", 1) == 1);
    }
    join_child(pid);
    assert(close(gate[0]) == 0);
    assert(close(gate[1]) == 0);
    assert(close(ready[0]) == 0);
    assert(unlink(EXEC_FILE_PATH) == 0);
    assert(unlink(EXEC_MAP_PATH) == 0);

    fprintf(stderr, "passed\n");
}

/* Tests aio_suspend(). */
static void test_suspend(void)
{
    fprintf(stderr, "testing aio_suspend() ... ");

    // A read waits for data from a pipe. Null entries are ignored.
    int fds[2];
    assert(pipe(fds) == 0);
    char byte = 0;
    struct aiocb rd;
    prepare(&rd, fds[0], &byte, 1, 0);
    assert(aio_read(&rd) == 0);
    const struct aiocb *list[] = {NULL, &rd, NULL};

    // Invalid arguments: a negative length, a null list, and an invalid timeout.
    struct timespec timeout = {0, 1000000000L};
    errno = 0;
    assert((aio_suspend(list, -1, NULL) == -1) && (errno == EINVAL));
    errno = 0;
    assert((aio_suspend(NULL, 1, NULL) == -1) && (errno == EINVAL));
    errno = 0;
    assert((aio_suspend(list, 3, &timeout) == -1) && (errno == EINVAL));

    // A list without a request in progress returns at once.
    assert(aio_suspend(list, 0, NULL) == 0);
    assert(aio_suspend(list, 1, NULL) == 0);

    // The timeout passes while the read waits.
    timeout.tv_nsec = 0;
    errno = 0;
    assert((aio_suspend(list, 3, &timeout) == -1) && (errno == EAGAIN));
    timeout.tv_nsec = SETTLE_MS * 1000000L;
    long start = now_ms();
    errno = 0;
    assert((aio_suspend(list, 3, &timeout) == -1) && (errno == EAGAIN));
    assert((now_ms() - start) >= SETTLE_MS);

    // The handler of a caught signal interrupts the wait.
    struct sigaction action, previous;
    memset(&action, 0, sizeof(action));
    action.sa_handler = on_signal;
    assert(sigemptyset(&action.sa_mask) == 0);
    assert(sigaction(SIGUSR1, &action, &previous) == 0);
    caught = 0;
    pthread_t self = pthread_self();
    pthread_t helper;
    assert(pthread_create(&helper, NULL, signal_later, &self) == 0);
    errno = 0;
    assert((aio_suspend(list, 3, NULL) == -1) && (errno == EINTR));
    assert(caught && pthread_equal(handler_thread, self));
    assert(pthread_join(helper, NULL) == 0);
    assert(sigaction(SIGUSR1, &previous, NULL) == 0);
    assert(aio_error(&rd) == EINPROGRESS);

    // The read completes once data arrives, which ends the wait.
    assert(pthread_create(&helper, NULL, write_later, &fds[1]) == 0);
    assert(aio_suspend(list, 3, NULL) == 0);
    assert(aio_error(&rd) == 0);
    assert(pthread_join(helper, NULL) == 0);
    assert(aio_return(&rd) == 1);
    assert(byte == 'd');

    // A request that completed, and a control block that describes no request, return at once.
    struct aiocb none;
    memset(&none, 0, sizeof(none));
    const struct aiocb *done[] = {&none, &rd};
    assert(aio_suspend(done, 1, NULL) == 0);
    assert(aio_suspend(&done[1], 1, NULL) == 0);

    assert(close(fds[0]) == 0);
    assert(close(fds[1]) == 0);

    fprintf(stderr, "passed\n");
}

/* Tests aio_cancel(). */
static void test_cancel(void)
{
    fprintf(stderr, "testing aio_cancel() ... ");

    // A read waits for data from a pipe, so the writes behind it stay queued.
    int gate[2];
    assert(pipe(gate) == 0);
    char byte = 0;
    struct aiocb rd;
    prepare(&rd, gate[0], &byte, 1, 0);
    assert(aio_read(&rd) == 0);
    sleep_ms(SETTLE_MS);
    int fd = create(FILE_PATH);
    int other = dup(fd);
    assert(other >= 0);
    char data[] = "abcdef";
    struct aiocb cbs[3], kept;
    for (int i = 0; i < 3; i++) {
        prepare(&cbs[i], fd, &data[2 * i], 2, 2 * i);
        assert(aio_write(&cbs[i]) == 0);
    }
    prepare(&kept, other, data, 2, 10);
    assert(aio_write(&kept) == 0);

    // Errors: a descriptor that is not open, and a control block of another descriptor.
    errno = 0;
    assert((aio_cancel(closed_fd(fd), NULL) == -1) && (errno == EBADF));
    errno = 0;
    assert((aio_cancel(other, &cbs[0]) == -1) && (errno == EINVAL));
    assert(aio_error(&cbs[0]) == EINPROGRESS);

    // One queued request, and then the others on the descriptor, but not those on other ones.
    assert(aio_cancel(fd, &cbs[1]) == AIO_CANCELED);
    assert(aio_error(&cbs[1]) == ECANCELED);
    assert(aio_return(&cbs[1]) == -1);
    assert(aio_cancel(fd, &cbs[1]) == AIO_ALLDONE);
    assert(aio_cancel(fd, NULL) == AIO_CANCELED);
    assert(aio_cancel(fd, NULL) == AIO_ALLDONE);
    for (int i = 0; i < 3; i += 2) {
        assert(aio_error(&cbs[i]) == ECANCELED);
        assert(aio_return(&cbs[i]) == -1);
    }
    assert(aio_error(&kept) == EINPROGRESS);

    // The worker runs the read, which it cannot cancel.
    assert(aio_cancel(gate[0], &rd) == AIO_NOTCANCELED);
    assert(aio_cancel(gate[0], NULL) == AIO_NOTCANCELED);

    // The requests that were not canceled complete once data arrives.
    assert(write(gate[1], "c", 1) == 1);
    expect_done(&rd, 1);
    expect_done(&kept, 2);
    assert(aio_cancel(gate[0], &rd) == AIO_ALLDONE);
    const char expected[12] = {0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 'a', 'b'};
    char buffer[16];
    assert(pread(fd, buffer, sizeof(buffer), 0) == 12);
    assert(memcmp(buffer, expected, 12) == 0);

    assert(close(gate[0]) == 0);
    assert(close(gate[1]) == 0);
    assert(close(fd) == 0);
    assert(close(other) == 0);
    assert(unlink(FILE_PATH) == 0);

    fprintf(stderr, "passed\n");
}

/* Tests close() and dup2() on descriptors with requests in progress. */
static void test_close(void)
{
    fprintf(stderr, "testing close() with requests in progress ... ");

    // A read waits for data from a pipe, so the writes behind it stay queued.
    int gate[2];
    assert(pipe(gate) == 0);
    char byte = 0;
    struct aiocb rd;
    prepare(&rd, gate[0], &byte, 1, 0);
    assert(aio_read(&rd) == 0);
    sleep_ms(SETTLE_MS);
    int fd = create(FILE_PATH);
    int other = dup(fd);
    assert(other >= 0);
    int target = dup(fd);
    assert(target >= 0);
    char data[] = "data";
    struct aiocb wr, kept, moved;
    prepare(&wr, fd, data, 4, 0);
    prepare(&kept, other, data, 4, 4);
    prepare(&moved, target, data, 4, 8);
    assert(aio_write(&wr) == 0);
    assert(aio_write(&kept) == 0);
    assert(aio_write(&moved) == 0);

    // close() cancels the queued requests on its descriptor, but not those on other ones.
    assert(close(fd) == 0);
    assert(aio_error(&wr) == ECANCELED);
    assert(aio_return(&wr) == -1);
    assert(aio_error(&kept) == EINPROGRESS);

    // dup2() cancels the queued requests on its target, unless it fails and leaves it open: its
    // source is not open, or the target is at or above the soft limit on open files.
    errno = 0;
    assert((dup2(closed_fd(other), target) == -1) && (errno == EBADF));
    assert(aio_error(&moved) == EINPROGRESS);
    struct rlimit limits;
    assert(getrlimit(RLIMIT_NOFILE, &limits) == 0);
    const struct rlimit lowered = {.rlim_cur = (rlim_t)target, .rlim_max = limits.rlim_max};
    assert(setrlimit(RLIMIT_NOFILE, &lowered) == 0);
    errno = 0;
    assert((dup2(other, target) == -1) && (errno == EBADF));
    assert(setrlimit(RLIMIT_NOFILE, &limits) == 0);
    assert(aio_error(&moved) == EINPROGRESS);
    assert(dup2(other, target) == target);
    assert(aio_error(&moved) == ECANCELED);
    assert(aio_return(&moved) == -1);

    // close() waits until the worker completed the read, which it runs on the descriptor.
    assert(aio_cancel(gate[0], &rd) == AIO_NOTCANCELED);
    pthread_t helper;
    assert(pthread_create(&helper, NULL, write_later, &gate[1]) == 0);
    assert(close(gate[0]) == 0);
    assert(aio_error(&rd) == 0);
    assert(pthread_join(helper, NULL) == 0);
    assert(aio_return(&rd) == 1);
    assert(byte == 'd');

    // Only the request that was not canceled wrote to the file.
    expect_done(&kept, 4);
    const char expected[8] = {0, 0, 0, 0, 'd', 'a', 't', 'a'};
    char buffer[16];
    assert(pread(other, buffer, sizeof(buffer), 0) == 8);
    assert(memcmp(buffer, expected, 8) == 0);

    // A handler forks while close() waits for a read: the child, which has no worker, does not wait,
    // and writes the byte that the read waits for in its parent.
    int fds[2];
    assert(pipe(fds) == 0);
    prepare(&rd, fds[0], &byte, 1, 0);
    assert(aio_read(&rd) == 0);
    sleep_ms(SETTLE_MS);
    struct sigaction action, previous;
    memset(&action, 0, sizeof(action));
    action.sa_handler = fork_on_signal;
    assert(sigemptyset(&action.sa_mask) == 0);
    assert(sigaction(SIGUSR1, &action, &previous) == 0);
    pthread_t self = pthread_self();
    assert(pthread_create(&helper, NULL, signal_later, &self) == 0);
    int closed = close(fds[0]);
    if (forked == 0) {
        _exit(((closed == 0) && (write(fds[1], "f", 1) == 1)) ? 0 : 1);
    }
    assert(closed == 0);
    assert(forked > 0);
    join_child((pid_t)forked);
    assert(pthread_join(helper, NULL) == 0);
    assert(sigaction(SIGUSR1, &previous, NULL) == 0);
    assert(aio_error(&rd) == 0);
    assert(aio_return(&rd) == 1);
    assert(byte == 'f');
    assert(close(fds[1]) == 0);

    assert(close(gate[1]) == 0);
    assert(close(other) == 0);
    assert(close(target) == 0);
    assert(unlink(FILE_PATH) == 0);

    fprintf(stderr, "passed\n");
}

/* Tests requests on a descriptor that closes, and whose number open() then gives to a file, before
 * the worker runs them. */
static void test_reuse(void)
{
    fprintf(stderr, "testing requests on reused descriptor numbers ... ");

    // The worker runs a read from a pipe, which close() on its read end waits for. Meanwhile, a
    // helper queues a read from a gate pipe, which then holds the worker, and another read from the
    // pipe, and writes two bytes to the pipe, the first of which ends the first read.
    int gate[2], fds[2];
    assert(pipe(gate) == 0);
    assert(pipe(fds) == 0);
    char first = 0, gated_byte = 0, late_byte = 0;
    struct aiocb rd;
    prepare(&rd, fds[0], &first, 1, 0);
    assert(aio_read(&rd) == 0);
    sleep_ms(SETTLE_MS);
    prepare(&gated, gate[0], &gated_byte, 1, 0);
    prepare(&late, fds[0], &late_byte, 1, 0);
    pthread_t helper;
    assert(pthread_create(&helper, NULL, queue_during_close, &fds[1]) == 0);
    int number = fds[0];
    assert(close(fds[0]) == 0);
    assert(aio_error(&rd) == 0);
    assert(pthread_join(helper, NULL) == 0);
    assert(aio_return(&rd) == 1);
    assert(first == 'o');

    // A read on the number while it is not open, and then a file that open() gives the number, and a
    // read from the file, all before the worker runs the other read from the pipe.
    char stale_byte = 0;
    struct aiocb stale;
    prepare(&stale, number, &stale_byte, 1, 0);
    assert(aio_read(&stale) == 0);
    int fd = create(FILE_PATH);
    assert(fd == number);
    assert(write(fd, "new", 3) == 3);
    char got[3] = {0};
    struct aiocb now;
    prepare(&now, fd, got, 3, 0);
    assert(aio_read(&now) == 0);
    assert(aio_error(&late) == EINPROGRESS);

    // The other read from the pipe reads from it rather than the file, the read on the number that
    // was not open fails, and the read from the file reads from it.
    assert(write(gate[1], "g", 1) == 1);
    expect_done(&gated, 1);
    expect_done(&late, 1);
    assert(late_byte == 'd');
    assert(wait_for(&stale) == EBADF);
    assert(aio_return(&stale) == -1);
    expect_done(&now, 3);
    assert(memcmp(got, "new", 3) == 0);

    assert(close(gate[0]) == 0);
    assert(close(gate[1]) == 0);
    assert(close(fds[1]) == 0);
    assert(close(fd) == 0);
    assert(unlink(FILE_PATH) == 0);

    fprintf(stderr, "passed\n");
}

/* Tests the duplicates of their descriptors that requests hold until they complete, in internal
 * descriptors of the C library. */
static void test_held(void)
{
    fprintf(stderr, "testing the descriptors that requests hold ... ");

    // A read waits for data from a pipe, so the writes of a list behind it stay queued. Each
    // request holds an internal descriptor, close-on-exec and close-on-fork, although the soft
    // limit on open files leaves no descriptor free.
    int gate[2];
    assert(pipe(gate) == 0);
    int fd = create(FILE_PATH);
    int spare = closed_fd(fd);
    struct rlimit limits;
    assert(getrlimit(RLIMIT_NOFILE, &limits) == 0);
    const struct rlimit lowered = {.rlim_cur = (rlim_t)spare, .rlim_max = limits.rlim_max};
    assert(setrlimit(RLIMIT_NOFILE, &lowered) == 0);
    char byte = 0;
    struct aiocb rd;
    prepare(&rd, gate[0], &byte, 1, 0);
    assert(aio_read(&rd) == 0);
    char data[] = "held";
    struct aiocb wr, second;
    prepare(&wr, fd, data, 4, 0);
    prepare(&second, fd, data, 4, 4);
    wr.aio_lio_opcode = LIO_WRITE;
    second.aio_lio_opcode = LIO_WRITE;
    struct aiocb *writes[] = {&wr, &second};
    assert(lio_listio(LIO_NOWAIT, writes, 2, NULL) == 0);
    assert(count_internal() == 3);
    errno = 0;
    assert((dup(fd) == -1) && (errno == EMFILE));
    assert(setrlimit(RLIMIT_NOFILE, &limits) == 0);

    // The child of fork() has none of them.
    pid_t pid = fork();
    assert(pid >= 0);
    if (pid == 0) {
        _exit((count_internal() == 0) ? 0 : 1);
    }
    join_child(pid);

    // The program can replace none of them, and they take none of its numbers: open() returns the
    // lowest free one, and dup2() takes the one from which requests took them before.
    errno = 0;
    assert((dup2(fd, INTERNAL_MIN_FD) == -1) && (errno == EBADF));
    errno = 0;
    assert((fcntl(fd, F_DUPFD, INTERNAL_MIN_FD) == -1) && (errno == EINVAL));
    int other = create(OTHER_PATH);
    assert(other == spare);
    assert(dup2(other, FORMER_HELD_FD) == FORMER_HELD_FD);

    // A request releases its descriptor once it is canceled, or completes, which leaves those of
    // the program open, and their file unchanged.
    assert(aio_cancel(fd, &second) == AIO_CANCELED);
    assert(aio_error(&second) == ECANCELED);
    assert(aio_return(&second) == -1);
    assert(count_internal() == 2);
    assert(write(gate[1], "h", 1) == 1);
    expect_done(&rd, 1);
    expect_done(&wr, 4);
    assert(count_internal() == 0);
    char got[8];
    assert(pread(fd, got, sizeof(got), 0) == 4);
    assert(memcmp(got, data, 4) == 0);
    struct stat st;
    assert((fstat(FORMER_HELD_FD, &st) == 0) && (st.st_size == 0));
    assert(close(FORMER_HELD_FD) == 0);
    assert(close(other) == 0);
    assert(unlink(OTHER_PATH) == 0);

    // The duplicate of the first read of a list takes the number of the descriptor of the second
    // read, which is not open.
    expect_unopened(fd, INTERNAL_MIN_FD);

    assert(close(gate[0]) == 0);
    assert(close(gate[1]) == 0);
    assert(close(fd) == 0);
    assert(unlink(FILE_PATH) == 0);

    fprintf(stderr, "passed\n");
}

/* Tests that the record locks of the process outlive the duplicates of the descriptors of requests,
 * which the C library closes once the requests complete or are canceled, as the program closes no
 * descriptor of their file. */
static void test_record_locks(void)
{
    fprintf(stderr, "testing record locks with requests ... ");

    int fd = create(FILE_PATH);
    struct flock lock;
    memset(&lock, 0, sizeof(lock));
    lock.l_type = F_WRLCK;
    lock.l_whence = SEEK_SET;
    assert(fcntl(fd, F_SETLK, &lock) == 0);

    // A write completes, and another one, behind a read from an empty pipe, is canceled.
    int gate[2];
    assert(pipe(gate) == 0);
    char byte = 0;
    char data[] = "lock";
    struct aiocb rd, wr, canceled;
    prepare(&wr, fd, data, 4, 0);
    assert(aio_write(&wr) == 0);
    expect_done(&wr, 4);
    prepare(&rd, gate[0], &byte, 1, 0);
    assert(aio_read(&rd) == 0);
    prepare(&canceled, fd, data, 4, 4);
    assert(aio_write(&canceled) == 0);
    assert(aio_cancel(fd, &canceled) == AIO_CANCELED);
    assert(aio_error(&canceled) == ECANCELED);
    assert(aio_return(&canceled) == -1);
    assert(write(gate[1], "g", 1) == 1);
    expect_done(&rd, 1);

    // The process still holds its lock, which a child of fork() cannot take.
    pid_t pid = fork();
    assert(pid >= 0);
    if (pid == 0) {
        struct flock probe;
        memset(&probe, 0, sizeof(probe));
        probe.l_type = F_WRLCK;
        probe.l_whence = SEEK_SET;
        errno = 0;
        int taken = fcntl(fd, F_SETLK, &probe);
        _exit(((taken == -1) && ((errno == EAGAIN) || (errno == EACCES))) ? 0 : 1);
    }
    join_child(pid);

    lock.l_type = F_UNLCK;
    assert(fcntl(fd, F_SETLK, &lock) == 0);
    assert(close(gate[0]) == 0);
    assert(close(gate[1]) == 0);
    assert(close(fd) == 0);
    assert(unlink(FILE_PATH) == 0);

    fprintf(stderr, "passed\n");
}

/* Tests aio_fsync(). */
static void test_fsync(void)
{
    fprintf(stderr, "testing aio_fsync() ... ");

    // Errors: an invalid operation, a null control block, a descriptor that is not open, and a
    // notification that is not supported (SIGEV_SIGNAL).
    int fd = create(FILE_PATH);
    struct aiocb sync;
    prepare(&sync, fd, NULL, 0, 0);
    errno = 0;
    assert((aio_fsync(O_RDWR, &sync) == -1) && (errno == EINVAL));
    errno = 0;
    assert((aio_fsync(O_SYNC, NULL) == -1) && (errno == EINVAL));
    sync.aio_fildes = closed_fd(fd);
    errno = 0;
    assert((aio_fsync(O_SYNC, &sync) == -1) && (errno == EBADF));
    sync.aio_fildes = fd;
    sync.aio_sigevent.sigev_notify = SIGEV_SIGNAL;
    sync.aio_sigevent.sigev_signo = SIGUSR1;
    errno = 0;
    assert((aio_fsync(O_SYNC, &sync) == -1) && (errno == EINVAL));
    errno = 0;
    assert((aio_error(&sync) == -1) && (errno == EINVAL));

    // A synchronization completes once the requests queued before it completed. It ignores the
    // members that describe a transfer.
    static char blocks[NUM_BLOCKS][BLOCK_SIZE];
    static struct aiocb cbs[NUM_BLOCKS];
    for (int i = 0; i < NUM_BLOCKS; i++) {
        memset(blocks[i], 'A' + i, BLOCK_SIZE);
        prepare(&cbs[i], fd, blocks[i], BLOCK_SIZE, (off_t)i * BLOCK_SIZE);
        assert(aio_write(&cbs[i]) == 0);
    }
    prepare(&sync, fd, NULL, (size_t)SSIZE_MAX + 1, -1);
    sync.aio_reqprio = -1;
    assert(aio_fsync(O_SYNC, &sync) == 0);
    expect_done(&sync, 0);
    for (int i = 0; i < NUM_BLOCKS; i++) {
        assert(aio_error(&cbs[i]) == 0);
        assert(aio_return(&cbs[i]) == BLOCK_SIZE);
    }
    assert(aio_fsync(O_DSYNC, &sync) == 0);
    expect_done(&sync, 0);

    // A synchronization fails as a request queued before it on its descriptor did, which a read
    // from an empty pipe holds in the queue, and the next one succeeds.
    int gate[2];
    assert(pipe(gate) == 0);
    char byte = 0;
    struct aiocb rd, failing;
    prepare(&rd, gate[0], &byte, 1, 0);
    assert(aio_read(&rd) == 0);
    prepare(&failing, fd, blocks[0], 1, -1);
    assert(aio_write(&failing) == 0);
    assert(aio_fsync(O_SYNC, &sync) == 0);
    assert(write(gate[1], "g", 1) == 1);
    expect_done(&rd, 1);
    assert(wait_for(&failing) == EINVAL);
    assert(aio_return(&failing) == -1);
    assert(wait_for(&sync) == EINVAL);
    assert(aio_return(&sync) == -1);
    assert(aio_fsync(O_SYNC, &sync) == 0);
    expect_done(&sync, 0);
    assert(close(gate[0]) == 0);
    assert(close(gate[1]) == 0);

    assert(close(fd) == 0);
    assert(unlink(FILE_PATH) == 0);

    fprintf(stderr, "passed\n");
}

/* Tests lio_listio(), and the options and limits of asynchronous I/O. */
static void test_listio(void)
{
    fprintf(stderr, "testing lio_listio() ... ");

#if !defined(_POSIX_ASYNCHRONOUS_IO) || (_POSIX_ASYNCHRONOUS_IO < 200809L)
#error "<unistd.h> must define _POSIX_ASYNCHRONOUS_IO"
#endif
    assert(sysconf(_SC_ASYNCHRONOUS_IO) == 200809L);
    assert(AIO_LISTIO_MAX >= _POSIX_AIO_LISTIO_MAX);
    assert(sysconf(_SC_AIO_LISTIO_MAX) == AIO_LISTIO_MAX);

    // LIO_WAIT waits until the writes completed. Null entries and LIO_NOP are skipped.
    int fd = create(FILE_PATH);
    char data[] = "01234567";
    struct aiocb cbs[4];
    for (int i = 0; i < 4; i++) {
        prepare(&cbs[i], fd, &data[2 * i], 2, 2 * i);
        cbs[i].aio_lio_opcode = (i == 2) ? LIO_NOP : LIO_WRITE;
    }
    struct aiocb *writes[] = {&cbs[0], NULL, &cbs[1], &cbs[2], &cbs[3]};
    assert(lio_listio(LIO_WAIT, writes, 5, NULL) == 0);
    for (int i = 0; i < 4; i += (i == 1) ? 2 : 1) {
        assert(aio_error(&cbs[i]) == 0);
        assert(aio_return(&cbs[i]) == 2);
    }
    errno = 0;
    assert((aio_error(&cbs[2]) == -1) && (errno == EINVAL));
    const char expected[8] = {'0', '1', '2', '3', 0, 0, '6', '7'};
    char buffer[16];
    assert(pread(fd, buffer, sizeof(buffer), 0) == 8);
    assert(memcmp(buffer, expected, 8) == 0);

    // LIO_NOWAIT returns once the reads are queued, without a notification, or with SIGEV_NONE.
    char got[4][2];
    struct sigevent sig;
    memset(&sig, 0, sizeof(sig));
    sig.sigev_notify = SIGEV_NONE;
    for (int i = 0; i < 4; i++) {
        prepare(&cbs[i], fd, got[i], 2, 2 * i);
        cbs[i].aio_lio_opcode = LIO_READ;
    }
    struct aiocb *reads[] = {&cbs[0], &cbs[1], &cbs[2], &cbs[3]};
    assert(lio_listio(LIO_NOWAIT, reads, 2, NULL) == 0);
    assert(lio_listio(LIO_NOWAIT, &reads[2], 2, &sig) == 0);
    for (int i = 0; i < 4; i++) {
        expect_done(&cbs[i], 2);
        assert(memcmp(got[i], &expected[2 * i], 2) == 0);
    }

    // LIO_WAIT fails with EIO if a request fails, which reports its own error.
    prepare(&cbs[0], fd, got[0], 1, 0);
    cbs[0].aio_lio_opcode = LIO_READ;
    prepare(&cbs[1], closed_fd(fd), got[1], 1, 0);
    cbs[1].aio_lio_opcode = LIO_READ;
    struct aiocb *pair[] = {&cbs[0], &cbs[1]};
    errno = 0;
    assert((lio_listio(LIO_WAIT, pair, 2, NULL) == -1) && (errno == EIO));
    expect_done(&cbs[0], 1);
    assert(aio_error(&cbs[1]) == EBADF);
    assert(aio_return(&cbs[1]) == -1);

    // The handler of a caught signal interrupts LIO_WAIT, which leaves the requests in progress.
    int fds[2];
    assert(pipe(fds) == 0);
    char byte = 0;
    prepare(&cbs[0], fds[0], &byte, 1, 0);
    cbs[0].aio_lio_opcode = LIO_READ;
    struct aiocb *held[] = {&cbs[0]};
    struct sigaction action, previous;
    memset(&action, 0, sizeof(action));
    action.sa_handler = on_signal;
    assert(sigaction(SIGUSR1, &action, &previous) == 0);
    caught = 0;
    pthread_t self = pthread_self(), helper;
    assert(pthread_create(&helper, NULL, signal_later, &self) == 0);
    errno = 0;
    assert((lio_listio(LIO_WAIT, held, 1, NULL) == -1) && (errno == EINTR));
    assert(caught && pthread_equal(handler_thread, self));
    assert(pthread_join(helper, NULL) == 0);
    assert(sigaction(SIGUSR1, &previous, NULL) == 0);
    assert(aio_error(&cbs[0]) == EINPROGRESS);
    assert(write(fds[1], "l", 1) == 1);
    expect_done(&cbs[0], 1);
    assert(close(fds[0]) == 0);
    assert(close(fds[1]) == 0);

    // An invalid list queues no request: an invalid mode, length, operation, or notification, of
    // the list or of a request. LIO_WAIT ignores the notification of the list.
    static struct aiocb *many[AIO_LISTIO_MAX + 1];
    for (int i = 0; i < 2; i++) {
        prepare(&cbs[i], fd, got[i], 1, 0);
        cbs[i].aio_lio_opcode = LIO_READ;
    }
    errno = 0;
    assert((lio_listio(LIO_NOP, pair, 2, NULL) == -1) && (errno == EINVAL));
    errno = 0;
    assert((lio_listio(LIO_WAIT, pair, -1, NULL) == -1) && (errno == EINVAL));
    errno = 0;
    assert((lio_listio(LIO_WAIT, many, AIO_LISTIO_MAX + 1, NULL) == -1) && (errno == EINVAL));
    cbs[1].aio_lio_opcode = 99;
    errno = 0;
    assert((lio_listio(LIO_WAIT, pair, 2, NULL) == -1) && (errno == EINVAL));
    cbs[1].aio_lio_opcode = LIO_READ;
    sig.sigev_notify = SIGEV_SIGNAL;
    sig.sigev_signo = SIGUSR1;
    errno = 0;
    assert((lio_listio(LIO_NOWAIT, pair, 2, &sig) == -1) && (errno == EINVAL));
    cbs[1].aio_sigevent = sig;
    errno = 0;
    assert((lio_listio(LIO_WAIT, pair, 2, NULL) == -1) && (errno == EINVAL));
    for (int i = 0; i < 2; i++) {
        errno = 0;
        assert((aio_error(&cbs[i]) == -1) && (errno == EINVAL));
    }
    cbs[1].aio_sigevent.sigev_notify = SIGEV_NONE;
    assert(lio_listio(LIO_WAIT, pair, 2, &sig) == 0);
    expect_done(&cbs[0], 1);
    expect_done(&cbs[1], 1);

    // A list that does not fit in AIO_MAX queues no request, and its requests report EAGAIN.
    static struct aiocb queued[AIO_MAX - 1];
    static char bytes[AIO_MAX - 1];
    int gate[2];
    assert(pipe(gate) == 0);
    for (int i = 0; i < (AIO_MAX - 1); i++) {
        prepare(&queued[i], gate[0], &bytes[i], 1, 0);
        assert(aio_read(&queued[i]) == 0);
    }
    errno = 0;
    assert((lio_listio(LIO_NOWAIT, pair, 2, NULL) == -1) && (errno == EAGAIN));
    for (int i = 0; i < 2; i++) {
        assert(aio_error(&cbs[i]) == EAGAIN);
        assert(aio_return(&cbs[i]) == -1);
    }
    char fill[AIO_MAX - 1];
    memset(fill, 'q', sizeof(fill));
    assert(write(gate[1], fill, sizeof(fill)) == (ssize_t)sizeof(fill));
    for (int i = 0; i < (AIO_MAX - 1); i++) {
        expect_done(&queued[i], 1);
    }

    assert(close(gate[0]) == 0);
    assert(close(gate[1]) == 0);
    assert(close(fd) == 0);
    assert(unlink(FILE_PATH) == 0);

    fprintf(stderr, "passed\n");
}

/* Tests the notification of completions with SIGEV_THREAD. */
static void test_notify(void)
{
    fprintf(stderr, "testing SIGEV_THREAD notifications ... ");
    int base = atomic_load(&notices);

    // A write, a read, and a synchronization call their functions once they completed, on another
    // thread.
    int fd = create(FILE_PATH);
    char data[] = "notify";
    char got[6] = {0};
    struct aiocb wr, rd, sync;
    prepare(&wr, fd, data, 6, 0);
    notify_thread(&wr.aio_sigevent, on_request, &wr);
    assert(aio_write(&wr) == 0);
    wait_notices(base + 1);
    expect_done(&wr, 6);
    prepare(&rd, fd, got, 6, 0);
    notify_thread(&rd.aio_sigevent, on_request, &rd);
    assert(aio_read(&rd) == 0);
    wait_notices(base + 2);
    expect_done(&rd, 6);
    assert(memcmp(got, data, 6) == 0);
    prepare(&sync, fd, NULL, 0, 0);
    notify_thread(&sync.aio_sigevent, on_request, &sync);
    assert(aio_fsync(O_SYNC, &sync) == 0);
    wait_notices(base + 3);
    expect_done(&sync, 0);

    // A request that is canceled notifies its completion too. A read that waits for data from a
    // pipe holds it in the queue.
    int gate[2];
    assert(pipe(gate) == 0);
    char byte = 0;
    struct aiocb held, canceled;
    prepare(&held, gate[0], &byte, 1, 0);
    assert(aio_read(&held) == 0);
    prepare(&canceled, fd, got, 1, 0);
    notify_thread(&canceled.aio_sigevent, on_request, &canceled);
    assert(aio_read(&canceled) == 0);
    assert(aio_cancel(fd, &canceled) == AIO_CANCELED);
    wait_notices(base + 4);
    assert(aio_error(&canceled) == ECANCELED);
    assert(write(gate[1], "g", 1) == 1);
    expect_done(&held, 1);

    // A list notifies its completion once all its requests completed, which notify theirs. An empty
    // list notifies at once, and LIO_WAIT ignores the notification of the list.
    struct aiocb cbs[2];
    struct aiocb *list[] = {&cbs[0], &cbs[1], NULL};
    for (int i = 0; i < 2; i++) {
        prepare(&cbs[i], fd, &got[i], 1, i);
        cbs[i].aio_lio_opcode = LIO_READ;
        notify_thread(&cbs[i].aio_sigevent, on_request, &cbs[i]);
    }
    struct sigevent sig;
    notify_thread(&sig, on_list, list);
    assert(lio_listio(LIO_NOWAIT, list, 2, &sig) == 0);
    wait_notices(base + 7);
    for (int i = 0; i < 2; i++) {
        expect_done(&cbs[i], 1);
    }
    struct aiocb *none[] = {NULL};
    notify_thread(&sig, on_list, none);
    assert(lio_listio(LIO_NOWAIT, none, 1, &sig) == 0);
    wait_notices(base + 8);
    assert(lio_listio(LIO_WAIT, list, 2, &sig) == 0);
    wait_notices(base + 10);
    for (int i = 0; i < 2; i++) {
        expect_done(&cbs[i], 1);
    }

    // Each function ran once, on another thread, once its requests completed.
    sleep_ms(SETTLE_MS);
    assert(atomic_load(&notices) == (base + 10));
    assert(atomic_load(&early_notices) == 0);
    assert(atomic_load(&notices_on_main) == 0);

    assert(close(gate[0]) == 0);
    assert(close(gate[1]) == 0);
    assert(close(fd) == 0);
    assert(unlink(FILE_PATH) == 0);

    fprintf(stderr, "passed\n");
}

/* Tests fork() while a notification is pending. */
static void test_notify_fork(void)
{
    fprintf(stderr, "testing fork() with notifications pending ... ");

    // A read that waits for data from a pipe notifies its completion.
    int gate[2];
    assert(pipe(gate) == 0);
    char byte = 0;
    struct aiocb rd;
    prepare(&rd, gate[0], &byte, 1, 0);
    notify_thread(&rd.aio_sigevent, on_request, &rd);
    int base = atomic_load(&notices);
    assert(aio_read(&rd) == 0);

    // The child gets no notification of the requests of its parent, and its own requests notify
    // their completions.
    pid_t pid = fork();
    assert(pid >= 0);
    if (pid == 0) {
        sleep_ms(2 * SETTLE_MS);
        if (atomic_load(&notices) != base) {
            _exit(1);
        }
        int fd = create(FILE_PATH);
        char child[] = "child";
        struct aiocb wr;
        prepare(&wr, fd, child, 5, 0);
        notify_thread(&wr.aio_sigevent, on_request, &wr);
        if (aio_write(&wr) != 0) {
            _exit(2);
        }
        wait_notices(base + 1);
        if ((wait_for(&wr) != 0) || (aio_return(&wr) != 5) || (close(fd) != 0)) {
            _exit(3);
        }
        _exit(0);
    }
    assert(write(gate[1], "f", 1) == 1);
    wait_notices(base + 1);
    expect_done(&rd, 1);
    join_child(pid);
    assert(atomic_load(&notices) == (base + 1));
    assert(atomic_load(&early_notices) == 0);

    assert(close(gate[0]) == 0);
    assert(close(gate[1]) == 0);
    assert(unlink(FILE_PATH) == 0);

    fprintf(stderr, "passed\n");
}

/*
 * Queues, in a child, a write that notifies its completion behind a read that waits for data from
 * `gate`, and calls exec(), which waits for them, so that the notification is pending while exec()
 * runs. The exit status of the child is zero if exec() replaced the image, or if `writer` starts a
 * thread that writes the data, so that exec() fails, and the notification then arrives.
 */
static void exec_with_notice(int gate[2], int ready, int writer)
{
    int fd = open(EXEC_FILE_PATH, O_CREAT | O_TRUNC | O_RDWR, 0644);
    char byte = 0;
    char data[] = "exec";
    struct aiocb held, wr;
    prepare(&held, gate[0], &byte, 1, 0);
    prepare(&wr, fd, data, 4, 0);
    notify_thread(&wr.aio_sigevent, on_request, &wr);
    int base = atomic_load(&notices);
    if ((fd < 0) || (aio_read(&held) != 0) || (aio_write(&wr) != 0)) {
        _exit(1);
    }
    pthread_t thread;
    if (writer && (pthread_create(&thread, NULL, write_later, &gate[1]) != 0)) {
        _exit(2);
    }
    if ((ready >= 0) && (write(ready, "r", 1) != 1)) {
        _exit(3);
    }
    char *const argv[] = {(char *)"prog", (char *)EXEC_NOTIFY_MARKER, NULL};
    (void)execv(TARGET_PATH, argv);
    if (!writer || (errno != EPERM)) {
        _exit(4);
    }
    wait_notices(base + 1);
    if ((wait_for(&wr) != 0) || (aio_return(&wr) != 4) || (pthread_join(thread, NULL) != 0)) {
        _exit(5);
    }
    _exit(0);
}

/* Tests exec() while a notification is pending. */
static void test_notify_exec(void)
{
    fprintf(stderr, "testing exec() with notifications pending ... ");

    // An exec() that fails, as another thread remains, leaves the notification to the helper thread
    // that starts again.
    int gate[2];
    assert(pipe(gate) == 0);
    pid_t pid = fork();
    assert(pid >= 0);
    if (pid == 0) {
        exec_with_notice(gate, -1, 1);
    }
    join_child(pid);
    assert(close(gate[0]) == 0);
    assert(close(gate[1]) == 0);

    // An exec() that waits for the requests replaces the image once they completed, as in
    // test_exec(), although the notification is pending.
    int ready[2];
    assert(pipe(gate) == 0);
    assert(pipe(ready) == 0);
    pid = fork();
    assert(pid >= 0);
    if (pid == 0) {
        exec_with_notice(gate, ready[1], 0);
    }
    assert(close(ready[1]) == 0);
    char byte = 0;
    if (read(ready[0], &byte, 1) == 1) {
        sleep_ms(EXEC_SETTLE_MS);
        assert(write(gate[1], "g", 1) == 1);
    }
    join_child(pid);
    assert(close(gate[0]) == 0);
    assert(close(gate[1]) == 0);
    assert(close(ready[0]) == 0);
    assert(unlink(EXEC_FILE_PATH) == 0);

    fprintf(stderr, "passed\n");
}

/*
 * Tests a stream of notifications, which a function that queues an empty list with itself as its
 * notification keeps up, along with a periodic SIGEV_THREAD timer, whose function runs longer than
 * its period: the helper thread calls the functions of both in turn, so that neither keeps the
 * other from running, also when the function of the stream exits each time, so that new helper
 * threads keep taking over.
 */
static void test_notify_stream(void)
{
    fprintf(stderr, "testing a stream of notifications with a timer ... ");
    run_stream(0);
    run_stream(1);
    fprintf(stderr, "passed\n");
}
/*
 * Checks, in the image that exec() started, that the requests of the previous image completed, and
 * that this image runs requests. Returns zero on success, and a distinct non-zero code otherwise.
 */
static int verify_exec(void)
{
    // The internal descriptors of the previous image, close-on-exec, are closed.
    if (count_internal() != 0) {
        return (20);
    }

    static char buffer[5 + (NUM_BLOCKS * BLOCK_SIZE)];
    int fd = open(EXEC_FILE_PATH, O_RDONLY);
    if (fd < 0) {
        return (10);
    }
    if (read(fd, buffer, sizeof(buffer)) != (ssize_t)sizeof(buffer)) {
        return (11);
    }
    if (memcmp(buffer, "first", 5) != 0) {
        return (12);
    }
    for (int i = 0; i < NUM_BLOCKS; i++) {
        for (int j = 0; j < BLOCK_SIZE; j++) {
            if (buffer[5 + (i * BLOCK_SIZE) + j] != exec_byte(i)) {
                return (13);
            }
        }
    }

    char byte = 0;
    struct aiocb cb;
    prepare(&cb, fd, &byte, 1, 0);
    if ((aio_read(&cb) != 0) || (wait_for(&cb) != 0) || (aio_return(&cb) != 1) || (byte != 'f')) {
        return (14);
    }
    if (close(fd) != 0) {
        return (15);
    }

    // The read into the shared mapping completed before exec() wrote the mapping back.
    static char block[BLOCK_SIZE];
    int mapped = open(EXEC_MAP_PATH, O_RDONLY);
    if (mapped < 0) {
        return (16);
    }
    if (read(mapped, block, BLOCK_SIZE) != BLOCK_SIZE) {
        return (17);
    }
    for (int j = 0; j < BLOCK_SIZE; j++) {
        if (block[j] != exec_byte(0)) {
            return (18);
        }
    }
    if (close(mapped) != 0) {
        return (19);
    }
    return (0);
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

/**
 * @brief Tests POSIX asynchronous I/O.
 *
 * @param argc Number of command-line arguments.
 * @param argv List of command-line arguments: argv[1] is EXEC_MARKER in the image that the exec()
 * test starts.
 *
 * @returns Zero on success. If a test fails, the program aborts, or returns a non-zero code.
 */
int main(int argc, char *argv[])
{
    if ((argc >= 2) && (strcmp(argv[1], EXEC_MARKER) == 0)) {
        return (verify_exec());
    }
    if ((argc >= 2) && (strcmp(argv[1], EXEC_NOTIFY_MARKER) == 0)) {
        return (0);
    }
    main_thread = pthread_self();

    alarm(ALARM_SECONDS);

    test_read_write();
    test_many();
    test_streams();
    test_errors();
    test_limit();
    test_signals();
    test_fork();
    test_exec();
    test_suspend();
    test_cancel();
    test_close();
    test_reuse();
    test_held();
    test_record_locks();
    test_fsync();
    test_listio();
    test_notify();
    test_notify_fork();
    test_notify_exec();
    test_notify_stream();

    return (0);
}
