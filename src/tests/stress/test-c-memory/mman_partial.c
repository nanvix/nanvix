/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

//==================================================================================================
// Imports
//==================================================================================================

#include <assert.h>
#include <errno.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/wait.h>
#include <unistd.h>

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

// Returns the value that fills a page of a test mapping, so that pages differ.
static unsigned char page_value(size_t page)
{
    return ((unsigned char)(0xA0u + page));
}

// Maps pages of anonymous memory that can be read and written, and fills each page with its value.
static unsigned char *map_pages(size_t npages)
{
    unsigned char *ptr = mmap(
        NULL, npages * page_size(), PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    assert(ptr != MAP_FAILED);
    for (size_t page = 0; page < npages; ++page) {
        memset(ptr + page * page_size(), page_value(page), page_size());
    }
    return (ptr);
}

// Asserts that a page of a test mapping still holds its value.
static void assert_page_intact(const unsigned char *ptr, size_t page)
{
    const unsigned char *base = ptr + page * page_size();
    for (size_t i = 0; i < page_size(); ++i) {
        assert(base[i] == page_value(page));
    }
}

// Asserts that a page of a test mapping still holds its value and can still be written. A write to
// a page that cannot be written kills the test.
static void assert_page_writable(unsigned char *ptr, size_t page)
{
    assert_page_intact(ptr, page);
    memset(ptr + page * page_size(), page_value(page), page_size());
}

// Tells whether reading or writing a byte faults. The access runs in a child process, so that the
// fault kills the child instead of the test.
static bool access_faults(volatile unsigned char *addr, bool write)
{
    pid_t pid = fork();
    assert(pid >= 0);
    if (pid == 0) {
        if (write) {
            *addr = 0;
        } else {
            (void)*addr;
        }
        _exit(0);
    }

    int status = 0;
    assert(waitpid(pid, &status, 0) == pid);

    // Nanvix reaps a process that a fault kills as if it exited with status EINTR.
    return (WIFSIGNALED(status) || (WIFEXITED(status) && (WEXITSTATUS(status) == EINTR)));
}

// Asserts that every byte of a page of a test mapping is zero.
static void assert_page_zeroed(const unsigned char *ptr, size_t page)
{
    const unsigned char *base = ptr + page * page_size();
    for (size_t i = 0; i < page_size(); ++i) {
        assert(base[i] == 0);
    }
}

// Asserts that a call to `mremap()` fails with an error number.
static void assert_mremap_fails(void *old_address, size_t old_size, size_t new_size, int flags,
                                int error)
{
    errno = 0;
    assert(mremap(old_address, old_size, new_size, flags) == MAP_FAILED);
    assert(errno == error);
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

// Tests whether `munmap()` unmaps part of a mapping, or several mappings, and nothing else.
void test_munmap_partial(void)
{
    fprintf(stderr, "testing munmap() with part of a mapping ... ");

    const size_t psize = page_size();

    // Unmapping the middle of a mapping leaves a hole between the head and the tail, which keep
    // their contents and protection.
    {
        unsigned char *ptr = map_pages(4);
        assert(munmap(ptr + psize, 2 * psize) == 0);
        assert_page_writable(ptr, 0);
        assert_page_writable(ptr, 3);
        assert(access_faults(ptr + psize, false));
        assert(access_faults(ptr + 3 * psize - 1, false));

        // Unmapping the hole again has no effect, and a range may span the hole.
        assert(munmap(ptr + psize, 2 * psize) == 0);
        assert_page_writable(ptr, 0);
        assert(munmap(ptr, 4 * psize) == 0);
        assert(access_faults(ptr, false));
        assert(access_faults(ptr + 3 * psize, false));
    }

    // Unmapping the start of a mapping unmaps every page that the range touches.
    {
        unsigned char *ptr = map_pages(2);
        assert(munmap(ptr, psize - 1) == 0);
        assert_page_writable(ptr, 1);
        assert(access_faults(ptr, false));
        assert(munmap(ptr + psize, psize) == 0);
    }

    // Unmapping the end of a mapping keeps its start.
    {
        unsigned char *ptr = map_pages(2);
        assert(munmap(ptr + psize, psize) == 0);
        assert_page_writable(ptr, 0);
        assert(access_faults(ptr + psize, false));
        assert(munmap(ptr, psize) == 0);
    }

    // A range may span several mappings. Protecting the middle of a mapping splits it in three.
    {
        unsigned char *ptr = map_pages(6);
        assert(mprotect(ptr + 2 * psize, 2 * psize, PROT_READ) == 0);
        assert(munmap(ptr + psize, 4 * psize) == 0);
        assert_page_writable(ptr, 0);
        assert_page_writable(ptr, 5);
        assert(access_faults(ptr + psize, false));
        assert(access_faults(ptr + 5 * psize - 1, false));
        assert(munmap(ptr, 6 * psize) == 0);
    }

    fprintf(stderr, "passed\n");
}

// Tests whether `mprotect()` changes the protection of part of a mapping, or of several mappings,
// and of nothing else.
void test_mprotect_partial(void)
{
    fprintf(stderr, "testing mprotect() with part of a mapping ... ");

    const size_t psize = page_size();

    // Protecting the middle of a mapping keeps the head and the tail writable.
    {
        unsigned char *ptr = map_pages(3);
        assert(mprotect(ptr + psize, psize, PROT_READ) == 0);
        assert_page_writable(ptr, 0);
        assert_page_writable(ptr, 2);
        assert_page_intact(ptr, 1);
        assert(access_faults(ptr + psize, true));

        // A range may span several mappings.
        assert(mprotect(ptr, 3 * psize, PROT_READ | PROT_WRITE) == 0);
        assert_page_writable(ptr, 1);
        assert(munmap(ptr, 3 * psize) == 0);
    }

    // Protecting the start of a mapping protects every page that the range touches.
    {
        unsigned char *ptr = map_pages(2);
        assert(mprotect(ptr, 1, PROT_READ) == 0);
        assert_page_writable(ptr, 1);
        assert(access_faults(ptr + psize - 1, true));
        assert(munmap(ptr, 2 * psize) == 0);
    }

    // Protecting the end of a mapping keeps its start writable.
    {
        unsigned char *ptr = map_pages(2);
        assert(mprotect(ptr + psize, psize, PROT_READ) == 0);
        assert_page_writable(ptr, 0);
        assert(access_faults(ptr + psize, true));
        assert(munmap(ptr, 2 * psize) == 0);
    }

    // A range that contains unmapped pages is rejected, and Nanvix checks the whole range before
    // changing any protection, so the mapped pages stay writable.
    {
        unsigned char *ptr = map_pages(3);
        assert(munmap(ptr + psize, psize) == 0);
        errno = 0;
        assert(mprotect(ptr, 3 * psize, PROT_READ) == -1);
        assert(errno == ENOMEM);
        assert_page_writable(ptr, 0);
        assert_page_writable(ptr, 2);
        assert(munmap(ptr, 3 * psize) == 0);
    }

    fprintf(stderr, "passed\n");
}

// Tests whether `mremap()` shrinks and grows a mapping in place, or moves it, and rejects what it
// cannot resize, leaving mappings unchanged.
void test_mremap(void)
{
    fprintf(stderr, "testing mremap() ... ");

    const size_t psize = page_size();

    // Shrinking a mapping unmaps its pages past the new size and keeps the others. Growing it back
    // maps zeroed pages in place, because the pages that it unmapped are free.
    {
        unsigned char *ptr = map_pages(4);
        assert(mremap(ptr, 4 * psize, 2 * psize, 0) == ptr);
        assert_page_writable(ptr, 1);
        assert(access_faults(ptr + 2 * psize, false));
        assert(access_faults(ptr + 4 * psize - 1, false));
        assert(mremap(ptr, 2 * psize, 4 * psize, 0) == ptr);
        assert_page_writable(ptr, 0);
        assert_page_zeroed(ptr, 2);
        assert_page_zeroed(ptr, 3);
        memset(ptr + 2 * psize, 0, 2 * psize);
        assert(munmap(ptr, 4 * psize) == 0);
    }

    // Growing a mapping in place gives the new pages the protection of its last page. Sizes are
    // rounded up to whole pages, so resizing to the same number of pages changes nothing.
    {
        unsigned char *ptr = map_pages(3);
        assert(mprotect(ptr + psize, psize, PROT_READ) == 0);
        assert(mremap(ptr, 3 * psize, 2 * psize - 1, 0) == ptr);
        assert(mremap(ptr, 2 * psize, 3 * psize, 0) == ptr);
        assert(mremap(ptr, 3 * psize - 1, 3 * psize, MREMAP_MAYMOVE) == ptr);
        assert_page_writable(ptr, 0);
        assert_page_intact(ptr, 1);
        assert_page_zeroed(ptr, 2);
        assert(access_faults(ptr + 2 * psize, true));
        assert(mprotect(ptr + 2 * psize, psize, PROT_READ | PROT_WRITE) == 0);
        memset(ptr + 2 * psize, 0, psize);
        assert(munmap(ptr, 3 * psize) == 0);
    }

    // A range that ends inside a mapping cannot grow in place, so it moves. Its pages keep their
    // contents and protection, the pages that grew are zeroed, with the protection of its last
    // page, and its old pages are unmapped. The rest of the mapping stays in place.
    {
        unsigned char *ptr = map_pages(4);
        assert(mprotect(ptr + psize, psize, PROT_READ) == 0);
        unsigned char *moved = mremap(ptr, 3 * psize, 5 * psize, MREMAP_MAYMOVE);
        assert((moved != MAP_FAILED) && (moved != ptr));
        assert_page_writable(moved, 0);
        assert_page_intact(moved, 1);
        assert(access_faults(moved + psize, true));
        assert_page_writable(moved, 2);
        assert_page_zeroed(moved, 3);
        assert_page_zeroed(moved, 4);
        memset(moved + 3 * psize, 0, 2 * psize);
        assert(access_faults(ptr, false));
        assert(access_faults(ptr + 3 * psize - 1, false));
        assert_page_writable(ptr, 3);
        assert(munmap(moved, 5 * psize) == 0);
        assert(munmap(ptr + 3 * psize, psize) == 0);
    }

    // A mapping that cannot be accessed keeps its contents and protection when it moves.
    {
        unsigned char *ptr = map_pages(2);
        assert(mprotect(ptr, psize, PROT_NONE) == 0);
        unsigned char *moved = mremap(ptr, psize, 2 * psize, MREMAP_MAYMOVE);
        assert((moved != MAP_FAILED) && (moved != ptr));
        assert(access_faults(moved, true));
        assert(access_faults(moved + psize, true));
        assert(mprotect(moved, 2 * psize, PROT_READ) == 0);
        assert_page_intact(moved, 0);
        assert_page_zeroed(moved, 1);
        assert(munmap(moved, 2 * psize) == 0);
        assert(munmap(ptr + psize, psize) == 0);
    }

    // Growing a range that ends inside a mapping without moving it, misaligned addresses, sizes of
    // zero, unsupported flags, and ranges with pages that `mmap()` did not map, or that are
    // unmapped, are rejected.
    {
        unsigned char *ptr = map_pages(3);
        assert_mremap_fails(ptr, psize, 2 * psize, 0, ENOMEM);
        assert_mremap_fails(ptr + 1, psize, 2 * psize, MREMAP_MAYMOVE, EINVAL);
        assert_mremap_fails(ptr, 0, psize, MREMAP_MAYMOVE, EINVAL);
        assert_mremap_fails(ptr, psize, 0, MREMAP_MAYMOVE, EINVAL);
        assert_mremap_fails(ptr, psize, 2 * psize, MREMAP_MAYMOVE | MREMAP_DONTUNMAP, EINVAL);
        assert_mremap_fails(ptr, psize, 2 * psize, MREMAP_MAYMOVE | 0x8, EINVAL);
        errno = 0;
        void *fixed = mremap(ptr, psize, psize, MREMAP_MAYMOVE | MREMAP_FIXED, ptr + 4 * psize);
        assert((fixed == MAP_FAILED) && (errno == EINVAL));

        void *heap = aligned_alloc(psize, psize);
        assert(heap != NULL);
        assert_mremap_fails(heap, psize, 2 * psize, MREMAP_MAYMOVE, EFAULT);
        free(heap);
        assert(munmap(ptr + psize, psize) == 0);
        assert_mremap_fails(ptr, 3 * psize, 4 * psize, MREMAP_MAYMOVE, EFAULT);
        assert_mremap_fails(ptr + psize, psize, psize, MREMAP_MAYMOVE, EFAULT);
        assert_page_writable(ptr, 0);
        assert_page_writable(ptr, 2);
        assert(munmap(ptr, 3 * psize) == 0);
    }

    fprintf(stderr, "passed\n");
}
