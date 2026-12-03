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
#include <limits.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

//==================================================================================================
// Constants
//==================================================================================================

// Scratch directory that the directory-stream tests populate.
#define SCRATCH_DIRECTORY "testdir_dirent"

// Entries of the scratch directory.
#define FIRST_ENTRY SCRATCH_DIRECTORY "/first"
#define SECOND_ENTRY SCRATCH_DIRECTORY "/second"

//==================================================================================================
// Helper Functions
//==================================================================================================

// Creates an empty regular file.
static void create_file(const char *path)
{
    int fd = open(path, O_WRONLY | O_CREAT | O_EXCL, S_IRUSR | S_IWUSR);
    assert(fd != -1);
    assert(close(fd) == 0);
}

// Reads a directory stream to its end, and returns the number of entries read. Sets `*found` if
// one of the entries is named `name`.
static int read_entries(DIR *dirp, const char *name, bool *found)
{
    int count = 0;
    struct dirent *entry = NULL;

    *found = false;
    errno = 0;
    while ((entry = readdir(dirp)) != NULL) {
        assert(strlen(entry->d_name) > 0);
        if (strcmp(entry->d_name, name) == 0) {
            *found = true;
        }
        count++;
    }
    assert(errno == 0);

    return (count);
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

// Tests if we can open/close a directory stream.
static void test_opendir_closedir(const char *dirname)
{
    DIR *dirp = NULL;

    dirp = opendir(dirname);
    assert(dirp != NULL);

    assert(closedir(dirp) == 0);
}

// Tests if we can read a directory stream.
static void test_readdir(const char *dirname)
{
    fprintf(stderr, "testing readdir() ... ");

    DIR *dirp = NULL;
    struct dirent *entry = NULL;

    dirp = opendir(dirname);
    assert(dirp != NULL);

    assert(errno == 0);
    while ((entry = readdir(dirp)) != NULL) {
        assert(strlen(entry->d_name) > 0);
        assert(entry->d_ino != 0);
    }
    assert(errno == 0);

    assert(closedir(dirp) == 0);

    fprintf(stderr, "passed\n");
}

// Tests if we can open a directory stream from a file descriptor.
static void test_fdopendir(void)
{
    fprintf(stderr, "testing fdopendir() ... ");

    bool found = false;

    // The stream lists the directory and owns the descriptor.
    int fd = open(SCRATCH_DIRECTORY, O_RDONLY | O_DIRECTORY);
    assert(fd != -1);
    DIR *dirp = fdopendir(fd);
    assert(dirp != NULL);
    assert(dirfd(dirp) == fd);
    assert(read_entries(dirp, "first", &found) == 1);
    assert(found);
    assert(closedir(dirp) == 0);
    errno = 0;
    assert(fcntl(fd, F_GETFD) == -1);
    assert(errno == EBADF);

    // An invalid descriptor is rejected.
    errno = 0;
    assert(fdopendir(-1) == NULL);
    assert(errno == EBADF);

    // A descriptor that does not refer to a directory is rejected and left open.
    fd = open(FIRST_ENTRY, O_RDONLY);
    assert(fd != -1);
    errno = 0;
    assert(fdopendir(fd) == NULL);
    assert(errno == ENOTDIR);
    assert(close(fd) == 0);

    // A search-only descriptor cannot list the directory.
    fd = open(SCRATCH_DIRECTORY, O_SEARCH | O_DIRECTORY);
    assert(fd != -1);
    errno = 0;
    assert(fdopendir(fd) == NULL);
    assert(errno == EBADF);
    assert(close(fd) == 0);

    errno = 0;
    fprintf(stderr, "passed\n");
}

// Tests if we can rewind a directory stream.
static void test_rewinddir(void)
{
    fprintf(stderr, "testing rewinddir() ... ");

    bool found = false;
    struct dirent *entry = NULL;
    char name[NAME_MAX + 1] = {0};

    DIR *dirp = opendir(SCRATCH_DIRECTORY);
    assert(dirp != NULL);

    // Rewinding restarts the listing at the first entry.
    entry = readdir(dirp);
    assert(entry != NULL);
    memcpy(name, entry->d_name, sizeof(name));
    rewinddir(dirp);
    entry = readdir(dirp);
    assert(entry != NULL);
    assert(strcmp(entry->d_name, name) == 0);

    // Rewinding lists the current contents of the directory, including entries created since.
    rewinddir(dirp);
    assert(read_entries(dirp, "second", &found) == 1);
    assert(!found);
    create_file(SECOND_ENTRY);
    rewinddir(dirp);
    assert(read_entries(dirp, "second", &found) == 2);
    assert(found);
    assert(closedir(dirp) == 0);
    assert(unlink(SECOND_ENTRY) == 0);

    // Listing a duplicate of a descriptor and rewinding it leaves the shared position at the
    // start, so the directory can be listed again through another duplicate.
    int fd = open(SCRATCH_DIRECTORY, O_RDONLY | O_DIRECTORY);
    assert(fd != -1);
    for (int i = 0; i < 2; i++) {
        int duplicate = dup(fd);
        assert(duplicate != -1);
        dirp = fdopendir(duplicate);
        assert(dirp != NULL);
        assert(read_entries(dirp, "first", &found) == 1);
        assert(found);
        rewinddir(dirp);
        assert(closedir(dirp) == 0);
    }
    assert(close(fd) == 0);

    errno = 0;
    fprintf(stderr, "passed\n");
}

// Tests directory streams in the working directory.
static void test_directory_streams(void)
{
    test_opendir_closedir(".");
    test_readdir(".");

    assert(mkdir(SCRATCH_DIRECTORY, S_IRWXU) == 0);
    create_file(FIRST_ENTRY);
    test_fdopendir();
    test_rewinddir();
    assert(unlink(FIRST_ENTRY) == 0);
    assert(rmdir(SCRATCH_DIRECTORY) == 0);
}

// Tests system calls on directory entries.
void test_dirent(void)
{
    test_directory_streams();

    if (getenv("NANVIX_TEST_HOSTFS") != NULL) {
        int cwd = open(".", O_RDONLY | O_DIRECTORY);
        assert(cwd != -1);
        assert(chdir("/mnt") == 0);
        errno = 0;
        test_directory_streams();
        assert(fchdir(cwd) == 0);
        assert(close(cwd) == 0);
        errno = 0;
    }
}