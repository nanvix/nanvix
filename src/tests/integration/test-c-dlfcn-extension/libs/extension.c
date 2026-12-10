/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

/*
 * libextension.so - a C extension that records DT_NEEDED on libc.so and libm.so.
 *
 * Like a Python C extension built against the shipped sysroot, it is linked
 * against the real shared libraries (`-l:libc.so -l:libm.so`), so every libc and
 * libm function it calls is an undefined symbol that the loader binds when the
 * statically linked host dlopen()s it. A symbol that would bind to libc.so binds
 * to the host executable's own definition when the executable exports one, so
 * malloc() and free() below are the host's and memory crosses the boundary in
 * both directions. The math functions bind to libm.so, which exports them.
 */

#include <locale.h>
#include <math.h>
#include <stddef.h>
#include <stdlib.h>

/* Returns the address that the loader bound this library's malloc() to. */
void *extension_malloc_address(void)
{
    return ((void *)malloc);
}

/* Returns the address that the loader bound this library's free() to. */
void *extension_free_address(void)
{
    return ((void *)free);
}

/* Allocates `size` bytes with malloc() and fills them with `byte`. */
unsigned char *extension_alloc(size_t size, unsigned char byte)
{
    unsigned char *buffer = malloc(size);

    if (buffer != NULL) {
        for (size_t i = 0; i < size; i++) {
            buffer[i] = byte;
        }
    }

    return (buffer);
}

/*
 * Counts the bytes of `buffer` that differ from `byte`, then releases the
 * buffer with free().
 */
int extension_release(unsigned char *buffer, size_t size, unsigned char byte)
{
    int mismatches = 0;

    for (size_t i = 0; i < size; i++) {
        if (buffer[i] != byte) {
            mismatches++;
        }
    }
    free(buffer);

    return (mismatches);
}

/*
 * Calls ceil(), floor(), sqrt() and fmod() on `x`, which the host sets to 6.25
 * so that every result is exact. Returns a bit mask of the functions that
 * returned a wrong value.
 */
int extension_math(double x)
{
    int failures = 0;

    if (ceil(x) != 7.0) {
        failures |= 1;
    }
    if (floor(x) != 6.0) {
        failures |= 2;
    }
    if (sqrt(x) != 2.5) {
        failures |= 4;
    }
    if (fmod(x, 2.0) != 0.25) {
        failures |= 8;
    }

    return (failures);
}

/* Creates a C locale object with newlocale() and releases it with freelocale(). */
int extension_locale(void)
{
    locale_t locale = newlocale(LC_ALL_MASK, "C", (locale_t)0);

    if (locale == (locale_t)0) {
        return (-1);
    }
    freelocale(locale);

    return (0);
}

/* Three-way comparison of two ints, for bsearch(). */
static int compare_ints(const void *a, const void *b)
{
    int lhs = *(const int *)a;
    int rhs = *(const int *)b;

    return ((lhs > rhs) - (lhs < rhs));
}

/* Returns the index of `key` in a sorted table, found with bsearch(), or -1. */
int extension_bsearch(int key)
{
    static const int primes[] = {2, 3, 5, 7, 11, 13, 17, 19};
    const int *hit = bsearch(&key,
                             primes,
                             sizeof(primes) / sizeof(primes[0]),
                             sizeof(primes[0]),
                             compare_ints);

    return ((hit != NULL) ? (int)(hit - primes) : -1);
}
