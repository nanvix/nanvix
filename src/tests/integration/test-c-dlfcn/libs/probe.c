/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

/*
 * Relocation probe, linked into libmul-high.so, whose lowest loadable segment is linked at
 * 0x10000000 (see build/make/dlfcn-test-libs.mk).
 *
 * `relocation_probe` holds the address of `anchor` minus RELOCATION_PROBE_OFFSET. `anchor` is local,
 * so the linker emits a relative relocation for `relocation_probe`, whose addend is the link-time
 * value of the probe: just above 2 GiB, an in-place addend with the sign bit set, on i386, and about
 * -2 GiB, a negative explicit addend, on x86-64. The loader must add it to the load bias of the
 * library with wrapping arithmetic. test-c-dlfcn checks the relocated value against the address of
 * `anchor`.
 */

#include <stdint.h>

/**
 * @brief Distance between `anchor` and the address that `relocation_probe` holds. It must match the
 * one in main.c.
 */
#define RELOCATION_PROBE_OFFSET 0x90000000u

/** @brief Anchor object of the probe. */
static char anchor;

/** @brief Address of `anchor` minus RELOCATION_PROBE_OFFSET, which a relative relocation sets. */
const uintptr_t relocation_probe = (uintptr_t)&anchor - RELOCATION_PROBE_OFFSET;

/** @brief Returns the address of `anchor`, which the code computes relative to itself. */
char *relocation_probe_anchor(void)
{
    return (&anchor);
}
