/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

#include "common.h"
#include <assert.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <sys/ioctl.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <termios.h>
#include <unistd.h>

// Synchronization flags are accepted and retained, but do not promise storage durability.
void test_open_sync_flags(void)
{
    fprintf(stderr, "testing synchronization flags ... ");
    const int flags[] = {O_SYNC, O_DSYNC, O_RSYNC};
    for (unsigned int i = 0; i < sizeof(flags) / sizeof(flags[0]); i++) {
        int fd = open("os-file", O_CREAT | O_TRUNC | O_RDWR | flags[i], S_IRUSR | S_IWUSR);
        assert(fd >= 0);
        assert((fcntl(fd, F_GETFL) & flags[i]) == flags[i]);
        assert(write(fd, "x", 1) == 1);
        assert(lseek(fd, 0, SEEK_SET) == 0);
        char byte = 0;
        assert(read(fd, &byte, 1) == 1);
        assert(byte == 'x');
        int duplicate = dup(fd);
        assert(duplicate >= 0);
        assert(fcntl(fd, F_SETFL, O_NONBLOCK) == 0);
        assert((fcntl(duplicate, F_GETFL) & flags[i]) == flags[i]);
        assert(close(duplicate) == 0);
        assert(close(fd) == 0);
        assert(unlink("os-file") == 0);
    }
    fprintf(stderr, "passed\n");
}

// Opening a detached console initializes usable terminal state without assigning a terminal.
void test_open_terminal_flags(void)
{
    fprintf(stderr, "testing terminal open flags ... ");
    pid_t child = fork();
    assert(child >= 0);
    if (child == 0) {
        assert(setsid() >= 0);
        int fd = open("/dev/console", O_RDWR | O_NOCTTY | O_TTY_INIT | O_NONBLOCK);
        assert(fd >= 0);
        struct termios attrs;
        struct winsize size;
        assert(tcgetattr(fd, &attrs) == 0);
        assert(ioctl(fd, TIOCGWINSZ, &size) == 0);
        assert(size.ws_row > 0 && size.ws_col > 0);
        assert(fcntl(fd, F_GETFL) & O_NONBLOCK);
        assert(tcgetpgrp(fd) == -1);
        assert(errno == ENOTTY);
        assert(open("/dev/tty", O_RDONLY | O_TTY_INIT) == -1);
        assert(errno == ENXIO);
        assert(close(fd) == 0);
        _exit(0);
    }
    int status = 0;
    assert(waitpid(child, &status, 0) == child);
    assert(WIFEXITED(status) && WEXITSTATUS(status) == 0);
    fprintf(stderr, "passed\n");
}

// Tests execute/search-only descriptors without extending filesystem permission support.
void test_open_access_modes(bool host)
{
    fprintf(stderr, "testing O_EXEC/O_SEARCH (host=%d) ... ", host);
    assert(mkdir("oa-dir", S_IRWXU) == 0);
    int fd = open("oa-dir/file", O_CREAT | O_WRONLY, S_IRUSR | S_IWUSR);
    assert(fd >= 0);
    assert(write(fd, "data", 4) == 4);
    assert(close(fd) == 0);
    assert(open("oa-dir/file", O_EXEC) == -1);
    assert(errno == EACCES);
    assert(open("oa-dir/file", O_EXEC | O_WRONLY) == -1);
    assert(errno == EINVAL);

    fd = open("oa-dir/created", O_EXEC | O_CREAT | O_EXCL, S_IXUSR);
    assert(fd >= 0);
    char empty = 0;
    assert(read(fd, &empty, 1) == -1);
    assert(errno == EBADF);
    assert(close(fd) == 0);
    assert(open("oa-dir/created", O_EXEC | O_CREAT | O_EXCL, S_IXUSR) == -1);
    assert(errno == EEXIST);
    assert(unlink("oa-dir/created") == 0);

    if (host) {
        assert(chmod("oa-dir/file", S_IXUSR) == 0);
        fd = open("oa-dir/file", O_EXEC);
        assert(fd >= 0);
        assert((fcntl(fd, F_GETFL) & O_ACCMODE) == O_EXEC);
        char byte = 0;
        assert(read(fd, &byte, 1) == -1);
        assert(errno == EBADF);
        assert(pread(fd, &byte, 1, 0) == -1);
        assert(errno == EBADF);
        assert(write(fd, "x", 1) == -1);
        assert(errno == EBADF);
        assert(pwrite(fd, "x", 1, 0) == -1);
        assert(errno == EBADF);
        struct stat st = {0};
        assert(fstat(fd, &st) == 0);
        assert(st.st_size == 4);
        assert(close(fd) == 0);
        assert(chmod("oa-dir/file", S_IRUSR | S_IWUSR) == 0);
        assert(chmod("oa-dir", S_IXUSR) == 0);
    }

    int search = open("oa-dir", O_SEARCH | O_DIRECTORY);
    assert(search >= 0);
    assert((fcntl(search, F_GETFL) & O_ACCMODE) == O_SEARCH);
    assert(fcntl(search, F_SETFL, O_NONBLOCK) == 0);
    assert((fcntl(search, F_GETFL) & O_ACCMODE) == O_SEARCH);
    fd = openat(search, "file", O_RDONLY);
    assert(fd >= 0);
    assert(close(fd) == 0);
    int duplicate = dup(search);
    assert(duplicate >= 0);
    assert(read(duplicate, &empty, 1) == -1);
    assert(errno == EBADF);
    assert(write(duplicate, "x", 1) == -1);
    assert(errno == EBADF);
    struct stat directory = {0};
    assert(fstat(duplicate, &directory) == 0);
    assert(S_ISDIR(directory.st_mode));
    assert(close(duplicate) == 0);
    int cwd = open(".", O_RDONLY | O_DIRECTORY);
    assert(cwd >= 0);
    assert(fchdir(search) == 0);
    assert(fchdir(cwd) == 0);
    assert(close(cwd) == 0);
    assert(close(search) == 0);
    if (host) {
        assert(chmod("oa-dir", S_IRWXU) == 0);
    }
    assert(unlink("oa-dir/file") == 0);
    assert(rmdir("oa-dir") == 0);
    fprintf(stderr, "passed\n");
}

