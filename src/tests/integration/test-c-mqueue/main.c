/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

/*
 * Tests POSIX message queues, which the VFS daemon keeps: mq_open(), mq_close(), mq_unlink(),
 * mq_send(), mq_receive(), mq_timedsend(), mq_timedreceive(), mq_getattr(), and mq_setattr(),
 * within a process and across fork(). An mq_timedsend() on a full queue and an mq_timedreceive() on
 * an empty one must also time out at their deadlines while a periodic signal caught with SA_RESTART
 * keeps restarting them. The calls must accept arguments that a caller leaves partly uninitialized.
 */

//==================================================================================================
// Imports
//==================================================================================================

#include <assert.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <mqueue.h>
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

/* Maximum number of messages of the queues that the tests create. */
#define MAX_MESSAGES 4

/* Maximum size of the messages of the queues that the tests create, in bytes. */
#define MESSAGE_SIZE 64

/* Maximum size of the messages of a queue that is created without attributes, in bytes. */
#define DEFAULT_MESSAGE_SIZE 8192

/* Timeout of the calls that must time out, in milliseconds. */
#define TIMEOUT_MS 200

/* Time that a process sleeps to let another one block, in milliseconds. */
#define SETTLE_MS 100

/* Timeout of the calls that a periodic signal keeps restarting, in milliseconds. */
#define RESTART_TIMEOUT_MS 500

/* Time after which the periodic signal stops, so that a call that each restart extends ends too,
 * long past its deadline, in milliseconds. */
#define RESTART_STOP_MS 4000

/* Time by which a call that a periodic signal keeps restarting may end past its deadline, in
 * milliseconds. */
#define RESTART_SLACK_MS 1000

//==================================================================================================
// Helpers
//==================================================================================================

/* Buffer for received messages, large enough for every queue that the tests create. */
static char buffer[DEFAULT_MESSAGE_SIZE];

/* Number of SIGALRM signals caught. */
static volatile sig_atomic_t alarms = 0;

/* Timer that keeps restarting a call. */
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

