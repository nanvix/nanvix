/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

//==================================================================================================
// Imports
//==================================================================================================

#include <assert.h>
#include <stddef.h>
#include <stdio.h>
#include <sys/mman.h>
#include <unistd.h>

//==================================================================================================
// Constants
//==================================================================================================

// 1 MB.
#define MB (1024u * 1024u)

// Length of the region mapped in each round of the reclaim test.
#define RECLAIM_LENGTH (16u * MB)

// Number of rounds of the reclaim test. Together, they map 512 MB: twice the physical memory of the
// default configuration, but a fraction of the mmap region, whose addresses are never reused.
#define RECLAIM_ROUNDS 32u

//==================================================================================================
// Standalone Functions
//==================================================================================================

// Tests whether we can map and unmap memory using `mmap()` and `munmap()`.
void test_mmap_munmap(void)
{
    fprintf(stderr, "testing mmap() and munmap() with anonymous memory ... ");

    // Get the page size from the system.
    long page_size = sysconf(_SC_PAGE_SIZE);
    assert(page_size > 0);

    // Map a page of anonymous memory.
    void *ptr = mmap(NULL, page_size, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    assert(ptr != MAP_FAILED);

    // Attempt to write to the mapped memory.
    *((char *)ptr) = 'A';

    // Unmap the page.
    assert(munmap(ptr, page_size) == 0);

    fprintf(stderr, "passed\n");
}

// Tests whether `munmap()` releases memory, so that later calls to `mmap()` can reuse it. The rounds
// map more memory in total than the system has, so they run out of memory if `munmap()` leaks it.
void test_mmap_munmap_reclaim(void)
{
    fprintf(stderr, "testing munmap() reclaims memory ... ");

    // Get the page size from the system.
    long page_size = sysconf(_SC_PAGE_SIZE);
    assert(page_size > 0);

    for (size_t i = 0; i < RECLAIM_ROUNDS; ++i) {
        unsigned char *ptr =
            mmap(NULL, RECLAIM_LENGTH, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
        assert(ptr != MAP_FAILED);

        // Write to every page, so that the whole region is backed by memory.
        for (size_t offset = 0; offset < RECLAIM_LENGTH; offset += (size_t)page_size) {
            ptr[offset] = (unsigned char)i;
        }

        int ret = munmap(ptr, RECLAIM_LENGTH);
        assert(ret == 0);
    }

    fprintf(stderr, "passed\n");
}
