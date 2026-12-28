/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

//==================================================================================================
// Imports
//==================================================================================================

#include <assert.h>
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <pty.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/resource.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <termios.h>
#include <unistd.h>

//==================================================================================================
// Constants
//==================================================================================================

/** @brief Size of the buffers that hold the name of a slave. */
#define NAME_SIZE 32

/** @brief Prefix of the name of a slave. */
#define PTS_PREFIX "/dev/pts/"

/** @brief Size of the buffers of the reads. */
#define BUFFER_SIZE 64

/** @brief Seconds before a blocked read is interrupted. */
#define ALARM_SECONDS 1

/** @brief Microseconds that a child waits for its parent to block before it writes. */
#define WRITER_DELAY_USECONDS 100000

//==================================================================================================
// Private Variables
//==================================================================================================

/** @brief Number of signals caught by count_signal(). */
static volatile sig_atomic_t signals_caught;

/** @brief Output of a slave that fills its queue. */
static char block[4096];

//==================================================================================================
// Private Functions
//==================================================================================================

// Counts a caught signal.
static void count_signal(int signum)
{
    (void)signum;
    signals_caught++;
}

// Catches `signum` with count_signal(), without SA_RESTART, saving the previous action.
static void catch_signal(int signum, struct sigaction *previous)
{
    struct sigaction action;
    memset(&action, 0, sizeof(action));
    action.sa_handler = count_signal;
    assert(sigemptyset(&action.sa_mask) == 0);
    assert(sigaction(signum, &action, previous) == 0);
    signals_caught = 0;
}

// Opens a pair with openpty(), whose descriptors must be distinct.
static void open_pair(int *master, int *slave, char *name)
{
    assert(openpty(master, slave, name, NULL, NULL) == 0);
    assert(*master >= 0);
    assert(*slave >= 0);
    assert(*master != *slave);
}

// Closes both ends of a pair.
static void close_pair(int master, int slave)
{
    assert(close(slave) == 0);
    assert(close(master) == 0);
}

// Writes a string to a descriptor.
static void write_all(int fd, const char *data)
{
    size_t len = strlen(data);
    assert(write(fd, data, len) == (ssize_t)len);
}

// Reads from a descriptor, which must return `expected`.
static void expect_read(int fd, const char *expected)
{
    char buf[BUFFER_SIZE];
    size_t len = strlen(expected);
    ssize_t count = read(fd, buf, sizeof(buf));
    assert(count == (ssize_t)len);
    assert(memcmp(buf, expected, len) == 0);
}

// Returns the requested events of a descriptor that are ready, and its error events.
static short ready(int fd, short events)
{
    struct pollfd pfd;
    pfd.fd = fd;
    pfd.events = events;
    pfd.revents = 0;
    assert(poll(&pfd, 1, 0) >= 0);
    return (pfd.revents);
}

// Returns whether /dev/pts lists the slave whose name is `name`.
static int listed(const char *name)
{
    int found = 0;
    DIR *dir = opendir("/dev/pts");
    assert(dir != NULL);
    for (struct dirent *entry = readdir(dir); entry != NULL; entry = readdir(dir)) {
        if (strcmp(entry->d_name, name + strlen(PTS_PREFIX)) == 0) {
            found = 1;
        }
    }
    assert(closedir(dir) == 0);
    return (found);
}

// Tests that the pairs are independent of /dev/tty, /dev/console, and one another, and that a pair
// is reclaimed once its ends are closed: its slave is gone, and its index is reused.
static void test_independence_and_reclaim(void)
{
    fprintf(stderr, "testing independence and reclaim ... ");

    int master, slave, other_master, other_slave;
    char name[NAME_SIZE];
    char other_name[NAME_SIZE];
    open_pair(&master, &slave, name);
    open_pair(&other_master, &other_slave, other_name);
    assert(strcmp(name, other_name) != 0);
    int tty = open("/dev/tty", O_RDWR);
    assert(tty >= 0);
    int console = open("/dev/console", O_WRONLY);
    assert(console >= 0);

    close_pair(master, slave);
    write_all(other_master, "still\n");
    expect_read(other_slave, "still\n");
    expect_read(other_master, "still\r\n");
    struct termios tio;
    assert(isatty(tty) == 1);
    assert(tcgetattr(tty, &tio) == 0);
    assert(isatty(console) == 1);
    assert(tcgetattr(console, &tio) == 0);
    assert(close(console) == 0);
    assert(close(tty) == 0);

    struct stat st;
    errno = 0;
    assert(stat(name, &st) == -1);
    assert(errno == ENOENT);
    assert(!listed(name));
    assert(listed(other_name));

    // The index of the reclaimed pair is the lowest free one again.
    char again[NAME_SIZE];
    open_pair(&master, &slave, again);
    assert(strcmp(again, name) == 0);
    close_pair(master, slave);
    close_pair(other_master, other_slave);

    fprintf(stderr, "passed\n");
}

