/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

/*
 * Regression test for reclaiming the daemon requests of a thread that exits while its siblings keep
 * running. Each scenario parks a request of a helper thread in a daemon and then ends the thread
 * with pthread_exit() from a signal handler, which runs before the C library can cancel the
 * request. The main thread then checks that the daemon no longer acts on behalf of the dead thread:
 * procd must not hand a child's exit status to the dead waiter, vfsd must not complete the write of
 * a dead pipe writer, vfsd must serve the reads and writes that wait behind a dead reader or
 * writer, a post of a named semaphore must reach a live waiter queued behind dead ones, and the
 * send of a dead thread must not keep the room of a waiting send of a message queue.
 *
 * A further scenario kills a child process whose write heads the writers of a full pipe. The
 * kernel reports the termination of its thread to vfsd before procd reports the exit of the
 * process, and vfsd must then serve the write of another child queued behind it.
 */

#include <errno.h>
#include <fcntl.h>
#include <mqueue.h>
#include <pthread.h>
#include <sched.h>
#include <semaphore.h>
#include <signal.h>
#include <stdatomic.h>
#include <string.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

/* Bounds the run, so that a reader starved by a dead reader fails the suite instead of hanging. */
#define TEST_TIMEOUT_SECONDS 30

/* Time given to a thread to park its request in a daemon, or to a sibling to park behind it. */
#define PARK_DELAY_MS 200

#define CHILD_EXIT_STATUS 42
#define PIPE_FILL_CHUNK_SIZE 4096
#define PIPE_FILL_BYTE 0x31
#define ORPHAN_WRITE_BYTE 0xa7
#define SIBLING_DATA_BYTE 0x5c

#define SEMAPHORE_NAME "/test-c-thread-exit"
#define MQUEUE_NAME "/test-c-thread-exit-mq"

/* Number of threads that die waiting for the named semaphore before a sibling waits for it. */
#define DEAD_SEMAPHORE_WAITERS 3

#define CHECK(step, condition) \
    do {                       \
        if (!(condition)) {    \
            return (step);     \
        }                      \
    } while (0)

/* Set by a helper thread right before it blocks in a daemon request. */
static atomic_int helper_ready;

/* Ends the thread that receives the signal, without returning to the interrupted request. */
static void exit_thread(int signum)
{
    (void)signum;
    pthread_exit(NULL);
}

static int delay_ms(long milliseconds)
{
    struct timespec delay = {
        .tv_sec = milliseconds / 1000,
        .tv_nsec = (milliseconds % 1000) * 1000000L,
    };

    while (nanosleep(&delay, &delay) != 0) {
        if (errno != EINTR) {
            return (-1);
        }
    }
    return (0);
}

static ssize_t read_retry(int fd, void *buffer, size_t count)
{
    for (;;) {
        ssize_t result = read(fd, buffer, count);
        if (result >= 0 || errno != EINTR) {
            return (result);
        }
    }
}

/* Starts a helper thread that announces in helper_ready that it is about to block. */
static int start_helper(pthread_t *helper, void *(*routine)(void *), void *arg)
{
    atomic_store(&helper_ready, 0);
    return (pthread_create(helper, NULL, routine, arg) == 0 ? 0 : -1);
}

/* Waits until a helper thread is about to block, then gives it time to park its request. */
static int wait_parked(void)
{
    while (atomic_load(&helper_ready) == 0) {
        (void)sched_yield();
    }
    return (delay_ms(PARK_DELAY_MS));
}

/*
 * Lets a helper thread park its request, then ends it from the signal handler. A helper whose
 * request completed returns a non-null value, which fails the scenario.
 */
static int stop_parked_helper(pthread_t helper)
{
    if (wait_parked() != 0) {
        return (-1);
    }
    if (pthread_kill(helper, SIGUSR1) != 0) {
        return (-1);
    }

    void *retval = (void *)1;
    if (pthread_join(helper, &retval) != 0) {
        return (-1);
    }
    return (retval == NULL ? 0 : -1);
}

