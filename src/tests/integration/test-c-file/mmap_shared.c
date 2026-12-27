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
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/wait.h>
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

// First internal descriptor of the C library (MAX_OPEN_FDS), which programs cannot allocate, nor
// target with dup2(), and from which the duplicates of the descriptors of shared mappings are
// taken.
#define INTERNAL_MIN_FD 2048

// Lowest descriptor that the C library took for the duplicate of the descriptor of a shared mapping
// before it had internal descriptors (MAX_OPEN_FDS / 2).
#define FORMER_SHARED_FD 1024

// Name of the file that the descriptors that the program makes on the numbers that the duplicates
// of the descriptors of shared mappings used to take refer to.
#define OTHER_NAME "mmap-other.tmp"

//==================================================================================================
// Global Variables
//==================================================================================================

// Bytes that the test file is expected to hold.
static unsigned char expected[FILE_LEN];

// Buffer for reads of the test file, larger than it.
static unsigned char file_buffer[FILE_LEN + PAGE_LEN];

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

// Asserts that the test file holds `FILE_LEN` bytes, of which the `len` bytes from `offset` are
// those that `expected` holds.
static void check_file_range(size_t offset, size_t len)
{
    int fd = open(FILE_NAME, O_RDONLY);
    assert(fd != -1);
    size_t total = 0;
    ssize_t count = 0;
    while ((count = read(fd, file_buffer + total, sizeof(file_buffer) - total)) > 0) {
        total += (size_t)count;
    }
    assert(count == 0);
    assert(total == FILE_LEN);
    assert(memcmp(file_buffer + offset, expected + offset, len) == 0);
    assert(close(fd) == 0);
}

// Asserts that the test file holds the bytes that `expected` holds.
static void check_file(void)
{
    check_file_range(0, FILE_LEN);
}

// Writes `value` at `offset` of a mapping of the test file, and expects the file to hold it.
static void write_byte(unsigned char *map, size_t offset, unsigned char value)
{
    map[offset] = value;
    expected[offset] = value;
}

