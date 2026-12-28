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
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

//==================================================================================================
// Constants
//==================================================================================================

// Scratch file of the test.
#define RECORD_FILE "record-lock-file"

// Number of bytes that the test writes to its scratch file.
#define RECORD_FILE_SIZE 64

// Exit status of a child whose request of F_SETLKW failed with EDEADLK.
#define RECORD_DEADLOCK_VICTIM 2

//==================================================================================================
// Global Variables
//==================================================================================================

// Number of SIGALRM signals that the test caught.
static volatile sig_atomic_t record_alarms = 0;

// Write end of a pipe to which on_record_alarm() reports each SIGALRM signal that it catches, or
// -1.
static volatile sig_atomic_t record_alarm_reports = -1;

//==================================================================================================
// Standalone Functions
//==================================================================================================

// Counts a SIGALRM signal, and reports it to the pipe of record_alarm_reports, if any.
static void on_record_alarm(int signal)
{
    (void)signal;
    record_alarms++;
    if (record_alarm_reports >= 0) {
        ssize_t written = write(record_alarm_reports, "a", 1);
        (void)written;
    }
}

// Catches SIGALRM with or without SA_RESTART, and stores the previous action in `previous`.
static void catch_record_alarm(int flags, struct sigaction *previous)
{
    struct sigaction action = {0};
    action.sa_handler = on_record_alarm;
    action.sa_flags = flags;
    assert(sigemptyset(&action.sa_mask) == 0);
    assert(sigaction(SIGALRM, &action, previous) == 0);
}

// Opens the scratch file of the test with `flags`, creating it if it does not exist.
static int open_record_file(int flags)
{
    int fd = open(RECORD_FILE, O_CREAT | flags, S_IRUSR | S_IWUSR);
    assert(fd >= 0);
    return (fd);
}

// Applies `command` with a lock of `type` on `len` bytes at offset `start` of the file of `fd`, and
// returns what fcntl() returns.
static int lock_record(int fd, int command, short type, off_t start, off_t len)
{
    struct flock lock = {0};
    lock.l_type = type;
    lock.l_whence = SEEK_SET;
    lock.l_start = start;
    lock.l_len = len;
    return (fcntl(fd, command, &lock));
}

// Asserts that `command` with a lock of `type` on `len` bytes at offset `start` of the file of `fd`
// fails with `error`.
static void assert_record_fails(int fd, int command, short type, off_t start, off_t len, int error)
{
    errno = 0;
    assert(lock_record(fd, command, type, start, len) == -1);
    assert(errno == error);
}

// Asserts that F_GETLK reports, for a write lock on the whole file of `fd`, the lock of `type` that
// process `pid` holds on `len` bytes at offset `start`, or no lock if `type` is F_UNLCK.
static void assert_reported(int fd, short type, off_t start, off_t len, pid_t pid)
{
    struct flock lock = {0};
    lock.l_type = F_WRLCK;
    lock.l_whence = SEEK_SET;
    assert(fcntl(fd, F_GETLK, &lock) == 0);
    assert(lock.l_type == type);
    if (type != F_UNLCK) {
        assert(lock.l_whence == SEEK_SET);
        assert(lock.l_start == start && lock.l_len == len && lock.l_pid == pid);
    }
}

// Waits for `child`, which must exit with status zero.
static void join_record_child(pid_t child)
{
    int status = 0;
    assert(waitpid(child, &status, 0) == child);
    assert(WIFEXITED(status) && WEXITSTATUS(status) == 0);
}