// Tests openpty(): it returns distinct descriptors of a master and of its slave, both terminals,
// which ptsname(), ttyname(), stat(), and /dev/pts name, it gives the slave the terminal attributes
// and the window size that it is passed, and it opens no descriptor when it fails.
static void test_openpty(void)
{
    fprintf(stderr, "testing openpty() ... ");

    int master, slave;
    char name[NAME_SIZE];
    struct termios raw;
    open_pair(&master, &slave, name);
    assert(tcgetattr(slave, &raw) == 0);
    assert(strncmp(name, PTS_PREFIX, strlen(PTS_PREFIX)) == 0);
    assert(isatty(master) == 1);
    assert(isatty(slave) == 1);
    assert(strcmp(ptsname(master), name) == 0);
    assert(strcmp(ttyname(slave), name) == 0);
    assert(strcmp(ttyname(master), "/dev/ptmx") == 0);

    char buf[NAME_SIZE];
    assert(ttyname_r(slave, buf, sizeof(buf)) == 0);
    assert(strcmp(buf, name) == 0);
    assert(ttyname_r(slave, buf, strlen(name)) == ERANGE);

    struct stat by_path;
    struct stat by_fd;
    assert(stat(name, &by_path) == 0);
    assert(S_ISCHR(by_path.st_mode));
    assert(fstat(slave, &by_fd) == 0);
    assert(S_ISCHR(by_fd.st_mode));
    assert(by_fd.st_rdev == by_path.st_rdev);
    assert(by_fd.st_ino == by_path.st_ino);
    assert(stat("/dev/ptmx", &by_path) == 0);
    assert(S_ISCHR(by_path.st_mode));
    assert(listed(name));

    close_pair(master, slave);

    raw.c_lflag &= ~(tcflag_t)(ICANON | ECHO);
    struct winsize ws;
    memset(&ws, 0, sizeof(ws));
    ws.ws_row = 24;
    ws.ws_col = 100;
    assert(openpty(&master, &slave, NULL, &raw, &ws) == 0);
    struct termios tio;
    assert(tcgetattr(slave, &tio) == 0);
    assert((tio.c_lflag & (ICANON | ECHO)) == 0);
    memset(&ws, 0, sizeof(ws));
    assert(ioctl(slave, TIOCGWINSZ, &ws) == 0);
    assert(ws.ws_row == 24 && ws.ws_col == 100);
    // In raw mode without echo, input is readable at once and nothing is echoed.
    write_all(master, "x");
    expect_read(slave, "x");
    assert(ready(master, POLLIN) == 0);
    close_pair(master, slave);

    // With one free descriptor, the slave cannot be opened: openpty() closes the master that it
    // opened, keeps errno, and leaves the output descriptors alone.
    struct rlimit initial;
    assert(getrlimit(RLIMIT_NOFILE, &initial) == 0);
    const int free_fd = dup(STDIN_FILENO);
    assert(free_fd >= 0);
    assert(close(free_fd) == 0);
    const struct rlimit one = {(rlim_t)free_fd + 1, initial.rlim_max};
    assert(setrlimit(RLIMIT_NOFILE, &one) == 0);
    master = slave = -1;
    errno = 0;
    assert(openpty(&master, &slave, NULL, NULL, NULL) == -1);
    assert(errno == EMFILE);
    assert(master == -1 && slave == -1);
    assert(dup(STDIN_FILENO) == free_fd);
    assert(close(free_fd) == 0);
    assert(setrlimit(RLIMIT_NOFILE, &initial) == 0);

    fprintf(stderr, "passed\n");
}

