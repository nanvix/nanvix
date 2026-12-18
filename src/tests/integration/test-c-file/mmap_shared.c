/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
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
#include <sys/stat.h>
#include <unistd.h>

//==================================================================================================
// Constants
//==================================================================================================

// Size of a page.
#define PAGE_LEN 4096

// Length of the test file: whole pages, and a tail that ends inside a page.
#define FILE_LEN (3 * PAGE_LEN + 123)

// Length of the pages that cover the test file.
#define FILE_PAGES_LEN (4 * PAGE_LEN)

// Name of the test file.
#define FILE_NAME "mmap-shared.tmp"

//==================================================================================================
// Global Variables
//==================================================================================================

// Bytes that the test file is expected to hold.
static unsigned char expected[FILE_LEN];

//==================================================================================================
// Private Functions
//==================================================================================================

// Creates the test file, with bytes that differ between pages, and which `expected` then holds.
static void create_file(void)
{
    for (size_t i = 0; i < FILE_LEN; i++) {
        expected[i] = (unsigned char)((i % 251) + (i / PAGE_LEN) + 1);
    }

    int fd = open(FILE_NAME, O_CREAT | O_TRUNC | O_WRONLY, S_IRUSR | S_IWUSR);
    assert(fd != -1);
    assert(write(fd, expected, FILE_LEN) == FILE_LEN);
    assert(close(fd) == 0);
}

// Maps the test file shared with `prot`, through a descriptor opened with `flags`, which is closed
// before the mapping is returned.
static unsigned char *map_file(int prot, int flags)
{
    int fd = open(FILE_NAME, flags);
    assert(fd != -1);
    unsigned char *map = mmap(NULL, FILE_LEN, prot, MAP_SHARED, fd, 0);
    assert(map != MAP_FAILED);
    assert(close(fd) == 0);
    return (map);
}

// Tests that a shared mapping of a descriptor that is not open for writing holds the bytes of the
// file, and may never be written, even once a part of it is unmapped.
static void test_read_only(void)
{
    int fd = open(FILE_NAME, O_RDONLY);
    assert(fd != -1);
    errno = 0;
    assert(mmap(NULL, FILE_LEN, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0) == MAP_FAILED);
    assert(errno == EACCES);
    assert(close(fd) == 0);

    unsigned char *map = map_file(PROT_READ, O_RDONLY);
    assert(memcmp(map, expected, FILE_LEN) == 0);
    assert(munmap(map + PAGE_LEN, PAGE_LEN) == 0);
    errno = 0;
    assert(mprotect(map + 3 * PAGE_LEN, PAGE_LEN, PROT_READ | PROT_WRITE) == -1);
    assert(errno == EACCES);
    assert(memcmp(map + 2 * PAGE_LEN, expected + 2 * PAGE_LEN, FILE_LEN - 2 * PAGE_LEN) == 0);
    assert(mprotect(map, PAGE_LEN, PROT_NONE) == 0);
    assert(munmap(map, PAGE_LEN) == 0);
    assert(munmap(map + 2 * PAGE_LEN, FILE_PAGES_LEN - 2 * PAGE_LEN) == 0);
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

// Tests whether mmap() maps files shared.
void test_mmap_shared(void)
{
    fprintf(stderr, "testing mmap() of shared file mappings ... ");

    create_file();
    test_read_only();
    assert(unlink(FILE_NAME) == 0);

    fprintf(stderr, "passed\n");
}