static void *wait_for_child(void *arg)
{
    pid_t child = *(pid_t *)arg;
    int status = 0;

    atomic_store(&helper_ready, 1);
    (void)waitpid(child, &status, 0);
    return ((void *)1);
}

static void *write_orphan_byte(void *arg)
{
    int fd = *(int *)arg;
    const unsigned char value = ORPHAN_WRITE_BYTE;

    atomic_store(&helper_ready, 1);
    (void)write(fd, &value, sizeof(value));
    return ((void *)1);
}

static void *write_orphan_chunk(void *arg)
{
    int fd = *(int *)arg;
    unsigned char chunk[PIPE_FILL_CHUNK_SIZE];
    memset(chunk, ORPHAN_WRITE_BYTE, sizeof(chunk));

    atomic_store(&helper_ready, 1);
    (void)write(fd, chunk, sizeof(chunk));
    return ((void *)1);
}

static void *write_sibling_byte(void *arg)
{
    int fd = *(int *)arg;
    const unsigned char value = SIBLING_DATA_BYTE;

    atomic_store(&helper_ready, 1);
    return (write(fd, &value, sizeof(value)) == sizeof(value) ? NULL : (void *)1);
}

static void *read_orphan_byte(void *arg)
{
    int fd = *(int *)arg;
    unsigned char value = 0;

    atomic_store(&helper_ready, 1);
    (void)read(fd, &value, sizeof(value));
    return ((void *)1);
}

static void *write_sibling_byte_later(void *arg)
{
    int fd = *(int *)arg;
    const unsigned char value = SIBLING_DATA_BYTE;

    if (delay_ms(PARK_DELAY_MS) != 0) {
        return ((void *)1);
    }
    return (write(fd, &value, sizeof(value)) == sizeof(value) ? NULL : (void *)1);
}

static void *wait_orphan_semaphore(void *arg)
{
    sem_t *sem = arg;

    atomic_store(&helper_ready, 1);
    (void)sem_wait(sem);
    return ((void *)1);
}

static void *wait_sibling_semaphore(void *arg)
{
    sem_t *sem = arg;

    atomic_store(&helper_ready, 1);
    return (sem_wait(sem) == 0 ? NULL : (void *)1);
}

static void *send_orphan_message(void *arg)
{
    mqd_t mq = *(mqd_t *)arg;
    const char value = (char)ORPHAN_WRITE_BYTE;

    atomic_store(&helper_ready, 1);
    (void)mq_send(mq, &value, sizeof(value), 0);
    return ((void *)1);
}

static void *send_sibling_message(void *arg)
{
    mqd_t mq = *(mqd_t *)arg;
    const char value = (char)SIBLING_DATA_BYTE;

    atomic_store(&helper_ready, 1);
    return (mq_send(mq, &value, sizeof(value), 0) == 0 ? NULL : (void *)1);
}

/* Fills a pipe until a write would block, then makes the descriptor blocking again. */
static int fill_pipe(int fd, size_t *filled)
{
    int flags = fcntl(fd, F_GETFL);
    if (flags < 0 || fcntl(fd, F_SETFL, flags | O_NONBLOCK) != 0) {
        return (-1);
    }

    unsigned char buffer[PIPE_FILL_CHUNK_SIZE];
    memset(buffer, PIPE_FILL_BYTE, sizeof(buffer));
    size_t chunk_size = sizeof(buffer);
    *filled = 0;

    for (;;) {
        ssize_t count = write(fd, buffer, chunk_size);
        if (count > 0) {
            *filled += (size_t)count;
            continue;
        }
        if (count < 0 && errno == EINTR) {
            continue;
        }
        if (count < 0 && errno == EAGAIN) {
            if (chunk_size > 1) {
                chunk_size = 1;
                continue;
            }
            break;
        }
        (void)fcntl(fd, F_SETFL, flags);
        return (-1);
    }

    return (fcntl(fd, F_SETFL, flags));
}

/*
 * A thread that dies while waiting for a child must not take the exit status of the child, which
 * its sibling must still be able to reap.
 */