// Tests that the locks of other processes conflict as their kinds tell, that F_GETLK reports the
// first lock that conflicts, that a child of fork() gets no lock of its parent, that ranges may
// start from the offset of the descriptor or from the end of the file, and that invalid requests
// fail.
static void test_record_lock_conflicts(void)
{
    int fd = open_record_file(O_RDWR);
    char data[RECORD_FILE_SIZE] = {0};
    assert(write(fd, data, sizeof(data)) == (ssize_t)sizeof(data));
    pid_t parent = getpid();
    assert(lock_record(fd, F_SETLK, F_RDLCK, 20, 10) == 0);
    assert(lock_record(fd, F_SETLK, F_WRLCK, 0, 10) == 0);
    assert_reported(fd, F_UNLCK, 0, 0, 0);

    // A range from the end of the file.
    struct flock tail = {0};
    tail.l_type = F_WRLCK;
    tail.l_whence = SEEK_END;
    tail.l_start = -4;
    assert(fcntl(fd, F_SETLK, &tail) == 0);

    pid_t child = fork();
    assert(child >= 0);
    if (child == 0) {
        int own = open_record_file(O_RDWR);
        assert_reported(own, F_WRLCK, 0, 10, parent);
        assert_record_fails(own, F_SETLK, F_RDLCK, 5, 1, EAGAIN);
        assert(lock_record(own, F_SETLK, F_RDLCK, 20, 1) == 0);
        assert_record_fails(own, F_SETLK, F_WRLCK, 25, 1, EAGAIN);
        assert(lock_record(own, F_SETLK, F_WRLCK, 10, 10) == 0);
        assert_record_fails(own, F_SETLK, F_WRLCK, RECORD_FILE_SIZE - 1, 0, EAGAIN);

        // A child cannot give up the locks of its parent.
        assert(lock_record(own, F_SETLK, F_UNLCK, 0, 0) == 0);
        assert_reported(own, F_WRLCK, 0, 10, parent);

        // F_GETLK leaves the request but its type as it was if no lock conflicts with it.
        struct flock unlocked = {0};
        unlocked.l_type = F_RDLCK;
        unlocked.l_whence = SEEK_CUR;
        unlocked.l_start = 30;
        unlocked.l_len = 5;
        assert(fcntl(own, F_GETLK, &unlocked) == 0);
        assert(unlocked.l_type == F_UNLCK && unlocked.l_whence == SEEK_CUR);
        assert(unlocked.l_start == 30 && unlocked.l_len == 5);

        // lockf() locks from the offset of the descriptor.
        errno = 0;
        assert(lockf(own, F_TEST, 10) == -1 && errno == EACCES);
        errno = 0;
        assert(lockf(own, F_TLOCK, 10) == -1 && errno == EAGAIN);
        // F_TEST finds the read locks of other processes too.
        assert(lseek(own, 20, SEEK_SET) == 20);
        errno = 0;
        assert(lockf(own, F_TEST, 5) == -1 && errno == EACCES);
        assert(lseek(own, 30, SEEK_SET) == 30);
        assert(lockf(own, F_TLOCK, 10) == 0);
        assert(lockf(own, F_TEST, 10) == 0);
        assert(lockf(own, F_ULOCK, 10) == 0);
        _exit(0);
    }
    join_record_child(child);

    // Invalid requests.
    int reader = open_record_file(O_RDONLY);
    assert_record_fails(reader, F_SETLK, F_WRLCK, 0, 1, EBADF);
    assert(lock_record(reader, F_SETLK, F_RDLCK, 40, 1) == 0);
    assert_record_fails(fd, F_SETLK, 42, 0, 1, EINVAL);
    assert_record_fails(fd, F_GETLK, F_UNLCK, 0, 1, EINVAL);
    assert_record_fails(fd, F_SETLK, F_RDLCK, 3, -4, EINVAL);
    assert_record_fails(-1, F_SETLK, F_RDLCK, 0, 1, EBADF);
    errno = 0;
    assert(lockf(reader, F_LOCK, 1) == -1 && errno == EBADF);
    errno = 0;
    assert(lockf(fd, 42, 1) == -1 && errno == EINVAL);

    assert(close(reader) == 0);
    assert(close(fd) == 0);
    assert(unlink(RECORD_FILE) == 0);
}

// Tests that closing any descriptor of a file gives up every lock of its process on the file, and
// that a lock replaces the locks of its process on its bytes, splitting them at its ends.
static void test_record_lock_release(void)
{
    int fd = open_record_file(O_RDWR);
    int other = open_record_file(O_RDONLY);
    assert(lock_record(fd, F_SETLK, F_WRLCK, 0, 100) == 0);
    assert(lock_record(fd, F_SETLK, F_UNLCK, 10, 10) == 0);
    assert(lock_record(fd, F_SETLK, F_RDLCK, 50, 10) == 0);

    int ready[2];
    assert(pipe(ready) == 0);
    int closed[2];
    assert(pipe(closed) == 0);
    pid_t child = fork();
    assert(child >= 0);
    if (child == 0) {
        // The parent holds the only write end, so the read fails instead of blocking if the parent
        // fails.
        assert(close(closed[1]) == 0);
        int own = open_record_file(O_RDWR);
        assert(lock_record(own, F_SETLK, F_WRLCK, 10, 10) == 0);
        assert(lock_record(own, F_SETLK, F_RDLCK, 55, 1) == 0);
        assert_record_fails(own, F_SETLK, F_RDLCK, 20, 1, EAGAIN);
        assert(lock_record(own, F_SETLK, F_UNLCK, 0, 0) == 0);
        assert(write(ready[1], "r", 1) == 1);

        // Once the parent closes another descriptor of the file, it holds no lock on it.
        char byte = 0;
        assert(read(closed[0], &byte, 1) == 1);
        assert_reported(own, F_UNLCK, 0, 0, 0);
        _exit(0);
    }
    // The child holds the only write end, so the read fails instead of blocking if the child fails.
    assert(close(ready[1]) == 0);
    char byte = 0;
    assert(read(ready[0], &byte, 1) == 1);
    assert(close(other) == 0);
    assert(write(closed[1], "c", 1) == 1);
    join_record_child(child);

    assert(close(ready[0]) == 0);
    assert(close(closed[0]) == 0);
    assert(close(closed[1]) == 0);
    assert(close(fd) == 0);
    assert(unlink(RECORD_FILE) == 0);
}