/* Returns the number of milliseconds since `start`, a time of the monotonic clock. */
static long elapsed_ms(const struct timespec *start)
{
    struct timespec now = time_after(CLOCK_MONOTONIC, 0);
    return ((now.tv_sec - start->tv_sec) * 1000L + (now.tv_nsec - start->tv_nsec) / 1000000L);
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

/* Creates the queue `name` with the attributes of the tests, and opens it with `oflag`. */
static mqd_t create(const char *name, int oflag)
{
    struct mq_attr attr = {0, MAX_MESSAGES, MESSAGE_SIZE, 0};
    mqd_t mq = mq_open(name, O_CREAT | O_EXCL | oflag, 0600, &attr);
    assert(mq != (mqd_t)-1);
    return (mq);
}

/* Asserts that the attributes of `mq` are those of the tests, with `flags` and `messages`. */
static void assert_attributes(mqd_t mq, long flags, long messages)
{
    struct mq_attr attr;
    assert(mq_getattr(mq, &attr) == 0);
    assert((attr.mq_flags == flags) && (attr.mq_curmsgs == messages));
    assert((attr.mq_maxmsg == MAX_MESSAGES) && (attr.mq_msgsize == MESSAGE_SIZE));
}

/* Sends `text` with `priority` on `mq`. */
static void send_text(mqd_t mq, const char *text, unsigned priority)
{
    assert(mq_send(mq, text, strlen(text), priority) == 0);
}

/* Receives a message on `mq`, and asserts that it is `text` with `priority`. */
static void expect_text(mqd_t mq, const char *text, unsigned priority)
{
    unsigned received = ~0U;
    ssize_t length = mq_receive(mq, buffer, sizeof(buffer), &received);
    assert((length == (ssize_t)strlen(text)) && (received == priority));
    assert(memcmp(buffer, text, strlen(text)) == 0);
}

/* Waits for the child `pid` and asserts that it exited with status 0. */
static void join_child(pid_t pid)
{
    int status = 0;
    assert(waitpid(pid, &status, 0) == pid);
    assert(WIFEXITED(status) && WEXITSTATUS(status) == 0);
}

/* Kills the child `pid` once it had time to block, and reaps it. */
static void kill_child(pid_t pid)
{
    sleep_ms(SETTLE_MS);
    assert(kill(pid, SIGKILL) == 0);
    assert(waitpid(pid, NULL, 0) == pid);
}

/* Closes `mq`, and unlinks `name`. */
static void destroy(mqd_t mq, const char *name)
{
    assert(mq_close(mq) == 0);
    assert(mq_unlink(name) == 0);
}

//==================================================================================================
// Tests
//==================================================================================================

/* Tests the life cycle of a message queue within one process. */
static void test_open_close_unlink(void)
{
    fprintf(stderr, "testing mq_open()/mq_close()/mq_unlink() ... ");

    // A queue created without attributes has the defaults.
    mqd_t mq = mq_open("/mq-basic", O_CREAT | O_EXCL | O_RDWR, 0600, NULL);
    assert(mq != (mqd_t)-1);
    struct mq_attr attr;
    assert(mq_getattr(mq, &attr) == 0);
    assert((attr.mq_flags == 0) && (attr.mq_maxmsg == 10) && (attr.mq_curmsgs == 0));
    assert(attr.mq_msgsize == DEFAULT_MESSAGE_SIZE);
    errno = 0;
    assert(mq_open("/mq-basic", O_CREAT | O_EXCL | O_RDWR, 0600, NULL) == (mqd_t)-1 &&
           errno == EEXIST);

    // Each open gives a new descriptor, with or without the leading slash, and ignores the
    // attributes of O_CREAT if the queue exists.
    attr.mq_maxmsg = 1;
    mqd_t reader = mq_open("mq-basic", O_CREAT | O_RDONLY, 0600, &attr);
    assert((reader != (mqd_t)-1) && (reader != mq));
    send_text(mq, "hello", 1);
    expect_text(reader, "hello", 1);
    assert(mq_close(reader) == 0);
    errno = 0;
    assert(mq_close(reader) == -1 && errno == EBADF);

    // The queue keeps its messages until it is unlinked, and the processes that have it open keep
    // using it afterwards.
    send_text(mq, "kept", 2);
    assert(mq_close(mq) == 0);
    mq = mq_open("/mq-basic", O_RDWR);
    assert(mq != (mqd_t)-1);
    assert(mq_unlink("/mq-basic") == 0);
    errno = 0;
    assert(mq_unlink("/mq-basic") == -1 && errno == ENOENT);
    errno = 0;
    assert(mq_open("/mq-basic", O_RDWR) == (mqd_t)-1 && errno == ENOENT);
    mqd_t other = create("/mq-basic", O_RDWR);
    assert_attributes(other, 0, 0);
    expect_text(mq, "kept", 2);
    send_text(mq, "unlinked", 3);
    expect_text(mq, "unlinked", 3);
    assert(mq_close(mq) == 0);
    destroy(other, "/mq-basic");

    fprintf(stderr, "passed\n");
}

/* Tests that message queue operations reject invalid arguments. */
static void test_invalid_arguments(void)
{
    fprintf(stderr, "testing message queue errors ... ");

    const char *invalid[] = {"/", "", "/a/b", "/.", "/.."};
    for (size_t i = 0; i < sizeof(invalid) / sizeof(invalid[0]); i++) {
        errno = 0;
        assert(mq_open(invalid[i], O_CREAT | O_RDWR, 0600, NULL) == (mqd_t)-1 && errno == EINVAL);
        errno = 0;
        assert(mq_unlink(invalid[i]) == -1 && errno == EINVAL);
    }

    // The name may hold NAME_MAX bytes besides its leading slash.
    char name[NAME_MAX + 3];
    name[0] = '/';
    memset(&name[1], 'q', NAME_MAX + 1);
    name[NAME_MAX + 2] = '\0';
    errno = 0;
    assert(mq_open(name, O_CREAT | O_RDWR, 0600, NULL) == (mqd_t)-1 && errno == ENAMETOOLONG);
    name[NAME_MAX + 1] = '\0';
    destroy(create(name, O_RDWR), name);

    // A queue holds 1 to 256 messages of 1 to 65536 bytes, and the access mode must be valid.
    const long attributes[][2] = {{0, MESSAGE_SIZE},  {-1, MESSAGE_SIZE}, {257, MESSAGE_SIZE},
                                  {MAX_MESSAGES, 0},  {MAX_MESSAGES, -1}, {MAX_MESSAGES, 65537}};
    for (size_t i = 0; i < sizeof(attributes) / sizeof(attributes[0]); i++) {
        struct mq_attr attr = {0, attributes[i][0], attributes[i][1], 0};
        errno = 0;
        assert(mq_open("/mq-errors", O_CREAT | O_RDWR, 0600, &attr) == (mqd_t)-1 &&
               errno == EINVAL);
    }
    errno = 0;
    assert(mq_open("/mq-errors", O_CREAT | O_WRONLY | O_RDWR, 0600, NULL) == (mqd_t)-1 &&
           errno == EINVAL);

    // The access mode of a descriptor restricts its operations.
    mqd_t writer = create("/mq-errors", O_WRONLY);
    mqd_t reader = mq_open("/mq-errors", O_RDONLY);
    assert(reader != (mqd_t)-1);
    errno = 0;
    assert(mq_receive(writer, buffer, sizeof(buffer), NULL) == -1 && errno == EBADF);
    errno = 0;
    assert(mq_send(reader, "x", 1, 0) == -1 && errno == EBADF);

    // A message may not exceed the maximum size of the queue, nor the buffer of a receive be
    // shorter than it, and a priority must be below MQ_PRIO_MAX.
    char message[MESSAGE_SIZE + 1];
    memset(message, 'm', sizeof(message));
    errno = 0;
    assert(mq_send(writer, message, sizeof(message), 0) == -1 && errno == EMSGSIZE);
    errno = 0;
    assert(mq_send(writer, "x", 1, MQ_PRIO_MAX) == -1 && errno == EINVAL);
    assert(sysconf(_SC_MQ_PRIO_MAX) == MQ_PRIO_MAX);
    assert(mq_send(writer, message, MESSAGE_SIZE, MQ_PRIO_MAX - 1) == 0);
    errno = 0;
    assert(mq_receive(reader, buffer, MESSAGE_SIZE - 1, NULL) == -1 && errno == EMSGSIZE);
    unsigned priority = 0;
    assert(mq_receive(reader, buffer, MESSAGE_SIZE, &priority) == MESSAGE_SIZE);
    assert((priority == MQ_PRIO_MAX - 1) && (memcmp(buffer, message, MESSAGE_SIZE) == 0));

    // A process has at most MQ_OPEN_MAX descriptors, two of which are open.
    assert(sysconf(_SC_MQ_OPEN_MAX) == MQ_OPEN_MAX);
    mqd_t descriptors[MQ_OPEN_MAX];
    for (int i = 2; i < MQ_OPEN_MAX; i++) {
        assert((descriptors[i] = mq_open("/mq-errors", O_RDONLY)) != (mqd_t)-1);
    }
    errno = 0;
    assert(mq_open("/mq-errors", O_RDONLY) == (mqd_t)-1 && errno == EMFILE);
    for (int i = 2; i < MQ_OPEN_MAX; i++) {
        assert(mq_close(descriptors[i]) == 0);
    }

    // A closed descriptor is invalid.
    assert(mq_close(reader) == 0);
    struct mq_attr attr;
    errno = 0;
    assert(mq_getattr(reader, &attr) == -1 && errno == EBADF);
    errno = 0;
    assert(mq_receive(reader, buffer, sizeof(buffer), NULL) == -1 && errno == EBADF);
    destroy(writer, "/mq-errors");

    fprintf(stderr, "passed\n");
}

/* Tests that a receive gets the oldest message of the highest priority. */
static void test_priorities(void)
{
    fprintf(stderr, "testing message priorities ... ");

    mqd_t mq = create("/mq-priority", O_RDWR);
    send_text(mq, "low", 1);
    send_text(mq, "first", 5);
    assert(mq_send(mq, "", 0, 0) == 0);
    send_text(mq, "second", 5);
    assert_attributes(mq, 0, MAX_MESSAGES);
    expect_text(mq, "first", 5);
    expect_text(mq, "second", 5);
    expect_text(mq, "low", 1);
    expect_text(mq, "", 0);
    destroy(mq, "/mq-priority");

    fprintf(stderr, "passed\n");
}

/* Tests O_NONBLOCK, and mq_setattr(), which sets it. */
static void test_nonblock(void)
{
    fprintf(stderr, "testing O_NONBLOCK and mq_setattr() ... ");

    mqd_t mq = create("/mq-nonblock", O_RDWR | O_NONBLOCK);
    assert_attributes(mq, O_NONBLOCK, 0);
    errno = 0;
    assert(mq_receive(mq, buffer, sizeof(buffer), NULL) == -1 && errno == EAGAIN);
    for (int i = 0; i < MAX_MESSAGES; i++) {
        send_text(mq, "full", 0);
    }
    errno = 0;
    assert(mq_send(mq, "late", 4, 0) == -1 && errno == EAGAIN);

    // mq_setattr() sets only the O_NONBLOCK flag of the description, and returns the attributes
    // before the call.
    struct mq_attr attr = {0, 1, 1, 1};
    struct mq_attr old;
    assert(mq_setattr(mq, &attr, &old) == 0);
    assert((old.mq_flags == O_NONBLOCK) && (old.mq_curmsgs == MAX_MESSAGES));
    assert((old.mq_maxmsg == MAX_MESSAGES) && (old.mq_msgsize == MESSAGE_SIZE));
    assert_attributes(mq, 0, MAX_MESSAGES);

    // Another open of the queue has a description of its own.
    mqd_t other = mq_open("/mq-nonblock", O_RDWR | O_NONBLOCK);
    assert(other != (mqd_t)-1);
    assert_attributes(other, O_NONBLOCK, MAX_MESSAGES);
    attr.mq_flags = O_NONBLOCK;
    assert(mq_setattr(mq, &attr, NULL) == 0);
    assert_attributes(mq, O_NONBLOCK, MAX_MESSAGES);
    for (int i = 0; i < MAX_MESSAGES; i++) {
        expect_text(other, "full", 0);
    }
    errno = 0;
    assert(mq_receive(mq, buffer, sizeof(buffer), NULL) == -1 && errno == EAGAIN);
    assert(mq_close(other) == 0);
    destroy(mq, "/mq-nonblock");

    fprintf(stderr, "passed\n");
}

/* Tests that the calls read only the members of their arguments that they use, and never read their
 * output storage, which C callers may leave uninitialized. */
static void test_uninitialized(void)
{
    fprintf(stderr, "testing message queues with uninitialized storage ... ");

    // mq_open() reads only the maximum number of messages and their maximum size.
    struct mq_attr attr;
    attr.mq_maxmsg = MAX_MESSAGES;
    attr.mq_msgsize = MESSAGE_SIZE;
    mqd_t mq = mq_open("/mq-uninit", O_CREAT | O_EXCL | O_RDWR, 0600, &attr);
    assert(mq != (mqd_t)-1);
    assert_attributes(mq, 0, 0);

    // A structure travels with its padding, into a buffer and a priority left uninitialized.
    struct padded {
        char tag;
        int value;
        short count;
    } sent, received;
    sent.tag = 't';
    sent.value = 0x12345678;
    sent.count = -42;
    assert(mq_send(mq, (const char *)&sent, sizeof(sent), 7) == 0);
    char storage[MESSAGE_SIZE];
    unsigned priority;
    assert(mq_receive(mq, storage, sizeof(storage), &priority) == (ssize_t)sizeof(sent));
    memcpy(&received, storage, sizeof(received));
    assert((priority == 7) && (received.tag == sent.tag));
    assert((received.value == sent.value) && (received.count == sent.count));

    // mq_setattr() reads only the flags, and stores all the attributes before the call.
    struct mq_attr nonblock;
    nonblock.mq_flags = O_NONBLOCK;
    struct mq_attr old;
    assert(mq_setattr(mq, &nonblock, &old) == 0);
    assert((old.mq_flags == 0) && (old.mq_curmsgs == 0));
    assert((old.mq_maxmsg == MAX_MESSAGES) && (old.mq_msgsize == MESSAGE_SIZE));
    assert_attributes(mq, O_NONBLOCK, 0);
    destroy(mq, "/mq-uninit");

    fprintf(stderr, "passed\n");
}

/* Tests that a child inherits the descriptors of its parent, which refer to the same descriptions,
 * and that each process ends a blocking call of the other. */
static void test_fork(void)
{
    fprintf(stderr, "testing message queues across fork() ... ");

    mqd_t request = create("/mq-request", O_RDWR);
    mqd_t reply = create("/mq-reply", O_RDWR);
    for (int i = 0; i < MAX_MESSAGES; i++) {
        send_text(reply, "full", 0);
    }
    pid_t pid = fork();
    assert(pid >= 0);
    if (pid == 0) {
        // The receive waits for the request of the parent, and the send for room in the full reply
        // queue, which the parent makes.
        unsigned priority = 0;
        if ((mq_receive(request, buffer, sizeof(buffer), &priority) != 4) || (priority != 1) ||
            (memcmp(buffer, "ping", 4) != 0) || (mq_send(reply, "pong", 4, 2) != 0)) {
            _exit(1);
        }
        struct mq_attr attr = {O_NONBLOCK, 0, 0, 0};
        _exit((mq_setattr(request, &attr, NULL) == 0) ? 0 : 2);
    }

    sleep_ms(SETTLE_MS);
    send_text(request, "ping", 1);
    sleep_ms(SETTLE_MS);
    int pongs = 0;
    for (int i = 0; i <= MAX_MESSAGES; i++) {
        unsigned priority = 0;
        assert(mq_receive(reply, buffer, sizeof(buffer), &priority) == 4);
        pongs += (priority == 2) && (memcmp(buffer, "pong", 4) == 0);
        assert((priority == 2) || (memcmp(buffer, "full", 4) == 0));
    }
    assert(pongs == 1);
    join_child(pid);

    // The child set O_NONBLOCK on the description that both processes share.
    assert_attributes(request, O_NONBLOCK, 0);
    destroy(request, "/mq-request");
    destroy(reply, "/mq-reply");

    fprintf(stderr, "passed\n");
}

/* Tests that a caught signal interrupts a blocked mq_send() or mq_receive(). */
static void test_eintr(void)
{
    fprintf(stderr, "testing mq_send()/mq_receive() interrupted by a signal ... ");

    struct sigaction action, previous;
    memset(&action, 0, sizeof(action));
    action.sa_handler = on_alarm;
    assert(sigemptyset(&action.sa_mask) == 0);
    assert(sigaction(SIGALRM, &action, &previous) == 0);

    // A later message does not go to the interrupted receive.
    mqd_t mq = create("/mq-eintr", O_RDWR);
    alarms = 0;
    alarm(1);
    errno = 0;
    assert(mq_receive(mq, buffer, sizeof(buffer), NULL) == -1 && errno == EINTR);
    assert(alarms == 1);
    send_text(mq, "after", 0);
    assert_attributes(mq, 0, 1);
    expect_text(mq, "after", 0);

    // The message of the interrupted send is discarded.
    for (int i = 0; i < MAX_MESSAGES; i++) {
        send_text(mq, "full", 0);
    }
    alarms = 0;
    alarm(1);
    errno = 0;
    assert(mq_send(mq, "late", 4, 1) == -1 && errno == EINTR);
    assert(alarms == 1);
    for (int i = 0; i < MAX_MESSAGES; i++) {
        expect_text(mq, "full", 0);
    }
    assert_attributes(mq, 0, 0);

    assert(sigaction(SIGALRM, &previous, NULL) == 0);
    destroy(mq, "/mq-eintr");

    fprintf(stderr, "passed\n");
}

/* Tests mq_timedsend() and mq_timedreceive(). */
static void test_timed(void)
{
    fprintf(stderr, "testing mq_timedsend()/mq_timedreceive() ... ");

    // A receive on an empty queue and a send on a full queue fail at their deadlines.
    mqd_t mq = create("/mq-timed", O_RDWR);
    struct timespec start = time_after(CLOCK_MONOTONIC, 0);
    struct timespec deadline = time_after(CLOCK_REALTIME, TIMEOUT_MS);
    errno = 0;
    assert(mq_timedreceive(mq, buffer, sizeof(buffer), NULL, &deadline) == -1 &&
           errno == ETIMEDOUT);
    assert(elapsed_ms(&start) >= TIMEOUT_MS / 2);
    for (int i = 0; i < MAX_MESSAGES; i++) {
        send_text(mq, "full", 0);
    }
    start = time_after(CLOCK_MONOTONIC, 0);
    deadline = time_after(CLOCK_REALTIME, TIMEOUT_MS);
    errno = 0;
    assert(mq_timedsend(mq, "late", 4, 1, &deadline) == -1 && errno == ETIMEDOUT);
    assert(elapsed_ms(&start) >= TIMEOUT_MS / 2);
    struct timespec invalid = {0, 1000000000L};
    errno = 0;
    assert(mq_timedsend(mq, "late", 4, 1, &invalid) == -1 && errno == EINVAL);

    // A deadline that passed does not prevent taking a message, or adding one to a queue with
    // room.
    unsigned priority = ~0U;
    assert(mq_timedreceive(mq, buffer, sizeof(buffer), &priority, &deadline) == 4);
    assert(priority == 0);
    assert(mq_timedsend(mq, "late", 4, 1, &deadline) == 0);
    expect_text(mq, "late", 1);
    for (int i = 1; i < MAX_MESSAGES; i++) {
        expect_text(mq, "full", 0);
    }
    errno = 0;
    assert(mq_timedreceive(mq, buffer, sizeof(buffer), NULL, &invalid) == -1 && errno == EINVAL);
    struct timespec before_epoch = {-1, 900000000L};
    errno = 0;
    assert(mq_timedreceive(mq, buffer, sizeof(buffer), NULL, &before_epoch) == -1 &&
           errno == ETIMEDOUT);

    // A message from another process ends a timed receive before its deadline.
    pid_t pid = fork();
    assert(pid >= 0);
    if (pid == 0) {
        sleep_ms(SETTLE_MS);
        _exit((mq_send(mq, "wake", 4, 3) == 0) ? 0 : 1);
    }
    deadline = time_after(CLOCK_REALTIME, 10 * 1000);
    assert(mq_timedreceive(mq, buffer, sizeof(buffer), &priority, &deadline) == 4);
    assert((priority == 3) && (memcmp(buffer, "wake", 4) == 0));
    join_child(pid);
    destroy(mq, "/mq-timed");

    fprintf(stderr, "passed\n");
}

/* Calls mq_timedsend() on `mq` if `send`, or mq_timedreceive() otherwise, which must wait, until
 * RESTART_TIMEOUT_MS from now, while `restarter` interrupts the call every `period_ns` nanoseconds
 * with a signal caught with SA_RESTART, and checks that the call fails at its deadline. */
static void timed_restarted(mqd_t mq, int send, long period_ns)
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
    ssize_t result = send ? mq_timedsend(mq, "late", 4, 1, &deadline)
                          : mq_timedreceive(mq, buffer, sizeof(buffer), NULL, &deadline);
    int error = errno;
    long waited = elapsed_ms(&start);
    struct timespec now = time_after(CLOCK_REALTIME, 0);
    assert(timer_settime(restarter, 0, &disarm, NULL) == 0);
    int caught = alarms;
    fprintf(stderr, "(%ld ms, %d signals) ", waited, caught);

    // The call fails once its deadline passed, and not once the signal stops. The signal
    // interrupted it more than once, so that a restarted call was restarted again.
    assert(result == -1 && error == ETIMEDOUT);
    assert(reached(now, deadline));
    assert(waited <= RESTART_TIMEOUT_MS + RESTART_SLACK_MS);
    assert(caught >= 2);
}