// Tests the sequence that openpty() wraps: posix_openpt() allocates a master whose slave is locked
// until unlockpt(), the requests behind them (TIOCGPTN names the slave, and TIOCSPTLCK locks it
// again), and that the functions that take a master reject other descriptors.
static void test_unix98_sequence(void)
{
    fprintf(stderr, "testing posix_openpt()/grantpt()/unlockpt()/ptsname() ... ");

    int master = posix_openpt(O_RDWR | O_NOCTTY);
    assert(master >= 0);
    char name[NAME_SIZE];
    assert(ptsname_r(master, name, sizeof(name)) == 0);
    unsigned int index;
    char expected[NAME_SIZE];
    assert(ioctl(master, TIOCGPTN, &index) == 0);
    assert(snprintf(expected, sizeof(expected), PTS_PREFIX "%u", index) > 0);
    assert(strcmp(name, expected) == 0);
    errno = 0;
    assert(open(name, O_RDWR | O_NOCTTY) == -1);
    assert(errno == EIO);
    assert(grantpt(master) == 0);
    assert(unlockpt(master) == 0);
    int lock = 1;
    assert(ioctl(master, TIOCSPTLCK, &lock) == 0);
    errno = 0;
    assert(open(name, O_RDWR | O_NOCTTY) == -1);
    assert(errno == EIO);
    lock = 0;
    assert(ioctl(master, TIOCSPTLCK, &lock) == 0);
    int slave = open(name, O_RDWR | O_NOCTTY);
    assert(slave >= 0);

    errno = 0;
    assert(grantpt(slave) == -1);
    assert(errno == EINVAL);
    errno = 0;
    assert(unlockpt(slave) == -1);
    assert(errno == EINVAL);
    errno = 0;
    assert(ptsname(slave) == NULL);
    assert(errno == ENOTTY);
    assert(ptsname_r(STDIN_FILENO, name, sizeof(name)) == ENOTTY);
    assert(ptsname_r(-1, name, sizeof(name)) == EBADF);
    assert(ptsname_r(master, name, 4) == ERANGE);
    errno = 0;
    assert(grantpt(-1) == -1);
    assert(errno == EBADF);

    close_pair(master, slave);

    fprintf(stderr, "passed\n");
}

// Tests that data flows both ways: the input written to the master is echoed to it and read from
// the slave a line at a time, and the output written to the slave is read from the master.
static void test_bidirectional_io(void)
{
    fprintf(stderr, "testing bidirectional I/O ... ");

    int master, slave;
    open_pair(&master, &slave, NULL);

    write_all(master, "hello\n");
    expect_read(slave, "hello\n");
    expect_read(master, "hello\r\n");
    write_all(slave, "world\n");
    expect_read(master, "world\r\n");

    write_all(master, "one\ntwo\n");
    expect_read(slave, "one\n");
    expect_read(slave, "two\n");
    expect_read(master, "one\r\ntwo\r\n");

    // VEOF on an empty line reads as one end-of-file.
    char buf[BUFFER_SIZE];
    write_all(master, "\004");
    assert(read(slave, buf, sizeof(buf)) == 0);
    write_all(master, "next\n");
    expect_read(slave, "next\n");
    expect_read(master, "next\r\n");

    close_pair(master, slave);

    fprintf(stderr, "passed\n");
}

