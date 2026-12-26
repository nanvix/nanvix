/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

//==================================================================================================
// Imports
//==================================================================================================

#include "common.h"
#include <assert.h>
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdio.h>
#include <sys/file.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

//==================================================================================================
// Constants
//==================================================================================================

// Scratch file of the test.
#define FLOCK_FILE "flock-file"

// Name to which the test renames its scratch file.
#define FLOCK_RENAMED "flock-renamed"

// Name of a link to the scratch file of the test.
#define FLOCK_LINK "flock-link"

//==================================================================================================
// Global Variables
//==================================================================================================

// Number of SIGALRM signals that the test caught.
static volatile sig_atomic_t alarms = 0;

// Write end of a pipe to which on_alarm() reports each SIGALRM signal that it catches, or -1.
static volatile sig_atomic_t alarm_reports = -1;

//==================================================================================================
// Standalone Functions
//==================================================================================================

// Counts a SIGALRM signal, and reports it to the pipe of alarm_reports, if any.
static void on_alarm(int signal)
{
    (void)signal;
    alarms++;
    if (alarm_reports >= 0) {
        ssize_t written = write(alarm_reports, "a", 1);
        (void)written;
    }
}

// Opens the file `path` for reading and writing, creating it if it does not exist.
static int open_file(const char *path)
{
    int fd = open(path, O_CREAT | O_RDWR, S_IRUSR | S_IWUSR);
    assert(fd >= 0);
    return (fd);
}

// Asserts that `operation` on `fd` fails with `error`.
static void assert_flock_fails(int fd, int operation, int error)
{
    errno = 0;
    assert(flock(fd, operation) == -1);
    assert(errno == error);
}

// Catches SIGALRM with or without SA_RESTART, and stores the previous action in `previous`.
static void catch_alarm(int flags, struct sigaction *previous)
{
    struct sigaction action = {0};
    action.sa_handler = on_alarm;
    action.sa_flags = flags;
    assert(sigemptyset(&action.sa_mask) == 0);
    assert(sigaction(SIGALRM, &action, previous) == 0);
}

// Tests that shared locks coexist, that an exclusive lock conflicts with the locks of other open
// file descriptions, that a conversion gives the lock up first, and that invalid requests fail.
static void test_flock_conflicts(void)
{
    int first = open_file(FLOCK_FILE);
    int second = open_file(FLOCK_FILE);

    assert(flock(first, LOCK_EX) == 0);
    assert(flock(first, LOCK_EX | LOCK_NB) == 0);
    assert_flock_fails(second, LOCK_SH | LOCK_NB, EWOULDBLOCK);
    assert(flock(first, LOCK_UN) == 0);
    assert(flock(second, LOCK_SH | LOCK_NB) == 0);
    assert(flock(first, LOCK_SH | LOCK_NB) == 0);

    // A failed conversion leaves its description without a lock, as on Linux.
    assert_flock_fails(first, LOCK_EX | LOCK_NB, EWOULDBLOCK);
    assert(flock(second, LOCK_EX | LOCK_NB) == 0);
    assert(flock(second, LOCK_UN | LOCK_NB) == 0);

    assert_flock_fails(first, 0, EINVAL);
    assert_flock_fails(first, LOCK_NB, EINVAL);
    assert_flock_fails(first, LOCK_SH | LOCK_EX, EINVAL);
    assert_flock_fails(-1, LOCK_SH, EBADF);

    // Both ends of a pipe are one file.
    int pipefd[2];
    assert(pipe(pipefd) == 0);
    assert(flock(pipefd[0], LOCK_EX | LOCK_NB) == 0);
    assert_flock_fails(pipefd[1], LOCK_EX | LOCK_NB, EWOULDBLOCK);
    assert(close(pipefd[0]) == 0);
    assert(close(pipefd[1]) == 0);

    assert(close(first) == 0);
    assert(close(second) == 0);
    assert(unlink(FLOCK_FILE) == 0);
}

