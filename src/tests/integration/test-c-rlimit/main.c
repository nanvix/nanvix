/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

/*
 * Tests setrlimit(): its rules, the soft limit on open files that allocating a descriptor obeys,
 * and the limits that a child of fork() and a new image of execv() keep. The suite is staged in its
 * RAMFS image as /bin/prog, which a child runs with argv[1] == "rlimit-child" after execv().
 */

//==================================================================================================
// Imports
//==================================================================================================

#include <assert.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/resource.h>
#include <sys/wait.h>
#include <unistd.h>

//==================================================================================================
// Constants
//==================================================================================================

// Path of the suite in its RAMFS image, and argv[1] that runs it in the role of a child.
#define TARGET_PATH "/bin/prog"
#define CHILD_MARKER "rlimit-child"
// Limits on open files that the children of the fork() and execv() tests set.
#define CHILD_SOFT_LIMIT 16
#define CHILD_HARD_LIMIT 32
// Soft limit on open files under which the enforcement and shared-mapping tests run.
#define LOW_LIMIT 12
// File that the shared-mapping test maps.
#define MAPPED_FILE "rlimit-mmap.tmp"

// Checks that `call` fails with `error`.
#define CHECK_ERROR(call, error)  \
    do {                          \
        errno = 0;                \
        assert((call) == -1);     \
        assert(errno == (error)); \
    } while (0)

//==================================================================================================
// Private Functions
//==================================================================================================

// Gets the limits on `resource`.
static struct rlimit get_limits(int resource)
{
    struct rlimit rl = {0, 0};
    assert(getrlimit(resource, &rl) == 0);
    return (rl);
}

// Sets the limits on `resource`, and checks that setrlimit() fails with `error`, or succeeds if
// `error` is zero.
static void set_limits(int resource, rlim_t soft, rlim_t hard, int error)
{
    const struct rlimit rl = {soft, hard};
    if (error == 0) {
        assert(setrlimit(resource, &rl) == 0);
    } else {
        CHECK_ERROR(setrlimit(resource, &rl), error);
    }
}

// Checks that the limits on open files are `soft` and `hard`.
static void check_nofile(rlim_t soft, rlim_t hard)
{
    const struct rlimit rl = get_limits(RLIMIT_NOFILE);
    assert((rl.rlim_cur == soft) && (rl.rlim_max == hard));
    assert(sysconf(_SC_OPEN_MAX) == (long)soft);
}

// Checks that setrlimit() accepts only the limits that getrlimit() reports for `resource`.
static void check_fixed_limits(int resource)
{
    const struct rlimit rl = get_limits(resource);
    set_limits(resource, rl.rlim_cur, rl.rlim_max, 0);
    if (rl.rlim_max > 0) {
        set_limits(resource, 0, 0, EPERM);
    }
}

// Duplicates `fd` until dup() fails, which must be with EMFILE, and checks that every duplicate is
// below `limit`. Stores the duplicates in `dups` and returns their number.
static int fill_table(int fd, int limit, int *dups)
{
    int count = 0;
    errno = 0;
    for (int dup_fd = dup(fd); dup_fd != -1; dup_fd = dup(fd)) {
        assert(dup_fd < limit);
        dups[count++] = dup_fd;
    }
    assert(errno == EMFILE);
    return (count);
}

// Closes the `count` descriptors in `dups`.
static void close_all(const int *dups, int count)
{
    for (int i = 0; i < count; i++) {
        assert(close(dups[i]) == 0);
    }
}

// Waits for the child `pid` and checks that it exited with status zero.
static void wait_success(pid_t pid)
{
    int status = 0;
    assert(waitpid(pid, &status, 0) == pid);
    assert(WIFEXITED(status) && (WEXITSTATUS(status) == 0));
}

// Checks the limits on open files that the children of the fork() and execv() tests inherited.
static void check_child_limits(void)
{
    int dups[CHILD_SOFT_LIMIT];
    check_nofile(CHILD_SOFT_LIMIT, CHILD_HARD_LIMIT);
    close_all(dups, fill_table(STDERR_FILENO, CHILD_SOFT_LIMIT, dups));
    set_limits(RLIMIT_NOFILE, CHILD_SOFT_LIMIT, CHILD_HARD_LIMIT + 1, EPERM);
}

// Tests the rules that setrlimit() applies.
static void test_rules(void)
{
    const struct rlimit initial = get_limits(RLIMIT_NOFILE);
    const rlim_t max = initial.rlim_max;

    // The current limits can be set again, but invalid ones cannot be set.
    set_limits(RLIMIT_NOFILE, initial.rlim_cur, max, 0);
    check_nofile(initial.rlim_cur, max);
    set_limits(-1, 0, 0, EINVAL);
    set_limits(RLIMIT_NLIMITS, 0, 0, EINVAL);
    set_limits(RLIMIT_NOFILE, max, max - 1, EINVAL);
    set_limits(RLIMIT_CORE, 1, 0, EINVAL);
    CHECK_ERROR(setrlimit(RLIMIT_NOFILE, NULL), EINVAL);

    // The soft limit on open files may be lowered, and raised up to the hard limit, which cannot be
    // raised. The other limits keep the values that getrlimit() reports.
    set_limits(RLIMIT_NOFILE, LOW_LIMIT, max, 0);
    check_nofile(LOW_LIMIT, max);
    set_limits(RLIMIT_NOFILE, max, max + 1, EPERM);
    set_limits(RLIMIT_NOFILE, max, RLIM_INFINITY, EPERM);
    set_limits(RLIMIT_NOFILE, max, max, 0);
    check_nofile(max, max);
    for (int resource = 0; resource < RLIMIT_NLIMITS; resource++) {
        if (resource != RLIMIT_NOFILE) {
            check_fixed_limits(resource);
        }
    }
}

