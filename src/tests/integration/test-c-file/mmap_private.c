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
#include <stdint.h>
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
#define FILE_NAME "mmap-private.tmp"

//==================================================================================================
// Global Variables
//==================================================================================================

// Buffer for reads of the test file, larger than it.
static unsigned char file_buffer[FILE_LEN + PAGE_LEN];

//==================================================================================================
// Private Functions
//==================================================================================================

// Returns the byte at `offset` of the test file. It is never zero, and it differs between pages.
static unsigned char pattern(size_t offset)
{
    return ((unsigned char)((offset % 251) + (offset / PAGE_LEN) + 1));
}

// Asserts that the `len` bytes at `bytes` are those of the test file from `offset`.
static void check_pattern(const unsigned char *bytes, size_t offset, size_t len)
{
    for (size_t i = 0; i < len; i++) {
        assert(bytes[i] == pattern(offset + i));
    }
}

// Asserts that the `len` bytes at `bytes` are zero.
static void check_zero(const unsigned char *bytes, size_t len)
{
    for (size_t i = 0; i < len; i++) {
        assert(bytes[i] == 0);
    }
}

// Creates the test file.
static void create_file(void)
{
    for (size_t i = 0; i < FILE_LEN; i++) {
        file_buffer[i] = pattern(i);
    }

    int fd = open(FILE_NAME, O_CREAT | O_TRUNC | O_WRONLY, S_IRUSR | S_IWUSR);
    assert(fd != -1);
    size_t written = 0;
    while (written < FILE_LEN) {
        ssize_t count = write(fd, file_buffer + written, FILE_LEN - written);
        assert(count > 0);
        written += (size_t)count;
    }
    assert(close(fd) == 0);
}

// Asserts that the test file holds what create_file() wrote, and nothing more.
static void check_file(void)
{
    int fd = open(FILE_NAME, O_RDONLY);
    assert(fd != -1);
    size_t len = 0;
    ssize_t count = 0;
    while ((count = read(fd, file_buffer + len, sizeof(file_buffer) - len)) > 0) {
        len += (size_t)count;
    }
    assert(count == 0);
    assert(len == FILE_LEN);
    check_pattern(file_buffer, 0, FILE_LEN);
    assert(close(fd) == 0);
}

// Maps `len` bytes of the test file from `offset` with `prot`, through a descriptor opened with
// `flags`, which is closed before the mapping is returned.
static unsigned char *map_file(size_t len, int prot, int flags, off_t offset)
{
    int fd = open(FILE_NAME, flags);
    assert(fd != -1);
    unsigned char *map = mmap(NULL, len, prot, MAP_PRIVATE, fd, offset);
    assert(map != MAP_FAILED);
    assert(close(fd) == 0);
    return (map);
}

// Asserts that mmap() of `len` bytes of `fd` from `offset` fails with `error`.
static void check_mmap_fails(int fd, size_t len, int prot, off_t offset, int error)
{
    errno = 0;
    assert(mmap(NULL, len, prot, MAP_PRIVATE, fd, offset) == MAP_FAILED);
    assert(errno == error);
}

// Tests that a private mapping holds the bytes of the file, that the rest of its last page is zero,
// and that its writes do not reach the file.
static void test_contents(void)
{
    unsigned char *map = map_file(FILE_LEN, PROT_READ | PROT_WRITE, O_RDWR, 0);
    check_pattern(map, 0, FILE_LEN);
    check_zero(map + FILE_LEN, FILE_PAGES_LEN - FILE_LEN);

    memset(map, 0xa5, FILE_PAGES_LEN);
    assert(msync(map, FILE_PAGES_LEN, MS_SYNC) == 0);
    assert(munmap(map, FILE_PAGES_LEN) == 0);
    check_file();
}

// Tests a mapping at an offset in the file, through a descriptor that is open for reading only.
static void test_offset(void)
{
    unsigned char *map = map_file(2 * PAGE_LEN, PROT_READ, O_RDONLY, PAGE_LEN);
    check_pattern(map, PAGE_LEN, 2 * PAGE_LEN);
    assert(munmap(map, 2 * PAGE_LEN) == 0);
}