// Tests the terminal attributes of a slave: they cook its input, a master reaches them, and they
// are the pair's own.
static void test_termios(void)
{
    fprintf(stderr, "testing terminal attributes ... ");

    int master, slave, other_master, other_slave;
    open_pair(&master, &slave, NULL);
    open_pair(&other_master, &other_slave, NULL);
    struct termios console;
    struct termios tio;
    assert(tcgetattr(STDIN_FILENO, &console) == 0);
    assert(tcgetattr(slave, &tio) == 0);
    assert((tio.c_lflag & (ICANON | ECHO)) == (ICANON | ECHO));

    // An incomplete line is not readable, until leaving canonical mode completes it.
    write_all(master, "abc");
    assert(ready(slave, POLLIN) == 0);
    struct termios raw = tio;
    raw.c_lflag &= ~(tcflag_t)(ICANON | ECHO);
    assert(tcsetattr(slave, TCSANOW, &raw) == 0);
    expect_read(slave, "abc");
    expect_read(master, "abc");

    // In raw mode without echo, input is readable at once and nothing is echoed.
    write_all(master, "x");
    expect_read(slave, "x");
    assert(ready(master, POLLIN) == 0);

    struct termios via_master;
    struct termios other;
    struct termios console_after;
    assert(tcgetattr(master, &via_master) == 0);
    assert((via_master.c_lflag & ICANON) == 0);
    assert(tcgetattr(other_slave, &other) == 0);
    assert((other.c_lflag & ICANON) != 0);
    assert(tcgetattr(STDIN_FILENO, &console_after) == 0);
    assert(memcmp(&console, &console_after, sizeof(console)) == 0);

    close_pair(master, slave);
    close_pair(other_master, other_slave);

    fprintf(stderr, "passed\n");
}

// Tests the window size of a slave: it starts empty, the master sets it with the request number as
// either a signed or an unsigned value, and it is the pair's own.
static void test_window_size(void)
{
    fprintf(stderr, "testing window size ... ");

    int master, slave, other_master, other_slave;
    open_pair(&master, &slave, NULL);
    open_pair(&other_master, &other_slave, NULL);
    struct winsize console;
    struct winsize ws;
    assert(ioctl(STDIN_FILENO, TIOCGWINSZ, &console) == 0);
    assert(ioctl(slave, TIOCGWINSZ, &ws) == 0);
    assert(ws.ws_row == 0 && ws.ws_col == 0);

    struct winsize set;
    memset(&set, 0, sizeof(set));
    set.ws_row = 25;
    set.ws_col = 80;
    assert(ioctl(master, TIOCSWINSZ, &set) == 0);
    assert(ioctl(master, (unsigned long)(unsigned int)TIOCSWINSZ, &set) == 0);
    assert(ioctl(slave, TIOCGWINSZ, &ws) == 0);
    assert(ws.ws_row == 25 && ws.ws_col == 80);
    assert(ioctl(other_slave, TIOCGWINSZ, &ws) == 0);
    assert(ws.ws_row == 0 && ws.ws_col == 0);
    assert(ioctl(STDIN_FILENO, TIOCGWINSZ, &ws) == 0);
    assert(ws.ws_row == console.ws_row && ws.ws_col == console.ws_col);

    close_pair(master, slave);
    close_pair(other_master, other_slave);

    fprintf(stderr, "passed\n");
}

// Tests polling and non-blocking I/O, including writes that fill the bounded output of a slave.
static void test_polling(void)
{
    fprintf(stderr, "testing polling ... ");

    int master, slave;
    open_pair(&master, &slave, NULL);
    assert(ready(master, POLLIN | POLLOUT) == POLLOUT);
    assert(ready(slave, POLLIN | POLLOUT) == POLLOUT);

    char buf[BUFFER_SIZE];
    int flags = fcntl(master, F_GETFL);
    assert(flags >= 0);
    assert(fcntl(master, F_SETFL, flags | O_NONBLOCK) == 0);
    errno = 0;
    assert(read(master, buf, sizeof(buf)) == -1);
    assert(errno == EAGAIN);

    write_all(slave, "ping\n");
    assert(ready(master, POLLIN) == POLLIN);
    expect_read(master, "ping\r\n");
    write_all(master, "pong\n");
    assert(ready(slave, POLLIN) == POLLIN);
    expect_read(slave, "pong\n");
    expect_read(master, "pong\r\n");

    flags = fcntl(slave, F_GETFL);
    assert(flags >= 0);
    assert(fcntl(slave, F_SETFL, flags | O_NONBLOCK) == 0);
    memset(block, 'x', sizeof(block));
    size_t written = 0;
    for (;;) {
        ssize_t count = write(slave, block, sizeof(block));
        if (count < 0) {
            assert(errno == EAGAIN);
            break;
        }
        assert(count > 0);
        written += (size_t)count;
    }
    assert(written > 0);
    assert(ready(slave, POLLOUT) == 0);
    size_t drained = 0;
    while (drained < written) {
        ssize_t count = read(master, block, sizeof(block));
        assert(count > 0);
        drained += (size_t)count;
    }
    assert(drained == written);
    assert(ready(slave, POLLOUT) == POLLOUT);

    close_pair(master, slave);

    fprintf(stderr, "passed\n");
}

