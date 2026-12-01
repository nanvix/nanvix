/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

#include "common.h"
#include <assert.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <sys/stat.h>
#include <unistd.h>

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
