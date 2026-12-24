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
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <stdbool.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

//==================================================================================================
// Constants
//==================================================================================================

// Names whose first character UTF-8 encodes in two or three bytes.
#define FILE_NAME "été.txt"
#define RENAMED_FILE_NAME "日本語.txt"
#define DIRECTORY_NAME "ñandú"
#define RENAMED_DIRECTORY_NAME "ödir"

// Name whose first character is outside the Basic Multilingual Plane, which the RAMFS does not
// support in names, and which UTF-8 encodes in four bytes.
#define UNSUPPORTED_NAME "😀.txt"

// Contents of the test file.
static const char DATA[] = "non-ASCII";

//==================================================================================================
// Helpers
//==================================================================================================

// Returns whether the directory at `path` has an entry named `name`.
static bool has_entry(const char *path, const char *name)
{
    DIR *dirp = opendir(path);
    assert(dirp != NULL);

    bool found = false;
    struct dirent *entry = NULL;
    while ((entry = readdir(dirp)) != NULL) {
        if (strcmp(entry->d_name, name) == 0) {
            found = true;
        }
    }
    assert(closedir(dirp) == 0);

    return (found);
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

//==================================================================================================
// Standalone Functions
//==================================================================================================

// Tests whether we can create, list, rename, and remove files and directories of the RAMFS whose
// names start with a character that is not ASCII.
void test_non_ascii_names(void)
{
    fprintf(stderr, "testing non-ASCII names ... ");

    // Create a file, and list it.
    int fd = open("/" FILE_NAME, O_CREAT | O_EXCL | O_WRONLY, S_IRUSR | S_IWUSR);
    assert(fd != -1);
    assert(write(fd, DATA, sizeof(DATA) - 1) == (ssize_t)(sizeof(DATA) - 1));
    assert(close(fd) == 0);
    assert(has_entry("/", FILE_NAME));

    // Rename the file, move it to a new directory, and rename that directory.
    assert(rename("/" FILE_NAME, "/" RENAMED_FILE_NAME) == 0);
    assert(!has_entry("/", FILE_NAME));
    assert(has_entry("/", RENAMED_FILE_NAME));
    assert(mkdir("/" DIRECTORY_NAME, S_IRWXU) == 0);
    assert(rename("/" RENAMED_FILE_NAME, "/" DIRECTORY_NAME "/" RENAMED_FILE_NAME) == 0);
    assert(rename("/" DIRECTORY_NAME, "/" RENAMED_DIRECTORY_NAME) == 0);
    assert(has_entry("/" RENAMED_DIRECTORY_NAME, RENAMED_FILE_NAME));
    assert_data("/" RENAMED_DIRECTORY_NAME "/" RENAMED_FILE_NAME);

    // Remove the file and the directory.
    assert(unlink("/" RENAMED_DIRECTORY_NAME "/" RENAMED_FILE_NAME) == 0);
    assert(rmdir("/" RENAMED_DIRECTORY_NAME) == 0);
    assert(!has_entry("/", RENAMED_DIRECTORY_NAME));

    // Fail to create a file with an unsupported name.
    errno = 0;
    assert(open("/" UNSUPPORTED_NAME, O_CREAT | O_EXCL | O_WRONLY, S_IRUSR | S_IWUSR) == -1);
    assert(errno == EINVAL);
    assert(!has_entry("/", UNSUPPORTED_NAME));

    fprintf(stderr, "passed\n");
}
