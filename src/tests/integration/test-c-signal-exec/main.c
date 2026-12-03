/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

/*
 * Regression test for execv() called from a signal handler that interrupted a blocking call.
 *
 * Background
 * ----------
 * Blocking calls are requests to system daemons: a pipe read() or write() parks in the filesystem
 * daemon until the pipe can serve it, and waitpid() parks in the process manager daemon until a
 * matching child terminates. A caught signal interrupts the wait for the response, and its handler
 * runs while the request is still parked. If the handler replaces the process image, the old image
 * never cancels that request, so the daemons must discard it when the process replaces its image:
 * a parked write must not commit its data afterwards, and neither a parked read nor a parked wait
 * may keep the replacement image from reading the pipe or from reaping its children.
 *
 * How it works (single ELF, four roles)
 * -------------------------------------
 * This program is bundled into the test ramfs a second time as `/bin/prog`. Booted without a role
 * marker in argv[1], it is the driver: it runs each scenario below in a forked scenario process.
 * The scenario process forks helper children, installs a SIGCHLD handler without SA_RESTART that
 * execv()s /bin/prog in the target role of the scenario, and blocks. One helper, the interrupter,
 * exits shortly after it is released, so that its SIGCHLD interrupts the blocked call. The other
 * helpers wait until the target releases them, so they only act once the image has been replaced.
 * The target receives the descriptors and the process identifiers that it needs through argv.
 *
 *   PARKED-READER  The scenario process blocks in read() on an empty pipe. The target releases a
 *                  writer, which writes one byte and exits. The read end inherited by the target
 *                  must return that byte and then end-of-file.
 *   PARKED-WRITER  The scenario process fills a pipe and blocks in write() of one more byte. The
 *                  target drains the pipe, which must not contain that byte, and then checks that
 *                  the inherited write end still works.
 *   PARKED-WAIT    The scenario process blocks in waitpid() for a held child, while the
 *                  interrupter exits. The target releases the held child, which exits after a
 *                  delay so that it likely finds the target blocked in waitpid(). The target must
 *                  reap both children with their exit statuses.
 *
 * Every target ends with a fork(), which the kernel refuses while a message is buffered in the
 * mailbox of the process, to check that no stale response is left behind. An alarm, which survives
 * execv(), bounds each scenario process with its default action, so that a lost wakeup fails the
 * test instead of hanging it.
 *
 * Pass/fail (standalone): the propagated exit code is authoritative. The driver returns 0 on
 * success and a distinct non-zero code that pinpoints the first failing check otherwise: 1-9 for
 * the driver itself, 10-49 for PARKED-READER, 50-89 for PARKED-WRITER, and 90-129 for
 * PARKED-WAIT. In each scenario range, the first 20 codes belong to the scenario process and the
 * last 20 to the target. The emit() markers are diagnostic only.
 */

#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

//==================================================================================================
// Constants
//==================================================================================================

/* Path at which the suite ELF is staged in the test ramfs. */
#define TARGET_PATH "/bin/prog"

/* argv[1] sentinels that select the target roles of this ELF. */
#define READER_MARKER "signal-exec-reader"
#define WRITER_MARKER "signal-exec-writer"
#define WAITER_MARKER "signal-exec-waiter"

/* Delay after which a released interrupter exits, in milliseconds. */
#define INTERRUPT_DELAY_MS 100
/* Delay after which the released held child of PARKED-WAIT exits, in milliseconds. */
#define HELD_EXIT_DELAY_MS 100
/* Time after which the alarm kills a stuck scenario process, in seconds. */
#define WATCHDOG_SECONDS 60

/* Byte that releases a helper. */
#define RELEASE_BYTE 0x6d
/* Byte written by the writer of PARKED-READER. */
#define DATA_BYTE 0x5a
/* Byte that fills the pipe of PARKED-WRITER. */
#define FILL_BYTE 0x31
/* Byte of the write that the scenario process of PARKED-WRITER leaves parked. */
#define PARKED_BYTE 0xa7
/* Byte written through the inherited write end by the target of PARKED-WRITER. */
#define PROBE_BYTE 0xb8
/* Size of the chunks used to fill and to drain pipes. */
#define CHUNK_SIZE 4096

/* Exit status of the interrupter of PARKED-WAIT. */
#define INTERRUPTER_STATUS 11
/* Exit status of the held child of PARKED-WAIT. */
#define HELD_STATUS 22
/* Exit status of a helper that failed. */
#define HELPER_FAILED 1