static int test_dead_waiter(void)
{
    int gate[2];
    CHECK(10, pipe(gate) == 0);

    pid_t child = fork();
    CHECK(11, child >= 0);
    if (child == 0) {
        unsigned char value = 0;
        (void)close(gate[1]);
        ssize_t count = read_retry(gate[0], &value, sizeof(value));
        _exit(count == sizeof(value) ? CHILD_EXIT_STATUS : 1);
    }
    CHECK(12, close(gate[0]) == 0);

    pthread_t waiter;
    CHECK(13, start_helper(&waiter, wait_for_child, &child) == 0);
    CHECK(14, stop_parked_helper(waiter) == 0);

    const unsigned char release = 0x6d;
    CHECK(15, write(gate[1], &release, sizeof(release)) == sizeof(release));
    CHECK(16, close(gate[1]) == 0);

    int status = 0;
    pid_t reaped;
    do {
        reaped = waitpid(child, &status, 0);
    } while (reaped < 0 && errno == EINTR);
    CHECK(17, reaped == child);
    CHECK(18, WIFEXITED(status));
    CHECK(19, WEXITSTATUS(status) == CHILD_EXIT_STATUS);
    return (0);
}

/*
 * A thread that dies while its write waits for space in a full pipe must not have its byte written
 * once its sibling drains the pipe.
 */
static int test_dead_pipe_writer(void)
{
    int fds[2];
    CHECK(20, pipe(fds) == 0);

    size_t filled = 0;
    CHECK(21, fill_pipe(fds[1], &filled) == 0);
    CHECK(22, filled > 0);

    pthread_t writer;
    CHECK(23, start_helper(&writer, write_orphan_byte, &fds[1]) == 0);
    CHECK(24, stop_parked_helper(writer) == 0);

    // Draining the pipe revives any writer still parked in vfsd.
    unsigned char buffer[PIPE_FILL_CHUNK_SIZE];
    size_t drained = 0;
    while (drained < filled) {
        size_t wanted = filled - drained;
        if (wanted > sizeof(buffer)) {
            wanted = sizeof(buffer);
        }
        ssize_t count = read_retry(fds[0], buffer, wanted);
        CHECK(25, count > 0);
        for (ssize_t i = 0; i < count; i++) {
            CHECK(26, buffer[i] == PIPE_FILL_BYTE);
        }
        drained += (size_t)count;
    }

    // With the only write end closed, the pipe must be empty: the dead writer wrote nothing.
    CHECK(27, close(fds[1]) == 0);
    unsigned char extra = 0;
    CHECK(28, read_retry(fds[0], &extra, sizeof(extra)) == 0);
    CHECK(29, close(fds[0]) == 0);
    return (0);
}

/*
 * A thread that dies while its read waits on an empty pipe must not hold up a sibling that then
 * waits on the same pipe.
 */
static int test_dead_pipe_reader(void)
{
    int fds[2];
    CHECK(30, pipe(fds) == 0);

    pthread_t reader;
    CHECK(31, start_helper(&reader, read_orphan_byte, &fds[0]) == 0);
    CHECK(32, stop_parked_helper(reader) == 0);

    // The main thread parks behind the dead reader before the writer supplies a byte.
    pthread_t writer;
    CHECK(33, pthread_create(&writer, NULL, write_sibling_byte_later, &fds[1]) == 0);
    unsigned char value = 0;
    ssize_t count = read_retry(fds[0], &value, sizeof(value));
    void *retval = (void *)1;
    CHECK(34, pthread_join(writer, &retval) == 0);
    CHECK(35, retval == NULL);
    CHECK(36, count == sizeof(value));
    CHECK(37, value == SIBLING_DATA_BYTE);

    CHECK(38, close(fds[0]) == 0);
    CHECK(39, close(fds[1]) == 0);
    return (0);
}

/*
 * A thread that dies while its write waits at the head of a full pipe must not hold up a sibling
 * write queued behind it once the pipe has room for the bytes of the sibling.
 */
