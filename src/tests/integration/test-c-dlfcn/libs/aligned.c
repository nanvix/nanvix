/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

/*
 * Object aligned to 64 KiB, linked into libmul-aligned.so, whose loadable segments are aligned to
 * 64 KiB too (see build/make/dlfcn-test-libs.mk). The loader must load the library at an address
 * that keeps the object aligned, which test-c-dlfcn checks.
 */

/**
 * @brief Alignment of `aligned_object`, which is larger than a page. It must match the one in
 * main.c.
 */
#define ALIGNED_OBJECT_ALIGNMENT 0x10000

/** @brief Object aligned to ALIGNED_OBJECT_ALIGNMENT. */
__attribute__((aligned(ALIGNED_OBJECT_ALIGNMENT))) int aligned_object = 1;