/* Capacity of the argument vector of a target role, including its terminating NULL. */
#define MAX_TARGET_ARGS 8
/* Capacity of the buffer that holds one integer argument of a target role. */
#define ARG_SIZE 16

/*
 * Exit status that Nanvix reports for a process killed by a signal, such as a scenario process
 * killed by its alarm.
 */
#define KILLED_STATUS EINTR

/* Returns a distinct non-zero code identifying the failing check. */
#define CHECK(step, cond)  \
    do {                   \
        if (!(cond)) {     \
            return (step); \
        }                  \
    } while (0)

//==================================================================================================
// Global Variables
//==================================================================================================

/* Argument vector of the target role, built before the SIGCHLD handler is installed. */
static char *target_argv[MAX_TARGET_ARGS];
/* Storage for the integer arguments in target_argv. */
static char target_args[MAX_TARGET_ARGS][ARG_SIZE];
/* Exit status of the scenario process if execv() fails in the SIGCHLD handler. */
static volatile sig_atomic_t exec_failed_status;

//==================================================================================================
// Standalone Functions
//==================================================================================================

/* Writes a NUL-terminated diagnostic string to standard output. */
static void emit(const char *s)
{
    (void)write(STDOUT_FILENO, s, strlen(s));
}

/* Sleeps for `milliseconds`. Returns 0 on success and -1 on failure. */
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

/* Writes the release byte to `fd`. Returns 0 on success and -1 on failure. */
static int release(int fd)
{
    const unsigned char value = RELEASE_BYTE;

    return ((write(fd, &value, sizeof(value)) == sizeof(value)) ? 0 : -1);
}

/* Blocks until the release byte arrives on `fd`. Returns 0 on success and -1 on failure. */
static int wait_release(int fd)
{
    unsigned char value = 0;
    ssize_t count;

    do {
        count = read(fd, &value, sizeof(value));
    } while (count < 0 && errno == EINTR);
    return ((count == sizeof(value) && value == RELEASE_BYTE) ? 0 : -1);
}

/*
 * Runs an interrupter, which has closed every descriptor of its scenario except those of `fuse`:
 * once released through `fuse`, it exits with `status` after a delay.
 */
static int interrupter_main(const int fuse[2], int status)
{
    (void)close(fuse[1]);
    if (wait_release(fuse[0]) != 0 || delay_ms(INTERRUPT_DELAY_MS) != 0) {
        return (HELPER_FAILED);
    }
    return (status);
}

/* Waits for `pid`. Returns 0 if it exited with `expected` and -1 otherwise. */
static int reap(pid_t pid, int expected)
{
    int status = 0;
    pid_t result;

    do {
        result = waitpid(pid, &status, 0);
    } while (result < 0 && errno == EINTR);
    return ((result == pid && WIFEXITED(status) && WEXITSTATUS(status) == expected) ? 0 : -1);
}

/*
 * Checks that the calling process can still fork(), which the kernel refuses while a message is
 * buffered in the mailbox of the process. Returns 0 on success and -1 on failure.
 */
static int check_fork(void)
{
    pid_t pid = fork();

    if (pid < 0) {
        return (-1);
    }
    if (pid == 0) {
        _exit(0);
    }
    return (reap(pid, 0));
}

/* Parses the decimal integer `arg` into `value`. Returns 0 on success and -1 on failure. */
static int parse_arg(const char *arg, long *value)
{
    char *end = NULL;

    errno = 0;
    *value = strtol(arg, &end, 10);
    return ((errno == 0 && end != arg && *end == '\0') ? 0 : -1);
}

/*
 * Sets the argument vector of the target role: argv[0], the role `marker`, and the `count` integer
 * `values`. Returns 0 on success and -1 on failure.
 */
static int set_target_argv(const char *marker, const long *values, int count)
{
    if (count < 0 || count + 3 > MAX_TARGET_ARGS) {
        return (-1);
    }

    target_argv[0] = (char *)"prog";
    target_argv[1] = (char *)marker;
    for (int i = 0; i < count; i++) {
        int length = snprintf(target_args[i], ARG_SIZE, "%ld", values[i]);
        if (length < 0 || length >= ARG_SIZE) {
            return (-1);
        }
        target_argv[i + 2] = target_args[i];
    }
    target_argv[count + 2] = NULL;
    return (0);
}

/*
 * Replaces the image of the scenario process with its target role. This runs while the blocking
 * call that the signal interrupted is still parked in a daemon, so the old image never cancels it.
 */