// Tests no-follow opens locally and, where supported, through hostfs symbolic links.
void test_open_nofollow(bool links)
{
    fprintf(stderr, "testing O_NOFOLLOW (links=%d) ... ", links);
    assert(mkdir("of-dir", S_IRWXU) == 0);
    int dirfd = open("of-dir", O_RDONLY | O_DIRECTORY | O_NOFOLLOW);
    assert(dirfd >= 0);
    int fd = openat(dirfd, "file", O_CREAT | O_WRONLY | O_NOFOLLOW, S_IRUSR | S_IWUSR);
    assert(fd >= 0);
    assert(write(fd, "data", 4) == 4);
    assert(close(fd) == 0);
    fd = openat(dirfd, "file", O_RDONLY | O_NOFOLLOW);
    assert(fd >= 0);
    assert(close(fd) == 0);
    assert(openat(dirfd, "file", O_RDONLY | O_DIRECTORY | O_NOFOLLOW) == -1);
    assert(errno == ENOTDIR);
    assert(openat(dirfd, "missing", O_RDONLY | O_NOFOLLOW) == -1);
    assert(errno == ENOENT);

    if (links) {
        assert(symlinkat("of-dir/file", AT_FDCWD, "of-link") == 0);
        assert(symlinkat("of-missing", AT_FDCWD, "of-dangling") == 0);
        assert(symlinkat("of-dir", AT_FDCWD, "of-alias") == 0);
        assert(open("of-link", O_RDONLY | O_NOFOLLOW) == -1);
        assert(errno == ELOOP);
        assert(open("of-link", O_WRONLY | O_TRUNC | O_NOFOLLOW) == -1);
        assert(errno == ELOOP);
        assert(open("of-dangling", O_CREAT | O_WRONLY | O_NOFOLLOW, S_IRWXU) == -1);
        assert(errno == ELOOP);
        assert(open("of-dangling", O_CREAT | O_EXCL | O_WRONLY | O_NOFOLLOW, S_IRWXU) == -1);
        assert(errno == EEXIST);
        assert(open("of-alias", O_RDONLY | O_DIRECTORY | O_NOFOLLOW) == -1);
        assert(errno == ELOOP);
        fd = open("of-alias/file", O_RDONLY | O_NOFOLLOW);
        assert(fd >= 0);
        assert(close(fd) == 0);
        fd = open("of-alias/", O_RDONLY | O_NOFOLLOW);
        assert(fd >= 0);
        assert(close(fd) == 0);
        fd = open("of-link", O_RDONLY);
        assert(fd >= 0);
        assert(close(fd) == 0);
        assert(unlink("of-link") == 0);
        assert(unlink("of-dangling") == 0);
        assert(unlink("of-alias") == 0);
        assert(access("of-missing", F_OK) == -1);
        assert(errno == ENOENT);
    }

    struct stat st = {0};
    assert(stat("of-dir/file", &st) == 0);
    assert(st.st_size == 4);
    assert(close(dirfd) == 0);
    assert(unlink("of-dir/file") == 0);
    assert(rmdir("of-dir") == 0);
    fprintf(stderr, "passed\n");
}
