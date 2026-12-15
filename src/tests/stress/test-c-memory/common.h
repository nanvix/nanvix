/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

#ifndef _COMMON_H_
#define _COMMON_H_

// Tests whether we can map and unmap memory using `mmap()` and `munmap()`.
extern void test_mmap_munmap(void);

// Tests whether `munmap()` releases memory, so that later calls to `mmap()` can reuse it.
extern void test_mmap_munmap_reclaim(void);

// Tests whether `munmap()` releases the addresses of a mapping, so that later calls to `mmap()` can
// reuse them.
extern void test_munmap_release(void);

// Tests whether `munmap()` of part of a mapping releases the addresses of that part, and only them.
extern void test_munmap_release_partial(void);

// Tests whether threads can map and unmap memory concurrently, while they reuse the addresses that
// the others release.
extern void test_munmap_release_concurrent(void);

// Tests whether `munmap()` unmaps part of a mapping, or several mappings, and nothing else.
extern void test_munmap_partial(void);

// Tests whether `mprotect()` changes the protection of part of a mapping, or of several mappings,
// and of nothing else.
extern void test_mprotect_partial(void);

// Tests whether `mremap()` shrinks and grows a mapping in place, or moves it, and rejects what it
// cannot resize, leaving mappings unchanged.
extern void test_mremap(void);

// Tests whether shared anonymous mappings stay shared across `fork()`, `mprotect()`, `munmap()`,
// and kernel writes, and whether `mremap()` shrinks them but does not grow them.
extern void test_mmap_shared(void);

// Tests whether we can advise the system about the use of mapped memory with `madvise()`.
extern void test_madvise(void);

// Tests whether we can lock and unlock ranges of mapped memory with `mlock()` and `munlock()`.
extern void test_mlock_munlock(void);

// Tests whether we can lock and unlock the whole address space with `mlockall()` and
// `munlockall()`.
extern void test_mlockall_munlockall(void);

// Tests whether we can allocate and free memory using `malloc()` and `free()`.
extern void test_malloc_free(void);

// Tests whether we can allocate and free aligned memory using `aligned_alloc()` and `free()`.
extern void test_aligned_alloc_free(void);

// Tests whether we can query the usable size of allocated blocks using `malloc_usable_size()`.
extern void test_malloc_usable_size(void);

// Stresses the heap allocator with alloc/free cycles under fragmentation pressure.
extern void test_heap_reclaim(void);

// Tests the allocator by attempting to consume the maximum allowed heap capacity.
extern void test_heap_max_capacity(void);

// Exercises the heap shrink path through bulk-free, shrink-to-minimum, anchor-pinned,
// repeated cycles, and small-heap scenarios.
extern void test_heap_shrink(void);

// Tests realloc growth, shrink, NULL-ptr, data preservation, and alignment boundary sizes.
extern void test_realloc(void);

#endif