static void exec_target(int signum)
{
    (void)signum;
    (void)execv(TARGET_PATH, target_argv);
    _exit(exec_failed_status);
}

/*
 * Installs exec_target() as the SIGCHLD handler, without SA_RESTART, so that the exit of a child
 * interrupts the blocking call of the scenario process. If execv() fails, the scenario process
 * exits with `failure`. Returns 0 on success and -1 on failure.
 */
static int install_exec_handler(int failure)
{
    struct sigaction act;

    memset(&act, 0, sizeof(act));
    act.sa_handler = exec_target;
    if (sigemptyset(&act.sa_mask) != 0) {
        return (-1);
    }
    exec_failed_status = failure;
    return (sigaction(SIGCHLD, &act, NULL));
}

/*
 * Fills the pipe whose write end is `fd` without blocking, and stores the number of bytes written
 * in `filled`. Returns 0 on success and -1 on failure.
 */
static int fill_pipe(int fd, size_t *filled)
{
    unsigned char buffer[CHUNK_SIZE];
    size_t chunk_size = sizeof(buffer);
    int flags = fcntl(fd, F_GETFL);

    if (flags < 0 || fcntl(fd, F_SETFL, flags | O_NONBLOCK) != 0) {
        return (-1);
    }

    memset(buffer, FILL_BYTE, sizeof(buffer));
    *filled = 0;
    for (;;) {
        ssize_t count = write(fd, buffer, chunk_size);
        if (count > 0) {
            *filled += (size_t)count;
            continue;
        }
        if (count < 0 && errno == EAGAIN && chunk_size > 1) {
            /* Top up the remaining room byte by byte. */
            chunk_size = 1;
            continue;
        }
        if (count < 0 && errno == EAGAIN) {
            break;
        }
        (void)fcntl(fd, F_SETFL, flags);
        return (-1);
    }

    return (fcntl(fd, F_SETFL, flags));
}

//==================================================================================================
// PARKED-READER
//==================================================================================================

/*
 * Scenario process of PARKED-READER: blocks in read() on an empty pipe until the SIGCHLD of the
 * interrupter replaces its image with verify_reader(). Returns only on failure.
 */
static int park_reader(void)
{
    int data[2];
    int gate[2];
    int fuse[2];

    CHECK(10, pipe(data) == 0);
    CHECK(11, pipe(gate) == 0);
    CHECK(12, pipe(fuse) == 0);

    /* The writer writes one byte, but only once the target releases it. */
    pid_t writer = fork();
    CHECK(13, writer >= 0);
    if (writer == 0) {
        const unsigned char value = DATA_BYTE;
        (void)close(data[0]);
        (void)close(gate[1]);
        (void)close(fuse[0]);
        (void)close(fuse[1]);
        if (wait_release(gate[0]) != 0 || write(data[1], &value, sizeof(value)) != sizeof(value)) {
            _exit(HELPER_FAILED);
        }
        _exit(0);
    }

    pid_t interrupter = fork();
    CHECK(14, interrupter >= 0);
    if (interrupter == 0) {
        (void)close(data[0]);
        (void)close(data[1]);
        (void)close(gate[0]);
        (void)close(gate[1]);
        _exit(interrupter_main(fuse, 0));
    }

    /* Leave the writer with the only write end, so that its exit ends the stream. */
    CHECK(15, close(data[1]) == 0);
    CHECK(16, close(gate[0]) == 0);
    CHECK(17, close(fuse[0]) == 0);

    const long args[] = {data[0], gate[1], writer, interrupter};
    CHECK(18, set_target_argv(READER_MARKER, args, 4) == 0);
    CHECK(19, install_exec_handler(20) == 0);
    emit("PARKED-READER-START\n");
    CHECK(21, release(fuse[1]) == 0);

    /* Park a reader in the filesystem daemon. Returns only if the image was not replaced. */
    unsigned char value = 0;
    (void)read(data[0], &value, sizeof(value));
    return (22);
}

/*
 * Target of PARKED-READER: releases the writer and checks that the inherited read end receives its
 * byte and then end-of-file.
 */