/* Tests that mq_timedreceive() on an empty queue and mq_timedsend() on a full one time out at their
 * deadlines while a periodic signal caught with SA_RESTART keeps interrupting them: each restart
 * keeps the deadline, also when a signal is due whenever the kernel checks the deadline, as one
 * every millisecond is. */
static void test_timed_restart(void)
{
    fprintf(stderr, "testing mq_timedsend()/mq_timedreceive() restarted by a periodic signal ... ");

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

    mqd_t mq = create("/mq-restart", O_RDWR);
    timed_restarted(mq, 0, 100 * 1000000L);
    timed_restarted(mq, 0, 1000000L);
    for (int i = 0; i < MAX_MESSAGES; i++) {
        send_text(mq, "full", 0);
    }
    timed_restarted(mq, 1, 100 * 1000000L);
    timed_restarted(mq, 1, 1000000L);
    assert(timer_delete(restarter) == 0);
    assert(sigaction(SIGALRM, &previous, NULL) == 0);

    // The sends that timed out added no message, also once the queue had room again.
    for (int i = 0; i < MAX_MESSAGES; i++) {
        expect_text(mq, "full", 0);
    }
    assert_attributes(mq, 0, 0);
    destroy(mq, "/mq-restart");

    fprintf(stderr, "passed\n");
}