static int test_dead_head_pipe_writer(void)
{
    int fds[2];
    CHECK(40, pipe(fds) == 0);

    size_t filled = 0;
    CHECK(41, fill_pipe(fds[1], &filled) == 0);

    // The dead writer needs room for a whole chunk, and its sibling for a single byte.
    pthread_t head;
    CHECK(42, start_helper(&head, write_orphan_chunk, &fds[1]) == 0);
    CHECK(43, wait_parked() == 0);
    pthread_t sibling;
    CHECK(44, start_helper(&sibling, write_sibling_byte, &fds[1]) == 0);
    CHECK(45, wait_parked() == 0);

    // Room for one byte does not let the head writer proceed, and the sibling stays behind it.
    unsigned char value = 0;
    CHECK(46, read_retry(fds[0], &value, sizeof(value)) == sizeof(value));
    CHECK(47, stop_parked_helper(head) == 0);

    void *retval = (void *)1;
    CHECK(48, pthread_join(sibling, &retval) == 0);
    CHECK(49, retval == NULL);
    CHECK(50, close(fds[0]) == 0);
    CHECK(51, close(fds[1]) == 0);
    return (0);
}

static pid_t waitpid_retry(pid_t pid, int *status)
{
    pid_t reaped;
    do {
        reaped = waitpid(pid, status, 0);
    } while (reaped < 0 && errno == EINTR);
    return (reaped);
}

/*
 * A process that dies while its write waits at the head of a full pipe must not hold up the write
 * of another process queued behind it once the pipe has room for the bytes of the latter.
 */
static int test_dead_head_pipe_writer_process(void)
{
    int fds[2];
    CHECK(80, pipe(fds) == 0);

    size_t filled = 0;
    CHECK(81, fill_pipe(fds[1], &filled) == 0);

    // The dead writer needs room for a whole chunk, and the queued writer for a single byte.
    pid_t head = fork();
    CHECK(82, head >= 0);
    if (head == 0) {
        unsigned char chunk[PIPE_FILL_CHUNK_SIZE];
        memset(chunk, ORPHAN_WRITE_BYTE, sizeof(chunk));
        (void)write(fds[1], chunk, sizeof(chunk));
        _exit(CHILD_EXIT_STATUS);
    }
    CHECK(83, delay_ms(PARK_DELAY_MS) == 0);
    pid_t queued = fork();
    CHECK(84, queued >= 0);
    if (queued == 0) {
        const unsigned char value = SIBLING_DATA_BYTE;
        _exit(write(fds[1], &value, sizeof(value)) == sizeof(value) ? 0 : 1);
    }
    CHECK(85, delay_ms(PARK_DELAY_MS) == 0);

    // Room for one byte does not let the head writer proceed, so the queued writer waits behind it.
    unsigned char value = 0;
    CHECK(86, read_retry(fds[0], &value, sizeof(value)) == sizeof(value));
    CHECK(87, kill(head, SIGKILL) == 0);
    int status = 0;
    CHECK(88, waitpid_retry(head, &status) == head);
    CHECK(89, !WIFEXITED(status) || WEXITSTATUS(status) != CHILD_EXIT_STATUS);

    // Nothing reads the pipe any more, so the queued write must complete in the room left.
    CHECK(90, waitpid_retry(queued, &status) == queued);
    CHECK(91, WIFEXITED(status) && WEXITSTATUS(status) == 0);
    CHECK(92, close(fds[0]) == 0);
    CHECK(93, close(fds[1]) == 0);
    return (0);
}

/*
 * Threads that die while they wait for a named semaphore must not take the post that a sibling
 * queued behind them waits for, nor any later post.
 */