static int verify_reader(int argc, char *argv[])
{
    long data = -1;
    long gate = -1;
    long writer = -1;
    long interrupter = -1;
    unsigned char value = 0;

    CHECK(30, argc == 6);
    CHECK(31,
          parse_arg(argv[2], &data) == 0 && parse_arg(argv[3], &gate) == 0 &&
              parse_arg(argv[4], &writer) == 0 && parse_arg(argv[5], &interrupter) == 0);
    emit("PARKED-READER-TARGET\n");

    CHECK(32, release((int)gate) == 0);
    CHECK(33, close((int)gate) == 0);
    CHECK(34, read((int)data, &value, sizeof(value)) == sizeof(value));
    CHECK(35, value == DATA_BYTE);
    CHECK(36, read((int)data, &value, sizeof(value)) == 0);
    CHECK(37, close((int)data) == 0);
    CHECK(38, reap((pid_t)writer, 0) == 0);
    CHECK(39, reap((pid_t)interrupter, 0) == 0);
    CHECK(40, check_fork() == 0);
    emit("PARKED-READER-OK\n");
    return (0);
}

//==================================================================================================
// PARKED-WRITER
//==================================================================================================

/*
 * Scenario process of PARKED-WRITER: blocks in write() on a full pipe until the SIGCHLD of the
 * interrupter replaces its image with verify_writer(). Returns only on failure.
 */
static int park_writer(void)
{
    int data[2];
    int fuse[2];
    size_t filled = 0;

    CHECK(50, pipe(data) == 0);
    CHECK(51, fill_pipe(data[1], &filled) == 0);
    CHECK(52, filled > 0);
    CHECK(53, pipe(fuse) == 0);

    pid_t interrupter = fork();
    CHECK(54, interrupter >= 0);
    if (interrupter == 0) {
        (void)close(data[0]);
        (void)close(data[1]);
        _exit(interrupter_main(fuse, 0));
    }
    CHECK(55, close(fuse[0]) == 0);

    const long args[] = {data[0], data[1], (long)filled, interrupter};
    CHECK(56, set_target_argv(WRITER_MARKER, args, 4) == 0);
    CHECK(57, install_exec_handler(58) == 0);
    emit("PARKED-WRITER-START\n");
    CHECK(59, release(fuse[1]) == 0);

    /*
     * Park a writer in the filesystem daemon, which holds its byte until the pipe has room. Returns
     * only if the image was not replaced.
     */
    const unsigned char value = PARKED_BYTE;
    (void)write(data[1], &value, sizeof(value));
    return (60);
}

/*
 * Target of PARKED-WRITER: drains the pipe, which must hold only the bytes that filled it, and
 * checks that the inherited write end still works.
 */
static int verify_writer(int argc, char *argv[])
{
    long data_read = -1;
    long data_write = -1;
    long filled = -1;
    long interrupter = -1;
    unsigned char buffer[CHUNK_SIZE];
    size_t drained = 0;
    ssize_t count;

    CHECK(70, argc == 6);
    CHECK(71,
          parse_arg(argv[2], &data_read) == 0 && parse_arg(argv[3], &data_write) == 0 &&
              parse_arg(argv[4], &filled) == 0 && parse_arg(argv[5], &interrupter) == 0);
    emit("PARKED-WRITER-TARGET\n");

    /* Drain without blocking. Each read frees room, which a surviving parked write would take. */
    int flags = fcntl((int)data_read, F_GETFL);
    CHECK(72, flags >= 0);
    CHECK(73, fcntl((int)data_read, F_SETFL, flags | O_NONBLOCK) == 0);
    while ((count = read((int)data_read, buffer, sizeof(buffer))) > 0) {
        for (ssize_t i = 0; i < count; i++) {
            CHECK(74, buffer[i] != PARKED_BYTE);
            CHECK(75, buffer[i] == FILL_BYTE);
        }
        drained += (size_t)count;
    }
    CHECK(76, count < 0 && errno == EAGAIN);
    CHECK(77, drained == (size_t)filled);

    /* The write end survives the image replacement. */
    const unsigned char probe = PROBE_BYTE;
    unsigned char value = 0;
    CHECK(78, write((int)data_write, &probe, sizeof(probe)) == sizeof(probe));
    CHECK(79, read((int)data_read, &value, sizeof(value)) == sizeof(value));
    CHECK(80, value == PROBE_BYTE);
    CHECK(81, read((int)data_read, &value, sizeof(value)) < 0 && errno == EAGAIN);
    CHECK(82, close((int)data_read) == 0);
    CHECK(83, close((int)data_write) == 0);
    CHECK(84, reap((pid_t)interrupter, 0) == 0);
    CHECK(85, check_fork() == 0);
    emit("PARKED-WRITER-OK\n");
    return (0);
}

//==================================================================================================
// PARKED-WAIT
//==================================================================================================