// Tests that a request of F_SETLKW waits until the lock that conflicts is given up, and that of two
// requests that would wait for each other, the one that comes second fails with EDEADLK.
static void test_record_lock_waits(void)
{
    int fd = open_record_file(O_RDWR);
    assert(lock_record(fd, F_SETLK, F_WRLCK, 0, 1) == 0);
    int ready[2];
    assert(pipe(ready) == 0);

    pid_t child = fork();
    assert(child >= 0);
    if (child == 0) {
        int own = open_record_file(O_RDWR);
        assert(lock_record(own, F_SETLK, F_WRLCK, 1, 1) == 0);
        assert(write(ready[1], "r", 1) == 1);
        errno = 0;
        if (lock_record(own, F_SETLKW, F_WRLCK, 0, 1) == 0) {
            _exit(0);
        }
        // The request of the parent came first: exiting gives up the lock that it waits for.
        assert(errno == EDEADLK);
        _exit(RECORD_DEADLOCK_VICTIM);
    }

    // The child holds the only write end, so the read fails instead of blocking if the child fails.
    assert(close(ready[1]) == 0);
    char byte = 0;
    assert(read(ready[0], &byte, 1) == 1);
    // Give the child time to wait for the lock first, which it gets once the parent gives it up.
    assert(usleep(100000) == 0);
    errno = 0;
    int locked = lock_record(fd, F_SETLKW, F_WRLCK, 1, 1);
    assert(locked == 0 || errno == EDEADLK);
    assert(lock_record(fd, F_SETLK, F_UNLCK, 0, 0) == 0);
    // Exactly one of the requests fails: that of the child if that of the parent got its lock.
    int status = 0;
    assert(waitpid(child, &status, 0) == child);
    assert(WIFEXITED(status));
    assert(WEXITSTATUS(status) == (locked == 0 ? RECORD_DEADLOCK_VICTIM : 0));

    assert(close(ready[0]) == 0);
    assert(close(fd) == 0);
    assert(unlink(RECORD_FILE) == 0);
}

// Tests that a signal caught without SA_RESTART interrupts a request that waits for a lock, and
// that one caught with SA_RESTART lets it wait on until it gets the lock.
static void test_record_lock_signals(void)
{
    struct sigaction previous;
    int fd = open_record_file(O_RDWR);
    int reports[2];
    assert(pipe(reports) == 0);
    int ready[2];
    assert(pipe(ready) == 0);

    // A child holds the lock until the parent caught the alarm of its restarted request.
    pid_t child = fork();
    assert(child >= 0);
    if (child == 0) {
        // The parent holds the only write end, so the read fails instead of blocking if the parent
        // fails.
        assert(close(reports[1]) == 0);
        int own = open_record_file(O_RDWR);
        assert(lock_record(own, F_SETLK, F_WRLCK, 0, 0) == 0);
        assert(write(ready[1], "r", 1) == 1);
        char byte = 0;
        assert(read(reports[0], &byte, 1) == 1);
        _exit(0);
    }
    // The child holds the only write end, so the read fails instead of blocking if the child fails.
    assert(close(ready[1]) == 0);
    char byte = 0;
    assert(read(ready[0], &byte, 1) == 1);

    catch_record_alarm(0, &previous);
    record_alarms = 0;
    alarm(1);
    assert_record_fails(fd, F_SETLKW, F_WRLCK, 0, 1, EINTR);
    assert(record_alarms == 1);

    catch_record_alarm(SA_RESTART, NULL);
    record_alarms = 0;
    record_alarm_reports = reports[1];
    alarm(1);
    assert(lock_record(fd, F_SETLKW, F_WRLCK, 0, 1) == 0);
    assert(record_alarms == 1);
    record_alarm_reports = -1;
    join_record_child(child);

    assert(sigaction(SIGALRM, &previous, NULL) == 0);
    assert(close(reports[0]) == 0);
    assert(close(reports[1]) == 0);
    assert(close(ready[0]) == 0);
    assert(close(fd) == 0);
    assert(unlink(RECORD_FILE) == 0);
}

// Tests the record locks of fcntl() and lockf() on the files of the current working directory.
void test_record_locks(void)
{
    fprintf(stderr, "testing record locks ... ");
    test_record_lock_conflicts();
    test_record_lock_release();
    test_record_lock_waits();
    test_record_lock_signals();
    fprintf(stderr, "passed\n");
}