// Tests that descriptors are allocated only below the soft limit on open files, which may be lowered
// below a descriptor that is open.
static void test_enforcement(void)
{
    const rlim_t max = get_limits(RLIMIT_NOFILE).rlim_max;
    const int fd = open("/dev/null", O_WRONLY);
    const int high = LOW_LIMIT + 4;
    assert((fd >= 0) && (fd < LOW_LIMIT - 1));
    assert(dup2(fd, high) == high);
    set_limits(RLIMIT_NOFILE, LOW_LIMIT, max, 0);

    // Every call that allocates a descriptor fails with EMFILE once those below the limit are open.
    int dups[LOW_LIMIT];
    int pipe_fds[2];
    const int count = fill_table(fd, LOW_LIMIT, dups);
    CHECK_ERROR(open("/dev/null", O_RDONLY), EMFILE);
    CHECK_ERROR(pipe(pipe_fds), EMFILE);
    CHECK_ERROR(fcntl(fd, F_DUPFD, 0), EMFILE);

    // dup2() cannot target a descriptor at or above the limit, even an open one, unless it is the
    // source, nor can F_DUPFD start there.
    CHECK_ERROR(dup2(fd, LOW_LIMIT), EBADF);
    CHECK_ERROR(dup2(fd, high), EBADF);
    assert(dup2(high, high) == high);
    CHECK_ERROR(fcntl(fd, F_DUPFD, LOW_LIMIT), EINVAL);
    assert(dup2(fd, LOW_LIMIT - 1) == LOW_LIMIT - 1);

    // A pipe needs two free descriptors, and takes none if it finds only one.
    assert(close(LOW_LIMIT - 1) == 0);
    CHECK_ERROR(pipe(pipe_fds), EMFILE);
    assert(fcntl(fd, F_DUPFD, LOW_LIMIT - 1) == LOW_LIMIT - 1);

    // The descriptor above the limit stays usable, and it can be duplicated below the limit.
    assert(write(high, "x", 1) == 1);
    assert(close(dups[0]) == 0);
    assert(dup(high) == dups[0]);
    close_all(dups, count);
    assert(close(high) == 0);
    set_limits(RLIMIT_NOFILE, max, max, 0);
    assert(close(fd) == 0);
}

// Tests that a child of fork() inherits the limits on open files, which each process then changes
// on its own. Lowering the hard limit cannot be undone, so only children do it.
static void test_fork(void)
{
    const struct rlimit initial = get_limits(RLIMIT_NOFILE);
    const pid_t pid = fork();
    assert(pid >= 0);
    if (pid == 0) {
        set_limits(RLIMIT_NOFILE, CHILD_SOFT_LIMIT, CHILD_HARD_LIMIT, 0);
        const pid_t grandchild = fork();
        assert(grandchild >= 0);
        if (grandchild == 0) {
            check_child_limits();
            set_limits(RLIMIT_NOFILE, CHILD_HARD_LIMIT, CHILD_HARD_LIMIT, 0);
            _exit(0);
        }
        wait_success(grandchild);
        check_nofile(CHILD_SOFT_LIMIT, CHILD_HARD_LIMIT);
        _exit(0);
    }
    wait_success(pid);
    check_nofile(initial.rlim_cur, initial.rlim_max);
}

// Tests that a new image of execv() keeps the limits on open files.
static void test_exec(void)
{
    const pid_t pid = fork();
    assert(pid >= 0);
    if (pid == 0) {
        char *const argv[] = {(char *)TARGET_PATH, (char *)CHILD_MARKER, NULL};
        set_limits(RLIMIT_NOFILE, CHILD_SOFT_LIMIT, CHILD_HARD_LIMIT, 0);
        (void)execv(TARGET_PATH, argv);
        _exit(1);
    }
    wait_success(pid);
}

// Tests that a file can be mapped shared under a low soft limit on open files, also of zero: the
// mapping writes its changes back through an internal descriptor of the C library, which the soft
// limit does not bound.
static void test_shared_mapping(void)
{
    const rlim_t max = get_limits(RLIMIT_NOFILE).rlim_max;
    const size_t length = (size_t)sysconf(_SC_PAGESIZE);
    const int fd = open(MAPPED_FILE, O_RDWR | O_CREAT | O_TRUNC, 0644);
    assert((fd >= 0) && (ftruncate(fd, (off_t)length) == 0));

    const rlim_t limits[] = {LOW_LIMIT, 0};
    for (size_t i = 0; i < (sizeof(limits) / sizeof(limits[0])); i++) {
        set_limits(RLIMIT_NOFILE, limits[i], max, 0);
        const char value = (char)('x' + i);
        char byte = 0;
        char *map = mmap(NULL, length, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
        assert(map != MAP_FAILED);
        map[0] = value;
        assert(munmap(map, length) == 0);
        assert((pread(fd, &byte, 1, 0) == 1) && (byte == value));
    }
    CHECK_ERROR(dup(fd), EMFILE);

    set_limits(RLIMIT_NOFILE, max, max, 0);
    assert((close(fd) == 0) && (unlink(MAPPED_FILE) == 0));
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

// Tests setrlimit(), or checks the limits that execv() kept if argv[1] is CHILD_MARKER.
int main(int argc, char *argv[])
{
    if ((argc > 1) && (strcmp(argv[1], CHILD_MARKER) == 0)) {
        check_child_limits();
        return (0);
    }

    fprintf(stderr, "testing setrlimit() ... ");
    test_rules();
    test_enforcement();
    test_fork();
    test_exec();
    test_shared_mapping();
    fprintf(stderr, "passed\n");

    return (0);
}