// Tests that the pages of a mapping past the end of the file are zero.
static void test_past_end(void)
{
    // The last page of the file, and two pages wholly past its end.
    unsigned char *map = map_file(3 * PAGE_LEN, PROT_READ, O_RDONLY, 3 * PAGE_LEN);
    check_pattern(map, 3 * PAGE_LEN, FILE_LEN - 3 * PAGE_LEN);
    check_zero(map + (FILE_LEN - 3 * PAGE_LEN), 3 * PAGE_LEN - (FILE_LEN - 3 * PAGE_LEN));
    assert(munmap(map, 3 * PAGE_LEN) == 0);

    // A mapping that starts past the end of the file.
    map = map_file(PAGE_LEN, PROT_READ, O_RDONLY, 8 * PAGE_LEN);
    check_zero(map, PAGE_LEN);
    assert(munmap(map, PAGE_LEN) == 0);
}

// Tests that unmapping a page in the middle of a mapping keeps the other pages, with their bytes.
static void test_partial_munmap(void)
{
    unsigned char *map = map_file(3 * PAGE_LEN, PROT_READ | PROT_WRITE, O_RDWR, 0);
    assert(munmap(map + PAGE_LEN, PAGE_LEN) == 0);
    check_pattern(map, 0, PAGE_LEN);
    check_pattern(map + 2 * PAGE_LEN, 2 * PAGE_LEN, PAGE_LEN);
    assert(munmap(map, PAGE_LEN) == 0);
    assert(munmap(map + 2 * PAGE_LEN, PAGE_LEN) == 0);
}

// Tests that a mapping that cannot be accessed holds the bytes of the file once it can be read.
static void test_protection(void)
{
    unsigned char *map = map_file(PAGE_LEN, PROT_NONE, O_RDONLY, 0);
    assert(mprotect(map, PAGE_LEN, PROT_READ) == 0);
    check_pattern(map, 0, PAGE_LEN);
    assert(munmap(map, PAGE_LEN) == 0);
}

// Tests the errors of mmap() for mappings of files.
static void test_errors(void)
{
    // A descriptor that is not open for reading.
    int fd = open(FILE_NAME, O_WRONLY);
    assert(fd != -1);
    check_mmap_fails(fd, PAGE_LEN, PROT_READ, 0, EACCES);
    assert(close(fd) == 0);

    // An offset that is negative or not a multiple of the page size, and a mapping that ends past
    // the largest offset of a file.
    fd = open(FILE_NAME, O_RDONLY);
    assert(fd != -1);
    check_mmap_fails(fd, PAGE_LEN, PROT_READ, 1, EINVAL);
    check_mmap_fails(fd, PAGE_LEN, PROT_READ, PAGE_LEN / 2, EINVAL);
    check_mmap_fails(fd, PAGE_LEN, PROT_READ, -PAGE_LEN, EINVAL);
    const off_t last_page = INT64_MAX - (INT64_MAX % PAGE_LEN);
    check_mmap_fails(fd, 2 * PAGE_LEN, PROT_READ, last_page, EOVERFLOW);

    // A descriptor that is not open.
    assert(close(fd) == 0);
    check_mmap_fails(fd, PAGE_LEN, PROT_READ, 0, EBADF);
    check_mmap_fails(-1, PAGE_LEN, PROT_READ, 0, EBADF);

    // Files that are not regular files.
    fd = open(".", O_RDONLY | O_DIRECTORY);
    assert(fd != -1);
    check_mmap_fails(fd, PAGE_LEN, PROT_READ, 0, ENODEV);
    assert(close(fd) == 0);
    int fds[2];
    assert(pipe(fds) == 0);
    check_mmap_fails(fds[0], PAGE_LEN, PROT_READ, 0, ENODEV);
    assert(close(fds[0]) == 0);
    assert(close(fds[1]) == 0);
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

// Tests whether mmap() maps files privately.
void test_mmap_private(void)
{
    fprintf(stderr, "testing mmap() of private file mappings ... ");

    create_file();
    test_contents();
    test_offset();
    test_past_end();
    test_partial_munmap();
    test_protection();
    test_errors();
    assert(unlink(FILE_NAME) == 0);

    fprintf(stderr, "passed\n");
}