/* Tests that process exit closes the descriptors of the process and drops its waits. */
static void test_exit_cleanup(void)
{
    fprintf(stderr, "testing message queues at process exit ... ");

    // A message does not go to the receive of a killed process.
    mqd_t mq = create("/mq-exit", O_RDWR);
    pid_t pid = fork();
    assert(pid >= 0);
    if (pid == 0) {
        (void)mq_receive(mq, buffer, sizeof(buffer), NULL);
        _exit(1);
    }
    kill_child(pid);
    send_text(mq, "kept", 0);
    assert_attributes(mq, 0, 1);
    expect_text(mq, "kept", 0);

    // The message of the send of a killed process is discarded.
    for (int i = 0; i < MAX_MESSAGES; i++) {
        send_text(mq, "full", 0);
    }
    pid = fork();
    assert(pid >= 0);
    if (pid == 0) {
        (void)mq_send(mq, "dead", 4, 1);
        _exit(1);
    }
    kill_child(pid);
    expect_text(mq, "full", 0);
    assert_attributes(mq, 0, MAX_MESSAGES - 1);
    destroy(mq, "/mq-exit");

    // Each child creates four queues of 256 KiB, which take the space of all queues, unlinks them,
    // and exits with them open: unless exit destroys them, the second child finds no space left.
    for (int round = 0; round < 2; round++) {
        pid = fork();
        assert(pid >= 0);
        if (pid == 0) {
            struct mq_attr attr = {0, 4, 65536, 0};
            char name[32];
            for (int i = 0; i < 4; i++) {
                snprintf(name, sizeof(name), "/mq-fill-%d", i);
                if ((mq_open(name, O_CREAT | O_EXCL | O_RDWR, 0600, &attr) == (mqd_t)-1) ||
                    (mq_unlink(name) != 0)) {
                    _exit(1);
                }
            }
            errno = 0;
            int full = (mq_open("/mq-fill", O_CREAT | O_RDWR, 0600, NULL) == (mqd_t)-1);
            _exit((full && (errno == ENOSPC)) ? 0 : 2);
        }
        join_child(pid);
    }

    fprintf(stderr, "passed\n");
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

/**
 * @brief Tests POSIX message queues.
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
    test_priorities();
    test_nonblock();
    test_uninitialized();
    test_fork();
    test_eintr();
    test_timed();
    test_timed_restart();
    test_exit_cleanup();

    return (0);
}