// Waits for a child to exit with status zero.
static void wait_child(pid_t pid)
{
    int status = 0;
    assert(waitpid(pid, &status, 0) == pid);
    assert(WIFEXITED(status) && WEXITSTATUS(status) == 0);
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

// Tests that msync() writes the changes of a shared mapping to the file, but not those past the end
// of the file, and that another mapping of the file writes back only the bytes that it changes.
static void test_msync(void)
{
    unsigned char *map = map_file(PROT_READ | PROT_WRITE, O_RDWR);
    unsigned char *other = map_file(PROT_READ | PROT_WRITE, O_RDWR);
    write_byte(map, 10, 'a');
    write_byte(map, 2 * PAGE_LEN + 20, 'b');
    map[FILE_LEN] = 'c';
    assert(msync(map, FILE_PAGES_LEN, MS_SYNC) == 0);
    check_file();

    write_byte(other, 11, 'd');
    assert(msync(other, PAGE_LEN, MS_ASYNC) == 0);
    check_file();
    assert(munmap(map, FILE_PAGES_LEN) == 0);
    assert(munmap(other, FILE_PAGES_LEN) == 0);
}

// Tests that munmap() and mremap() write the changes of the pages that they unmap to the file.
static void test_munmap(void)
{
    unsigned char *map = map_file(PROT_READ | PROT_WRITE, O_RDWR);
    write_byte(map, 0, 'e');
    write_byte(map, PAGE_LEN, 'f');
    write_byte(map, 2 * PAGE_LEN, 'g');
    assert(munmap(map + 2 * PAGE_LEN, PAGE_LEN) == 0);
    check_file_range(2 * PAGE_LEN, PAGE_LEN);
    assert(mremap(map, 2 * PAGE_LEN, PAGE_LEN, 0) == map);
    check_file_range(PAGE_LEN, PAGE_LEN);
    assert(map[0] == 'e');
    assert(munmap(map, PAGE_LEN) == 0);
    assert(munmap(map + 3 * PAGE_LEN, PAGE_LEN) == 0);
    check_file();
}

// Tests that a shared mapping of a descriptor open for writing may be made writable, and that the
// changes of a page that cannot be read anymore are written back.
static void test_mprotect(void)
{
    unsigned char *map = map_file(PROT_READ, O_RDWR);
    assert(mprotect(map, FILE_PAGES_LEN, PROT_READ | PROT_WRITE) == 0);
    write_byte(map, PAGE_LEN + 5, 'm');
    assert(mprotect(map + PAGE_LEN, PAGE_LEN, PROT_NONE) == 0);
    assert(msync(map, FILE_PAGES_LEN, MS_SYNC) == 0);
    check_file();
    assert(munmap(map, FILE_PAGES_LEN) == 0);
}

// Tests that the changes of a shared mapping reach the file when the process exits.
static void test_exit(void)
{
    pid_t pid = fork();
    assert(pid != -1);
    if (pid == 0) {
        map_file(PROT_READ | PROT_WRITE, O_RDWR)[PAGE_LEN + 1] = 'h';
        exit(0);
    }

    wait_child(pid);
    expected[PAGE_LEN + 1] = 'h';
    check_file();
}

// Tests that the changes of a shared mapping reach the file when the process exits with its last
// thread, which calls pthread_exit().
static void test_thread_exit(void)
{
    pid_t pid = fork();
    assert(pid != -1);
    if (pid == 0) {
        map_file(PROT_READ | PROT_WRITE, O_RDWR)[PAGE_LEN + 2] = 'n';
        pthread_exit(NULL);
    }

    int status = 0;
    assert(waitpid(pid, &status, 0) == pid);
    expected[PAGE_LEN + 2] = 'n';
    check_file();
}

// Tests that the parent and the child of fork() each write back the bytes that they change in a
// shared mapping, and that the child does not write back those that the parent changed.
static void test_fork(void)
{
    unsigned char *map = map_file(PROT_READ | PROT_WRITE, O_RDWR);
    write_byte(map, 0, 'i');
    write_byte(map, 2 * PAGE_LEN + 2, 'j');
    int fds[2];
    assert(pipe(fds) == 0);
    pid_t pid = fork();
    assert(pid != -1);
    if (pid == 0) {
        char byte = 0;
        assert(read(fds[0], &byte, 1) == 1);
        map[1] = 'k';
        assert(msync(map, PAGE_LEN, MS_SYNC) == 0);
        exit(0);
    }

    // The child exits after the parent wrote back a page that it had changed before fork().
    write_byte(map, 0, 'l');
    assert(msync(map, PAGE_LEN, MS_SYNC) == 0);
    assert(write(fds[1], "x", 1) == 1);
    wait_child(pid);
    expected[1] = 'k';
    check_file_range(0, 2 * PAGE_LEN);
    assert(munmap(map, FILE_PAGES_LEN) == 0);
    check_file();
    assert(close(fds[0]) == 0);
    assert(close(fds[1]) == 0);
}

// Tests that a shared mapping writes back through an internal descriptor, close-on-exec, which the
// program can neither replace nor take, and which the mapping releases once it is unmapped, and
// that the descriptors that the program makes meanwhile, with dup2() onto the one from which the
// mapping took its duplicate before, and with dup(), which returns the lowest free one, are left
// alone.
static void test_descriptors(void)
{
    int other = open(OTHER_NAME, O_CREAT | O_TRUNC | O_RDWR, S_IRUSR | S_IWUSR);
    assert(other != -1);
    int low = dup(other);
    assert(low != -1);
    assert(close(low) == 0);
    unsigned char *map = map_file(PROT_READ | PROT_WRITE, O_RDWR);
    assert(fcntl(INTERNAL_MIN_FD, F_GETFD) == FD_CLOEXEC);
    errno = 0;
    assert((dup2(other, INTERNAL_MIN_FD) == -1) && (errno == EBADF));
    assert(dup2(other, FORMER_SHARED_FD) == FORMER_SHARED_FD);
    assert(dup(other) == low);
    write_byte(map, 3, 'o');
    assert(munmap(map, FILE_PAGES_LEN) == 0);
    check_file();
    errno = 0;
    assert((fcntl(INTERNAL_MIN_FD, F_GETFD) == -1) && (errno == EBADF));

    struct stat st;
    assert((fstat(FORMER_SHARED_FD, &st) == 0) && (st.st_size == 0));
    assert((fstat(low, &st) == 0) && (st.st_size == 0));
    assert(close(FORMER_SHARED_FD) == 0);
    assert(close(low) == 0);
    assert(close(other) == 0);
    assert(unlink(OTHER_NAME) == 0);
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

// Tests whether mmap() maps files shared, and writes their changes back to the files.
void test_mmap_shared(void)
{
    fprintf(stderr, "testing mmap() of shared file mappings ... ");

    create_file();
    test_read_only();
    test_msync();
    test_munmap();
    test_mprotect();
    test_exit();
    test_thread_exit();
    test_fork();
    test_descriptors();
    assert(unlink(FILE_NAME) == 0);

    fprintf(stderr, "passed\n");
}