static int test_dead_semaphore_waiters(void)
{
    sem_t *sem = sem_open(SEMAPHORE_NAME, O_CREAT | O_EXCL, 0600, 0);
    CHECK(60, sem != SEM_FAILED);
    CHECK(61, sem_unlink(SEMAPHORE_NAME) == 0);

    for (int i = 0; i < DEAD_SEMAPHORE_WAITERS; i++) {
        pthread_t waiter;
        CHECK(62, start_helper(&waiter, wait_orphan_semaphore, sem) == 0);
        CHECK(63, stop_parked_helper(waiter) == 0);
    }

    pthread_t sibling;
    CHECK(64, start_helper(&sibling, wait_sibling_semaphore, sem) == 0);
    CHECK(65, wait_parked() == 0);
    CHECK(66, sem_post(sem) == 0);
    void *retval = (void *)1;
    CHECK(67, pthread_join(sibling, &retval) == 0);
    CHECK(68, retval == NULL);

    // The sibling took the post, and the next one raises the value.
    CHECK(69, sem_trywait(sem) == -1 && errno == EAGAIN);
    CHECK(70, sem_post(sem) == 0);
    CHECK(71, sem_trywait(sem) == 0);
    CHECK(72, sem_close(sem) == 0);
    return (0);
}

/*
 * A thread that dies while its send waits for room in a full queue, which keeps as many waiting
 * sends as it holds messages, must not keep the room of a waiting send, which would fail the send
 * of a sibling with ENOMEM, nor have its message queued.
 */
static int test_dead_mqueue_sender(void)
{
    struct mq_attr attr = {.mq_maxmsg = 1, .mq_msgsize = 1};
    mqd_t mq = mq_open(MQUEUE_NAME, O_CREAT | O_EXCL | O_RDWR, 0600, &attr);
    CHECK(100, mq != (mqd_t)-1);
    mqd_t probe = mq_open(MQUEUE_NAME, O_RDONLY | O_NONBLOCK);
    CHECK(101, probe != (mqd_t)-1);
    CHECK(102, mq_unlink(MQUEUE_NAME) == 0);
    const char fill = (char)PIPE_FILL_BYTE;
    CHECK(103, mq_send(mq, &fill, sizeof(fill), 0) == 0);

    pthread_t sender;
    CHECK(104, start_helper(&sender, send_orphan_message, &mq) == 0);
    CHECK(105, stop_parked_helper(sender) == 0);

    // The send of the sibling waits for room, which the main thread then makes.
    pthread_t sibling;
    CHECK(106, start_helper(&sibling, send_sibling_message, &mq) == 0);
    CHECK(107, wait_parked() == 0);
    char value = 0;
    CHECK(108, mq_receive(mq, &value, sizeof(value), NULL) == sizeof(value));
    CHECK(109, value == fill);
    void *retval = (void *)1;
    CHECK(110, pthread_join(sibling, &retval) == 0);
    CHECK(111, retval == NULL);

    // The queue holds the message of the sibling, and not that of the dead sender.
    CHECK(112, mq_receive(mq, &value, sizeof(value), NULL) == sizeof(value));
    CHECK(113, value == (char)SIBLING_DATA_BYTE);
    CHECK(114, mq_receive(probe, &value, sizeof(value), NULL) == -1 && errno == EAGAIN);
    CHECK(115, mq_close(probe) == 0);
    CHECK(116, mq_close(mq) == 0);
    return (0);
}

int main(int argc, char *argv[])
{
    (void)argc;
    (void)argv;

    alarm(TEST_TIMEOUT_SECONDS);

    struct sigaction action = {0};
    action.sa_handler = exit_thread;
    CHECK(1, sigemptyset(&action.sa_mask) == 0);
    CHECK(2, sigaction(SIGUSR1, &action, NULL) == 0);

    int status = test_dead_waiter();
    if (status != 0) {
        return (status);
    }
    status = test_dead_pipe_writer();
    if (status != 0) {
        return (status);
    }
    status = test_dead_pipe_reader();
    if (status != 0) {
        return (status);
    }
    status = test_dead_head_pipe_writer();
    if (status != 0) {
        return (status);
    }
    status = test_dead_head_pipe_writer_process();
    if (status != 0) {
        return (status);
    }
    status = test_dead_semaphore_waiters();
    if (status != 0) {
        return (status);
    }
    status = test_dead_mqueue_sender();
    if (status != 0) {
        return (status);
    }

    alarm(0);
    return (0);
}
