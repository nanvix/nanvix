/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

//==================================================================================================
// Configuration
//==================================================================================================

/* Must come first. */
#define _POSIX_C_SOURCE 200809 // utimensat()

//==================================================================================================
// Imports
//==================================================================================================

#include "common.h"
#include <assert.h>
#include <fcntl.h>
#include <stdbool.h>
#include <stdio.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>

//==================================================================================================
// Constants
//==================================================================================================

// Scratch directory, and the directories in it whose entries the test changes.
#define SCRATCH "testdir_times"
#define FIRST SCRATCH "/first"
#define SECOND SCRATCH "/second"

// Times that the test gives to a directory before it changes its entries: 2003-01-05T23:19:42Z, and
// the start of that day, as FAT stores modification times to 2 s, and access times to the day.
#define OLD_MTIME ((time_t)1041808782)
#define OLD_ATIME ((time_t)1041724800)

//==================================================================================================
// Private Functions
//==================================================================================================

// Sets the times of a directory to OLD_ATIME and OLD_MTIME.
static void age_directory(const char *dirname)
{
    const struct timespec times[2] = {{.tv_sec = OLD_ATIME}, {.tv_sec = OLD_MTIME}};
    assert(utimensat(AT_FDCWD, dirname, times, 0) == 0);

    struct stat st = {0};
    assert(stat(dirname, &st) == 0);
    assert(st.st_atime == OLD_ATIME);
    assert(st.st_mtime == OLD_MTIME);
}

// Asserts whether a directory was modified since its times were set, which was not before @p start.
static void assert_modified(const char *dirname, bool modified, time_t start)
{
    struct stat st = {0};
    assert(stat(dirname, &st) == 0);
    assert(modified ? st.st_mtime >= start - 1 : st.st_mtime == OLD_MTIME);
}

// Creates an empty file.
static void create_file(const char *pathname)
{
    const int fd = open(pathname, O_CREAT | O_EXCL | O_WRONLY, S_IRUSR | S_IWUSR);
    assert(fd >= 0);
    assert(close(fd) == 0);
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

// Tests whether utimensat() sets the times of directories, and whether creating, renaming, and
// removing entries sets the modification times of the directories that hold them, and of no others,
// to the current time.
void test_directory_times(void)
{
    fprintf(stderr, "testing directory times ... ");

    const time_t start = time(NULL);
    assert(mkdir(SCRATCH, S_IRWXU) == 0);
    assert(mkdir(FIRST, S_IRWXU) == 0);
    assert(mkdir(SECOND, S_IRWXU) == 0);

    age_directory(FIRST);
    age_directory(SECOND);
    create_file(FIRST "/file");
    assert_modified(FIRST, true, start);

    age_directory(FIRST);
    assert(rename(FIRST "/file", FIRST "/renamed") == 0);
    assert_modified(FIRST, true, start);
    assert_modified(SECOND, false, start);

    age_directory(FIRST);
    assert(rename(FIRST "/renamed", SECOND "/moved") == 0);
    assert_modified(FIRST, true, start);
    assert_modified(SECOND, true, start);

    age_directory(FIRST);
    age_directory(SECOND);
    assert(unlink(SECOND "/moved") == 0);
    assert_modified(SECOND, true, start);

    age_directory(SECOND);
    assert(mkdir(SECOND "/dir", S_IRWXU) == 0);
    assert_modified(SECOND, true, start);

    age_directory(SECOND);
    assert(rmdir(SECOND "/dir") == 0);
    assert_modified(SECOND, true, start);
    assert_modified(FIRST, false, start);

    // Clean up.
    assert(rmdir(FIRST) == 0);
    assert(rmdir(SECOND) == 0);
    assert(rmdir(SCRATCH) == 0);

    fprintf(stderr, "passed\n");
}