// Tests that a write of another process wakes a blocked read of a slave, and that a signal
// interrupts one, leaving the pair usable.
static void test_blocking_reads(void)
{
    fprintf(stderr, "testing blocking reads ... ");

    int master, slave;
    open_pair(&master, &slave, NULL);
    pid_t pid = fork();
    assert(pid >= 0);
    if (pid == 0) {
        assert(close(slave) == 0);
        assert(usleep(WRITER_DELAY_USECONDS) == 0);
        write_all(master, "late\n");
        assert(close(master) == 0);
        _exit(EXIT_SUCCESS);
    }
    expect_read(slave, "late\n");
    int status;
    assert(waitpid(pid, &status, 0) == pid);
    assert(WIFEXITED(status) && WEXITSTATUS(status) == EXIT_SUCCESS);
    expect_read(master, "late\r\n");

    struct sigaction previous;
    char buf[BUFFER_SIZE];
    catch_signal(SIGALRM, &previous);
    alarm(ALARM_SECONDS);
    errno = 0;
    assert(read(slave, buf, sizeof(buf)) == -1);
    assert(errno == EINTR);
    assert(signals_caught == 1);
    assert(sigaction(SIGALRM, &previous, NULL) == 0);
    write_all(master, "again\n");
    expect_read(slave, "again\n");
    expect_read(master, "again\r\n");

    close_pair(master, slave);

    fprintf(stderr, "passed\n");
}

// Tests the writes that wait for room: reading an end-of-file that VEOF queued makes room in the
// input of a slave for one, and one to a slave that wrote part of its bytes reports them once the
// master closes.
static void test_blocking_writes(void)
{
    fprintf(stderr, "testing blocking writes ... ");

    int master, slave;
    open_pair(&master, &slave, NULL);
    // Each VEOF on an empty line queues an end-of-file, which takes a unit of the input.
    memset(block, '\004', sizeof(block));
    assert(write(master, block, sizeof(block)) == (ssize_t)sizeof(block));
    pid_t pid = fork();
    assert(pid >= 0);
    if (pid == 0) {
        assert(close(slave) == 0);
        write_all(master, "late\n");
        assert(close(master) == 0);
        _exit(EXIT_SUCCESS);
    }
    // The child waits for room for its line. If it writes only once the reads below began, its write
    // finds room at once, and the test still passes.
    assert(usleep(WRITER_DELAY_USECONDS) == 0);
    char buf[BUFFER_SIZE];
    for (size_t i = 0; i < sizeof(block); i++) {
        assert(read(slave, buf, sizeof(buf)) == 0);
    }
    expect_read(slave, "late\n");
    int status;
    assert(waitpid(pid, &status, 0) == pid);
    assert(WIFEXITED(status) && WEXITSTATUS(status) == EXIT_SUCCESS);
    expect_read(master, "late\r\n");

    // Without OPOST, each byte that the slave writes takes one byte of its output.
    struct termios raw;
    assert(tcgetattr(slave, &raw) == 0);
    raw.c_oflag &= ~(tcflag_t)OPOST;
    assert(tcsetattr(slave, TCSANOW, &raw) == 0);
    const char *head = "0123456789abcdef";
    write_all(slave, head);
    memset(block, 'x', sizeof(block));
    pid = fork();
    assert(pid >= 0);
    if (pid == 0) {
        assert(close(master) == 0);
        ssize_t count = write(slave, block, sizeof(block));
        _exit(count == (ssize_t)(sizeof(block) - strlen(head)) ? EXIT_SUCCESS : EXIT_FAILURE);
    }
    // The output is full once the writer of the child took what fits and waits with the rest.
    while (ready(slave, POLLOUT) != 0) {
        assert(usleep(WRITER_DELAY_USECONDS) == 0);
    }
    assert(close(master) == 0);
    assert(waitpid(pid, &status, 0) == pid);
    assert(WIFEXITED(status) && WEXITSTATUS(status) == EXIT_SUCCESS);
    assert(close(slave) == 0);

    fprintf(stderr, "passed\n");
}

