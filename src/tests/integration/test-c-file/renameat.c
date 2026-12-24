/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

//==================================================================================================
// Configuration
//==================================================================================================

/* Must come first. */
#define _POSIX_C_SOURCE 200809 // AT_FDCWD

//==================================================================================================
// Imports
//==================================================================================================

#include <assert.h>
#include <fcntl.h>
#include <limits.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

//==================================================================================================
// Standalone Functions
//==================================================================================================

// Tests whether we can rename a file, also to another spelling of its name, which keeps the file.
void test_renameat(void)
{
    fprintf(stderr, "testing renameat() ... ");

    const char *filename = "test.txt";
    assert(strlen(filename) < PATH_MAX);

    const char *renamed_filename = "renamed.txt";
    assert(strlen(renamed_filename) < PATH_MAX);

    // Create a test file.
    int fd = open(filename, O_CREAT | O_RDWR, S_IRUSR | S_IWUSR);
    assert(fd != -1);
    assert(close(fd) == 0);

    // Rename test file and check result.
    assert(renameat(AT_FDCWD, filename, AT_FDCWD, renamed_filename) == 0);

    // A rename between spellings of one name, in another case or by its short (8.3) name, names
    // one entry: it succeeds, and keeps the file and its bytes.
    fd = open("Spelling Test.txt", O_CREAT | O_WRONLY, S_IRUSR | S_IWUSR);
    assert(fd != -1 && write(fd, "data", 4) == 4 && close(fd) == 0);
    assert(rename("Spelling Test.txt", "SPELLING TEST.TXT") == 0);
    assert(rename("SPELLI~1.TXT", "spelling test.txt") == 0);
    struct stat st;
    assert(stat("Spelling Test.txt", &st) == 0 && st.st_size == 4);
    assert(unlink("Spelling Test.txt") == 0);

    // Remove renamed test file.
    assert(unlink(renamed_filename) == 0);

    fprintf(stderr, "passed\n");
}