// Tests that a duplicate shares the lock of its descriptor, which lasts until the last descriptor
// of the open file description is closed, and that a lock follows its file across a rename and to
// its hard links, if `links` tells that the file system has them, but not to a file created under
// the name of a removed one.
static void test_flock_descriptions(bool links)
{
    int fd = open_file(FLOCK_FILE);
    int other = open_file(FLOCK_FILE);
    int duplicate = dup(fd);
    assert(duplicate >= 0);

    assert(flock(fd, LOCK_EX) == 0);
    assert(flock(duplicate, LOCK_UN) == 0);
    assert(flock(other, LOCK_EX | LOCK_NB) == 0);
    assert(flock(other, LOCK_UN) == 0);

    assert(flock(duplicate, LOCK_EX) == 0);
    assert(close(duplicate) == 0);
    assert_flock_fails(other, LOCK_SH | LOCK_NB, EWOULDBLOCK);

    assert(rename(FLOCK_FILE, FLOCK_RENAMED) == 0);
    int renamed = open_file(FLOCK_RENAMED);
    assert_flock_fails(renamed, LOCK_SH | LOCK_NB, EWOULDBLOCK);
    if (links) {
        assert(link(FLOCK_RENAMED, FLOCK_LINK) == 0);
        int linked = open_file(FLOCK_LINK);
        assert_flock_fails(linked, LOCK_SH | LOCK_NB, EWOULDBLOCK);
        assert(close(linked) == 0);
        assert(unlink(FLOCK_LINK) == 0);
    }
    assert(unlink(FLOCK_RENAMED) == 0);
    int created = open_file(FLOCK_RENAMED);
    assert(flock(created, LOCK_EX | LOCK_NB) == 0);

    assert(close(fd) == 0);
    assert(flock(renamed, LOCK_EX | LOCK_NB) == 0);
    assert(close(created) == 0);
    assert(close(renamed) == 0);
    assert(close(other) == 0);
    assert(unlink(FLOCK_RENAMED) == 0);
}

// Tests that a forked child shares the locks of the open file descriptions that it inherits, and
// that a request that waits for a lock gets it once its holder gives it up.
static void test_flock_fork(void)
{
    int fd = open_file(FLOCK_FILE);
    assert(flock(fd, LOCK_EX) == 0);
    int ready[2];
    assert(pipe(ready) == 0);

    pid_t child = fork();
    assert(child >= 0);
    if (child == 0) {
        // Closing the inherited descriptor keeps the lock of the parent.
        assert(close(fd) == 0);
        int own = open_file(FLOCK_FILE);
        assert_flock_fails(own, LOCK_EX | LOCK_NB, EWOULDBLOCK);
        assert(write(ready[1], "r", 1) == 1);
        assert(flock(own, LOCK_EX) == 0);
        _exit(0);
    }

    // The child holds the only write end, so the read fails instead of blocking if the child fails.
    assert(close(ready[1]) == 0);
    char byte = 0;
    assert(read(ready[0], &byte, 1) == 1);
    // Give the child time to wait for the lock, which it gets once the parent gives it up.
    assert(usleep(100000) == 0);
    assert(flock(fd, LOCK_UN) == 0);
    int status = 0;
    assert(waitpid(child, &status, 0) == child);
    assert(WIFEXITED(status) && WEXITSTATUS(status) == 0);

    assert(close(ready[0]) == 0);
    assert(close(fd) == 0);
    assert(unlink(FLOCK_FILE) == 0);
}

// Tests that a signal caught without SA_RESTART interrupts a request that waits for a lock, and
// that one caught with SA_RESTART lets it wait on until it gets the lock.
static void test_flock_signals(void)
{
    struct sigaction previous;
    int holder = open_file(FLOCK_FILE);
    int waiter = open_file(FLOCK_FILE);
    assert(flock(holder, LOCK_EX) == 0);

    catch_alarm(0, &previous);
    alarms = 0;
    alarm(1);
    assert_flock_fails(waiter, LOCK_EX, EINTR);
    assert(alarms == 1);

    // A child keeps the lock of the open file description that it inherits until the parent
    // caught the alarm, so the restarted request gets the lock once the child exits.
    int reports[2];
    assert(pipe(reports) == 0);
    pid_t child = fork();
    assert(child >= 0);
    if (child == 0) {
        // The parent holds the only write end, so the read fails instead of blocking if the parent
        // fails.
        assert(close(reports[1]) == 0);
        char byte = 0;
        assert(read(reports[0], &byte, 1) == 1);
        _exit(0);
    }
    assert(close(holder) == 0);
    catch_alarm(SA_RESTART, NULL);
    alarms = 0;
    alarm_reports = reports[1];
    alarm(1);
    assert(flock(waiter, LOCK_EX) == 0);
    assert(alarms == 1);
    alarm_reports = -1;
    int status = 0;
    assert(waitpid(child, &status, 0) == child);
    assert(WIFEXITED(status) && WEXITSTATUS(status) == 0);

    assert(sigaction(SIGALRM, &previous, NULL) == 0);
    assert(close(reports[0]) == 0);
    assert(close(reports[1]) == 0);
    assert(close(waiter) == 0);
    assert(unlink(FLOCK_FILE) == 0);
}

// Tests flock() on the files of the current working directory, whose file system has hard links if
// `links` is true.
void test_flock(bool links)
{
    fprintf(stderr, "testing flock() ... ");
    test_flock_conflicts();
    test_flock_descriptions(links);
    test_flock_fork();
    test_flock_signals();
    fprintf(stderr, "passed\n");
}