// Tests the hang-ups: closing the slave fails the reads of the master once its output is drained,
// until the slave is open again, but not its writes, whose input waits for the next slave, and
// closing the master hangs the slave up without SIGHUP.
static void test_hangup(void)
{
    fprintf(stderr, "testing hang-ups ... ");

    int master, slave;
    char name[NAME_SIZE];
    char buf[BUFFER_SIZE];
    open_pair(&master, &slave, name);
    write_all(slave, "bye\n");
    assert(close(slave) == 0);
    assert(ready(master, POLLIN | POLLOUT) == (POLLIN | POLLOUT | POLLHUP));
    expect_read(master, "bye\r\n");
    errno = 0;
    assert(read(master, buf, sizeof(buf)) == -1);
    assert(errno == EIO);
    write_all(master, "kept\n");
    expect_read(master, "kept\r\n");
    slave = open(name, O_RDWR | O_NOCTTY);
    assert(slave >= 0);
    assert(ready(master, POLLIN) == 0);
    expect_read(slave, "kept\n");

    struct sigaction previous;
    catch_signal(SIGHUP, &previous);
    write_all(master, "left\n");
    assert(close(master) == 0);
    assert(ready(slave, POLLIN | POLLOUT) == (POLLIN | POLLHUP));
    expect_read(slave, "left\n");
    assert(read(slave, buf, sizeof(buf)) == 0);
    errno = 0;
    assert(write(slave, "x", 1) == -1);
    assert(errno == EIO);
    struct stat st;
    errno = 0;
    assert(stat(name, &st) == -1);
    assert(errno == ENOENT);
    assert(signals_caught == 0);
    assert(sigaction(SIGHUP, &previous, NULL) == 0);
    assert(close(slave) == 0);

    fprintf(stderr, "passed\n");
}

// Tests that a slave is never a controlling terminal: TIOCSCTTY and the foreground process group
// requests fail, and the signal characters flush the input, and its echo, without signaling.
static void test_not_controlling_terminal(void)
{
    fprintf(stderr, "testing data-only terminals ... ");

    int master, slave;
    open_pair(&master, &slave, NULL);
    errno = 0;
    assert(ioctl(slave, TIOCSCTTY, 0) == -1);
    assert(errno == EPERM);
    errno = 0;
    assert(tcgetpgrp(slave) == -1);
    assert(errno == ENOTTY);

    struct sigaction previous;
    catch_signal(SIGINT, &previous);
    write_all(master, "lost\003kept\n");
    expect_read(slave, "kept\n");
    expect_read(master, "^Ckept\r\n");
    assert(signals_caught == 0);
    assert(sigaction(SIGINT, &previous, NULL) == 0);

    close_pair(master, slave);

    fprintf(stderr, "passed\n");
}

//==================================================================================================
// Public Functions
//==================================================================================================

/**
 * @brief Tests the pseudo-terminals: openpty() and the functions that it wraps, data in both
 * directions, terminal attributes, window size, polling, blocking reads, hang-ups, the limits of a
 * data-only terminal, and the reclaim of the pairs.
 *
 * @param argc Number of command-line arguments (unused).
 * @param argv List of command-line arguments (unused).
 *
 * @returns Always returns zero. If a test fails, the program aborts.
 */
int main(int argc, const char *argv[])
{
    (void)argc;
    (void)argv;

    test_independence_and_reclaim();
    test_openpty();
    test_unix98_sequence();
    test_bidirectional_io();
    test_termios();
    test_window_size();
    test_polling();
    test_blocking_reads();
    test_blocking_writes();
    test_hangup();
    test_not_controlling_terminal();

    return (EXIT_SUCCESS);
}
