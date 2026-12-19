/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

//==================================================================================================
// Imports
//==================================================================================================

#include <assert.h>
#include <errno.h>
#include <stddef.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <unistd.h>

//==================================================================================================
// Constants
//==================================================================================================

// Number of pages of the shared mapping of the test.
#define SHARED_PAGES 4

// Number of bytes that the kernel writes to the shared mapping of the test.
#define PIPE_BYTES 64

//==================================================================================================
// Private Functions
//==================================================================================================

// Returns the page size of the system.
static size_t page_size(void)
{
    long size = sysconf(_SC_PAGE_SIZE);
    assert(size > 0);
    return ((size_t)size);
}

// Asserts that every byte of a range holds a value.
static void assert_bytes(const unsigned char *ptr, size_t length, unsigned char value)
{
    for (size_t i = 0; i < length; ++i) {
        assert(ptr[i] == value);
    }
}

// Waits for a child process, and asserts that it exited with status zero. A failed assertion in the
// child aborts it, so that it does not.
static void wait_child(pid_t pid)
{
    int status = 0;
    assert(waitpid(pid, &status, 0) == pid);
    assert(WIFEXITED(status) && (WEXITSTATUS(status) == 0));
}

// Forks a child that fills a range with a value and exits.
static void fill_in_child(unsigned char *ptr, size_t length, unsigned char value)
{
    pid_t pid = fork();
    assert(pid >= 0);
    if (pid == 0) {
        memset(ptr, value, length);
        _exit(0);
    }
    wait_child(pid);
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

// Tests whether `mmap()` maps anonymous memory shared with `MAP_SHARED`: the parent and the children
// of `fork()` see each other's writes, also after `mprotect()`, after a partial `munmap()`, and when
// the kernel writes the memory, while private mappings stay private. `mremap()` shrinks such a
// mapping and keeps it shared, but cannot grow it.
void test_mmap_shared(void)
{
    fprintf(stderr, "testing mmap() with shared anonymous memory ... ");

    const size_t psize = page_size();
    const size_t size = SHARED_PAGES * psize;
    unsigned char *shared =
        mmap(NULL, size, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    assert(shared != MAP_FAILED);
    unsigned char *private =
        mmap(NULL, psize, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    assert(private != MAP_FAILED);

    // The shared mapping is zeroed, and the child sees what the parent wrote before `fork()`.
    assert_bytes(shared, size, 0);
    memset(shared, 0x11, size);
    memset(private, 0x11, psize);

    int fds[2];
    assert(pipe(fds) == 0);
    pid_t pid = fork();
    assert(pid >= 0);
    if (pid == 0) {
        assert_bytes(shared, size, 0x11);
        assert_bytes(private, psize, 0x11);

        // The parent sees the writes to the first page, but not those to the private mapping.
        memset(shared, 0x22, psize);
        memset(private, 0x22, psize);

        // The second page stays shared when its protection changes while the parent maps it.
        assert(mprotect(shared + psize, psize, PROT_READ) == 0);
        assert(mprotect(shared + psize, psize, PROT_READ | PROT_WRITE) == 0);
        memset(shared + psize, 0x33, psize);

        // The kernel writes the third page, as `read()` delivers the bytes of a pipe to it.
        unsigned char bytes[PIPE_BYTES];
        memset(bytes, 0x44, sizeof(bytes));
        assert(write(fds[1], bytes, sizeof(bytes)) == (ssize_t)sizeof(bytes));
        for (size_t got = 0; got < sizeof(bytes);) {
            ssize_t n = read(fds[0], shared + 2 * psize + got, sizeof(bytes) - got);
            assert(n > 0);
            got += (size_t)n;
        }

        // Unmapping the last page in the child leaves it mapped in the parent.
        assert(munmap(shared + 3 * psize, psize) == 0);
        _exit(0);
    }
    wait_child(pid);
    assert(close(fds[0]) == 0);
    assert(close(fds[1]) == 0);

    assert_bytes(shared, psize, 0x22);
    assert_bytes(private, psize, 0x11);
    assert_bytes(shared + psize, psize, 0x33);
    assert_bytes(shared + 2 * psize, PIPE_BYTES, 0x44);
    assert_bytes(shared + 2 * psize + PIPE_BYTES, psize - PIPE_BYTES, 0x11);
    assert_bytes(shared + 3 * psize, psize, 0x11);

    // Siblings share the mapping too: the second child sees the write of the first one.
    fill_in_child(shared + 3 * psize, psize, 0x55);
    pid = fork();
    assert(pid >= 0);
    if (pid == 0) {
        assert_bytes(shared + 3 * psize, psize, 0x55);
        memset(shared + 3 * psize, 0x66, psize);
        _exit(0);
    }
    wait_child(pid);
    assert_bytes(shared + 3 * psize, psize, 0x66);

    // `mremap()` cannot grow the mapping, which it leaves as it is, but it can shrink it.
    errno = 0;
    assert(mremap(shared, size, size + psize, 0) == MAP_FAILED);
    assert(errno == EINVAL);
    errno = 0;
    assert(mremap(shared, size, size + psize, MREMAP_MAYMOVE) == MAP_FAILED);
    assert(errno == EINVAL);
    assert(mremap(shared, size, size - psize, 0) == shared);
    fill_in_child(shared, size - psize, 0x77);
    assert_bytes(shared, size - psize, 0x77);

    assert(munmap(shared, size - psize) == 0);
    assert(munmap(private, psize) == 0);

    fprintf(stderr, "passed\n");
}
