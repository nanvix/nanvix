/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

//==================================================================================================
// Configuration
//==================================================================================================

/* Must come first. */
#define _POSIX_C_SOURCE 200809L

//==================================================================================================
// Imports
//==================================================================================================

#include <assert.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/statvfs.h>
#include <unistd.h>

//==================================================================================================
// Constants
//==================================================================================================

// Source of renames in the root directory of the RAMFS.
#define SOURCE "/rejected-source"

// Directory of the RAMFS that holds another source of renames.
#define DIRECTORY "/rejected-dir"

// Source of renames in another directory than the root one.
#define INNER_SOURCE DIRECTORY "/source"

// Contents of the sources.
static const char DATA[] = "rejected";

// Names that the RAMFS rejects: with reserved characters, and with a character outside the Basic
// Multilingual Plane.
static const char *const NAMES[] = {"b:c", "a*b", "😀.txt"};

//==================================================================================================
// Helpers
//==================================================================================================

// Creates a file at `path` that holds `DATA`.
static void create_file(const char *path)
{
    int fd = open(path, O_CREAT | O_EXCL | O_WRONLY, S_IRUSR | S_IWUSR);
    assert(fd != -1);
    assert(write(fd, DATA, sizeof(DATA) - 1) == (ssize_t)(sizeof(DATA) - 1));
    assert(close(fd) == 0);
}

// Asserts that the file at `path` holds `DATA`.
static void assert_data(const char *path)
{
    char buf[sizeof(DATA)] = {0};
    int fd = open(path, O_RDONLY);
    assert(fd != -1);

    // A read may return fewer bytes than requested, so read up to the end of the file.
    size_t count = 0;
    ssize_t n = 0;
    while ((n = read(fd, buf + count, sizeof(buf) - count)) > 0) {
        count += (size_t)n;
    }
    assert(n == 0);
    assert(close(fd) == 0);
    assert(count == sizeof(DATA) - 1);
    assert(memcmp(buf, DATA, sizeof(DATA) - 1) == 0);
}

// Asserts that renaming `source` to `target` fails with EINVAL.
static void assert_rename_rejected(const char *source, const char *target)
{
    errno = 0;
    assert(rename(source, target) == -1);
    assert(errno == EINVAL);
}

// Returns the number of free blocks of the RAMFS.
static fsblkcnt_t free_blocks(void)
{
    struct statvfs st;
    assert(statvfs("/", &st) == 0);
    return (st.f_bfree);
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

// Tests whether rename() and mkdir() fail with EINVAL, and change nothing, on names that the RAMFS
// rejects.
void test_rejected_names(void)
{
    fprintf(stderr, "testing rejected names ... ");

    create_file(SOURCE);
    assert(mkdir(DIRECTORY, S_IRWXU) == 0);
    create_file(INNER_SOURCE);
    const fsblkcnt_t free_before = free_blocks();

    for (size_t i = 0; i < sizeof(NAMES) / sizeof(NAMES[0]); i++) {
        char root_path[PATH_MAX];
        char inner_path[PATH_MAX];
        assert(snprintf(root_path, sizeof(root_path), "/%s", NAMES[i]) > 0);
        assert(snprintf(inner_path, sizeof(inner_path), DIRECTORY "/%s", NAMES[i]) > 0);

        // Rename within a directory, and across directories.
        assert_rename_rejected(SOURCE, root_path);
        assert_rename_rejected(SOURCE, inner_path);
        assert_rename_rejected(INNER_SOURCE, root_path);

        // Create a directory.
        errno = 0;
        assert(mkdir(root_path, S_IRWXU) == -1);
        assert(errno == EINVAL);
    }

    // The sources keep their data, and no block leaked.
    assert_data(SOURCE);
    assert_data(INNER_SOURCE);
    assert(free_blocks() == free_before);

    assert(unlink(INNER_SOURCE) == 0);
    assert(rmdir(DIRECTORY) == 0);
    assert(unlink(SOURCE) == 0);

    fprintf(stderr, "passed\n");
}