/*
 * Scenario process of PARKED-WAIT: blocks in waitpid() for the held child until the SIGCHLD of the
 * interrupter replaces its image with verify_waiter(). Returns only on failure.
 */
static int park_waiter(void)
{
    int hold[2];
    int fuse[2];

    CHECK(90, pipe(hold) == 0);
    CHECK(91, pipe(fuse) == 0);

    /* The held child exits, but only once the target releases it. */
    pid_t held = fork();
    CHECK(92, held >= 0);
    if (held == 0) {
        (void)close(hold[1]);
        (void)close(fuse[0]);
        (void)close(fuse[1]);
        if (wait_release(hold[0]) != 0 || delay_ms(HELD_EXIT_DELAY_MS) != 0) {
            _exit(HELPER_FAILED);
        }
        _exit(HELD_STATUS);
    }

    pid_t interrupter = fork();
    CHECK(93, interrupter >= 0);
    if (interrupter == 0) {
        (void)close(hold[0]);
        (void)close(hold[1]);
        _exit(interrupter_main(fuse, INTERRUPTER_STATUS));
    }
    CHECK(94, close(hold[0]) == 0);
    CHECK(95, close(fuse[0]) == 0);

    const long args[] = {held, interrupter, hold[1]};
    CHECK(96, set_target_argv(WAITER_MARKER, args, 3) == 0);
    CHECK(97, install_exec_handler(98) == 0);
    emit("PARKED-WAIT-START\n");
    CHECK(99, release(fuse[1]) == 0);

    /*
     * Park a wait request in the process manager daemon. The interrupter does not match it, so the
     * interrupter remains a zombie. Returns only if the image was not replaced.
     */
    int status = 0;
    (void)waitpid(held, &status, 0);
    return (100);
}

/*
 * Target of PARKED-WAIT: releases the held child and reaps it, then reaps the interrupter, checking
 * the exit status of both.
 */
static int verify_waiter(int argc, char *argv[])
{
    long held = -1;
    long interrupter = -1;
    long hold = -1;

    CHECK(110, argc == 5);
    CHECK(111,
          parse_arg(argv[2], &held) == 0 && parse_arg(argv[3], &interrupter) == 0 &&
              parse_arg(argv[4], &hold) == 0);
    emit("PARKED-WAIT-TARGET\n");

    CHECK(112, release((int)hold) == 0);
    CHECK(113, reap((pid_t)held, HELD_STATUS) == 0);
    CHECK(114, reap((pid_t)interrupter, INTERRUPTER_STATUS) == 0);
    CHECK(115, close((int)hold) == 0);
    CHECK(116, check_fork() == 0);
    emit("PARKED-WAIT-OK\n");
    return (0);
}

//==================================================================================================
// Driver
//==================================================================================================

/*
 * Runs `scenario` in a scenario process bounded by the alarm, and waits for it. Returns 0 if the
 * scenario process exited with 0, its exit status if it failed, or `killed` if a signal killed it.
 */
static int run_scenario(int (*scenario)(void), int killed)
{
    int status = 0;
    pid_t result;
    pid_t pid = fork();

    if (pid < 0) {
        return (1);
    }
    if (pid == 0) {
        (void)alarm(WATCHDOG_SECONDS);
        _exit(scenario());
    }

    do {
        result = waitpid(pid, &status, 0);
    } while (result < 0 && errno == EINTR);
    if (result != pid) {
        return (2);
    }
    if (!WIFEXITED(status) || WEXITSTATUS(status) == KILLED_STATUS) {
        return (killed);
    }
    return (WEXITSTATUS(status));
}

int main(int argc, char *argv[])
{
    int result;

    /* Target roles: this image was installed by the SIGCHLD handler of a scenario process. */
    if (argc >= 2 && strcmp(argv[1], READER_MARKER) == 0) {
        return (verify_reader(argc, argv));
    }
    if (argc >= 2 && strcmp(argv[1], WRITER_MARKER) == 0) {
        return (verify_writer(argc, argv));
    }
    if (argc >= 2 && strcmp(argv[1], WAITER_MARKER) == 0) {
        return (verify_waiter(argc, argv));
    }

    emit("SIGNAL-EXEC-START\n");
    result = run_scenario(park_reader, 5);
    if (result == 0) {
        result = run_scenario(park_writer, 6);
    }
    if (result == 0) {
        result = run_scenario(park_waiter, 7);
    }
    if (result != 0) {
        emit("SIGNAL-EXEC-FAILED\n");
        return (result);
    }

    emit("ok\n");
    return (0);
}
