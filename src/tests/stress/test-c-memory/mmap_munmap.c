/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

//==================================================================================================
// Imports
//==================================================================================================

#include <assert.h>
#include <errno.h>
#include <pthread.h>
#include <sched.h>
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
// default configuration.
#define RECLAIM_ROUNDS 32u

// Size of the region where `mmap()` places mappings (`USER_MMAP_SIZE`), which the heap and the
// stacks of threads share.
#define MMAP_REGION_SIZE (1792u * MB)

// Length of the mappings of the release tests.
#define RELEASE_LENGTH (16u * MB)

// Number of rounds of the release test. Together, they map four times as much memory as fits in the
// mmap region, so they run out of address space if `munmap()` does not release it.
#define RELEASE_ROUNDS (4u * (MMAP_REGION_SIZE / RELEASE_LENGTH))

// Number of rounds of the partial release test, which map twice as much memory as fits in the mmap
// region.
#define PARTIAL_RELEASE_ROUNDS (2u * (MMAP_REGION_SIZE / RELEASE_LENGTH))

// Number of threads of the concurrent release test.
#define CONCURRENT_THREADS 4u

// Number of rounds of each thread of the concurrent release test.
#define CONCURRENT_ROUNDS 256u

// Number of pages of the largest mapping of the concurrent release test.
#define CONCURRENT_MAX_PAGES 256u

//==================================================================================================
// Structures
//==================================================================================================

// Thread of the concurrent release test.
struct release_thread {
    // Number of the thread.
    unsigned int number;
    // Round in which the thread failed, if it did.
    unsigned int round;
    // Error number of the operation that failed, or zero if none did.
    int error;
};

//==================================================================================================
// Private Functions
//==================================================================================================

// Returns the page size of the system.
static size_t get_page_size(void)
{
    long size = sysconf(_SC_PAGE_SIZE);
    assert(size > 0);
    return ((size_t)size);
}

// Maps anonymous memory that can be read and written, and reports the error of a failed mapping.
static unsigned char *map_or_report(size_t length, unsigned int round)
{
    unsigned char *ptr =
        mmap(NULL, length, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (ptr == MAP_FAILED) {
        int error = errno;
        fprintf(stderr, "mmap() failed in round %u (errno=%d) ... ", round, error);
        errno = error;
    }
    return (ptr);
}

// Maps and unmaps memory of different lengths. It marks the first and last bytes of each mapping,
// and lets the other threads run before it checks them, so that a mapping that overlaps another
// one is caught. Runs in a thread of the concurrent release test.
static void *churn_mappings(void *argument)
{
    struct release_thread *thread = argument;
    const size_t psize = get_page_size();
    for (unsigned int round = 0; round < CONCURRENT_ROUNDS; ++round) {
        // Vary the length, so that the threads reuse the addresses of each other at other offsets.
        size_t pages = 1u + ((thread->number * 37u + round * 101u) % CONCURRENT_MAX_PAGES);
        size_t length = pages * psize;
        unsigned char mark = (unsigned char)(1u + ((thread->number + round) % 255u));
        volatile unsigned char *ptr = map_or_report(length, round);
        if (ptr == MAP_FAILED) {
            thread->error = errno;
            thread->round = round;
            return (NULL);
        }

        ptr[0] = mark;
        ptr[length - 1] = mark;
        (void)sched_yield();
        if ((ptr[0] != mark) || (ptr[length - 1] != mark)) {
            fprintf(stderr, "mapping overlaps another one in round %u ... ", round);
            thread->error = EFAULT;
            thread->round = round;
            return (NULL);
        }

        if (munmap((void *)ptr, length) != 0) {
            thread->error = errno;
            thread->round = round;
            return (NULL);
        }
    }
    return (NULL);
}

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

// Tests whether `munmap()` releases the addresses of a mapping, so that later calls to `mmap()` can
// reuse them. The rounds map four times as much memory as fits in the mmap region, so they run out
// of address space if `munmap()` does not release it.
void test_munmap_release(void)
{
    fprintf(stderr, "testing munmap() releases addresses ... ");

    for (unsigned int round = 0; round < RELEASE_ROUNDS; ++round) {
        unsigned char *ptr = map_or_report(RELEASE_LENGTH, round);
        assert(ptr != MAP_FAILED);
        assert(munmap(ptr, RELEASE_LENGTH) == 0);
    }

    fprintf(stderr, "passed\n");
}

// Tests whether `munmap()` of part of a mapping releases the addresses of that part, and only them.
// Each round maps memory while the first page of the previous round is still mapped, and then
// unmaps the rest of its own mapping. The rounds run out of address space if `munmap()` does not
// release the part of a mapping that it unmaps. If it released the rest of the mapping too, a round
// would get the address of a page that is still mapped, and mapping it would fail.
void test_munmap_release_partial(void)
{
    fprintf(stderr, "testing munmap() releases only the part of a mapping that it unmaps ... ");

    const size_t psize = get_page_size();
    unsigned char *previous = NULL;
    for (unsigned int round = 0; round < PARTIAL_RELEASE_ROUNDS; ++round) {
        unsigned char *ptr = map_or_report(RELEASE_LENGTH, round);
        assert(ptr != MAP_FAILED);
        ptr[0] = (unsigned char)round;
        assert(munmap(ptr + psize, RELEASE_LENGTH - psize) == 0);

        if (previous != NULL) {
            assert(previous[0] == (unsigned char)(round - 1));
            assert(munmap(previous, psize) == 0);
        }
        previous = ptr;
    }
    assert(munmap(previous, psize) == 0);

    fprintf(stderr, "passed\n");
}

// Tests whether threads can map and unmap memory concurrently, while they reuse the addresses that
// the others release. A page that `munmap()` has not unmapped yet must not be mapped again, which
// would fail with EBUSY.
void test_munmap_release_concurrent(void)
{
    fprintf(stderr, "testing concurrent mmap() and munmap() ... ");

    pthread_t threads[CONCURRENT_THREADS];
    struct release_thread release_threads[CONCURRENT_THREADS] = {0};
    for (unsigned int i = 0; i < CONCURRENT_THREADS; ++i) {
        release_threads[i].number = i;
        assert(pthread_create(&threads[i], NULL, churn_mappings, &release_threads[i]) == 0);
    }

    for (unsigned int i = 0; i < CONCURRENT_THREADS; ++i) {
        assert(pthread_join(threads[i], NULL) == 0);
    }

    for (unsigned int i = 0; i < CONCURRENT_THREADS; ++i) {
        if (release_threads[i].error != 0) {
            fprintf(stderr, "thread %u failed in round %u (errno=%d) ... ", i,
                    release_threads[i].round, release_threads[i].error);
        }
        assert(release_threads[i].error == 0);
    }

    fprintf(stderr, "passed\n");
}
