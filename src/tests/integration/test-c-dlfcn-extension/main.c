/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

/*
 * dlfcn-extension-c: a statically linked host dlopen()s a C extension that
 * records DT_NEEDED on the shipped libc.so and libm.so.
 *
 * The host links libc.a statically, like every Nanvix executable, and is linked
 * PIE + --export-dynamic so that its own libc definitions are in its `.dynsym`
 * (see the build wiring). libextension.so (libs/extension.c) is linked against
 * libc.so and libm.so, so dlopen("libextension.so") loads both from the
 * loader's default lib/ search path as part of the extension's load group.
 *
 * libc.so carries a second copy of the C library whose state (heap, stdio,
 * errno, ...) is set up only by the executable's start-of-day code. The loader
 * therefore binds a symbol that resolves to libc.so to the executable's own
 * definition when the executable exports one, so the extension shares the
 * host's libc state:
 *   - Test 1: the extension's malloc() and free() ARE the host's.
 *   - Tests 2-3: memory allocated on one side of the boundary is freed on the
 *     other side.
 *   - Test 4: the same holds for the relocations of libc.so itself: the
 *     strdup() of libc.so allocates its copy with the host's malloc(), so the
 *     host can free it.
 * The extension also calls the functions that C extensions typically import:
 *   - Test 5: ceil(), floor(), sqrt() and fmod() from libm.so (the host does
 *     not link libm.a, so only libm.so can provide them);
 *   - Test 6: newlocale() and freelocale();
 *   - Test 7: bsearch().
 *
 * Pass/fail is signalled by the exit code (0 = pass), which nanvixd propagates;
 * the trailing "ok" write mirrors the other suites' magic marker.
 */

#include <dlfcn.h>
#include <stddef.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

/* Size of the buffers that cross the host/extension boundary. */
#define BUFFER_SIZE 64

/* Fill byte of a buffer allocated by the extension. */
#define EXTENSION_BYTE 0x5a

/* Fill byte of a buffer allocated by the host. */
#define HOST_BYTE 0xa5

/* Signatures of the extension's entry points. */
typedef void *(*address_fn)(void);
typedef unsigned char *(*alloc_fn)(size_t, unsigned char);
typedef int (*release_fn)(unsigned char *, size_t, unsigned char);
typedef int (*math_fn)(double);
typedef int (*locale_fn)(void);
typedef int (*bsearch_fn)(int);

/* Signature of strdup(). */
typedef char *(*strdup_fn)(const char *);

static int tests_passed = 0;
static int tests_failed = 0;

static void pass(const char *name)
{
    printf("  PASS: %s\n", name);
    fflush(stdout);
    tests_passed++;
}

static void fail(const char *name, const char *reason)
{
    /* dlerror() may return NULL (no diagnostic available); guard against
     * passing a NULL pointer to printf("%s"), which is undefined behavior. */
    printf("  FAIL: %s (%s)\n", name, reason != NULL ? reason : "no diagnostic available");
    fflush(stdout);
    tests_failed++;
}

/* Resolves an entry point of the extension, recording a failure if absent. */
static void *resolve(void *extension, const char *test, const char *symbol)
{
    void *address = dlsym(extension, symbol);

    if (address == NULL) {
        fail(test, dlerror());
    }

    return (address);
}

/*
 * Test 1: the extension's malloc() and free() references are bound to the
 * host's definitions rather than to libc.so's, whose heap is not initialized.
 */
static void test_shared_allocator(void *extension)
{
    const char *name = "extension binds malloc/free to the executable's definitions";
    address_fn malloc_address = NULL;
    address_fn free_address = NULL;

    *(void **)(&malloc_address) = resolve(extension, name, "extension_malloc_address");
    *(void **)(&free_address) = resolve(extension, name, "extension_free_address");
    if (malloc_address == NULL || free_address == NULL) {
        return;
    }

    if (malloc_address() != (void *)malloc || free_address() != (void *)free) {
        fail(name, "extension's malloc/free are not the executable's");
        return;
    }

    pass(name);
}

/* Test 2: memory allocated by the extension is released by the host. */
static void test_extension_alloc_host_free(void *extension)
{
    const char *name = "extension malloc() -> host free()";
    alloc_fn extension_alloc = NULL;

    *(void **)(&extension_alloc) = resolve(extension, name, "extension_alloc");
    if (extension_alloc == NULL) {
        return;
    }

    unsigned char *buffer = extension_alloc(BUFFER_SIZE, EXTENSION_BYTE);
    if (buffer == NULL) {
        fail(name, "extension malloc() returned NULL");
        return;
    }

    for (size_t i = 0; i < BUFFER_SIZE; i++) {
        if (buffer[i] != EXTENSION_BYTE) {
            free(buffer);
            fail(name, "host read unexpected contents");
            return;
        }
    }
    free(buffer);

    pass(name);
}

/* Test 3: memory allocated by the host is released by the extension. */
static void test_host_alloc_extension_free(void *extension)
{
    const char *name = "host malloc() -> extension free()";
    release_fn extension_release = NULL;

    *(void **)(&extension_release) = resolve(extension, name, "extension_release");
    if (extension_release == NULL) {
        return;
    }

    unsigned char *buffer = malloc(BUFFER_SIZE);
    if (buffer == NULL) {
        fail(name, "host malloc() returned NULL");
        return;
    }
    memset(buffer, HOST_BYTE, BUFFER_SIZE);

    if (extension_release(buffer, BUFFER_SIZE, HOST_BYTE) != 0) {
        fail(name, "extension read unexpected contents");
        return;
    }

    pass(name);
}

/*
 * Test 4: the relocations of libc.so itself bind to the host's definitions.
 * dlsym() on the extension's handle searches its load group, which the
 * extension's DT_NEEDED entries extend with libc.so, so it returns the strdup()
 * of libc.so. The malloc() call inside it must be bound to the host's malloc(),
 * rather than to the one of libc.so, whose heap is not initialized.
 */
static void test_libc_internal_allocation(void *extension)
{
    const char *name = "libc.so strdup() allocates from the host heap";
    strdup_fn libc_strdup = NULL;

    *(void **)(&libc_strdup) = resolve(extension, name, "strdup");
    if (libc_strdup == NULL) {
        return;
    }

    /* The host links its own strdup() from libc.a; this one must be libc.so's. */
    if ((void *)libc_strdup == (void *)strdup) {
        fail(name, "dlsym() returned the host's strdup()");
        return;
    }

    char *copy = libc_strdup("nanvix");
    if (copy == NULL) {
        fail(name, "libc.so strdup() returned NULL");
        return;
    }

    if (strcmp(copy, "nanvix") != 0) {
        free(copy);
        fail(name, "libc.so strdup() returned unexpected contents");
        return;
    }
    free(copy);

    pass(name);
}

/* Test 5: the extension's ceil/floor/sqrt/fmod calls bind to libm.so. */
static void test_math(void *extension)
{
    const char *name = "extension calls ceil/floor/sqrt/fmod from libm.so";
    math_fn extension_math = NULL;

    *(void **)(&extension_math) = resolve(extension, name, "extension_math");
    if (extension_math == NULL) {
        return;
    }

    if (extension_math(6.25) != 0) {
        fail(name, "a math function returned a wrong result");
        return;
    }

    pass(name);
}

/* Test 6: the extension creates and releases a locale object. */
static void test_locale(void *extension)
{
    const char *name = "extension calls newlocale/freelocale";
    locale_fn extension_locale = NULL;

    *(void **)(&extension_locale) = resolve(extension, name, "extension_locale");
    if (extension_locale == NULL) {
        return;
    }

    if (extension_locale() != 0) {
        fail(name, "newlocale() returned a null locale object");
        return;
    }

    pass(name);
}

/* Test 7: the extension searches a sorted table with bsearch(). */
static void test_bsearch(void *extension)
{
    const char *name = "extension calls bsearch";
    bsearch_fn extension_bsearch = NULL;

    *(void **)(&extension_bsearch) = resolve(extension, name, "extension_bsearch");
    if (extension_bsearch == NULL) {
        return;
    }

    /* 7 is the fourth prime of the table; 4 is not in it. */
    if (extension_bsearch(7) != 3 || extension_bsearch(4) != -1) {
        fail(name, "bsearch() returned a wrong element");
        return;
    }

    pass(name);
}

int main(int argc, const char *argv[])
{
    (void)argc;
    (void)argv;

    printf("=== dlfcn C extension with DT_NEEDED libc.so/libm.so tests ===\n");
    fflush(stdout);

    /*
     * Bare name: the loader finds lib/libextension.so through its default
     * search path, and then its DT_NEEDED libc.so and libm.so the same way.
     */
    void *extension = dlopen("libextension.so", RTLD_NOW);
    if (extension == NULL) {
        fail("dlopen(\"libextension.so\")", dlerror());
    } else {
        test_shared_allocator(extension);
        test_extension_alloc_host_free(extension);
        test_host_alloc_extension_free(extension);
        test_libc_internal_allocation(extension);
        test_math(extension);
        test_locale(extension);
        test_bsearch(extension);

        if (dlclose(extension) != 0) {
            fail("dlclose(extension)", dlerror());
        }
    }

    printf("\n%d passed, %d failed\n", tests_passed, tests_failed);
    fflush(stdout);

    if (tests_failed == 0) {
        const char *magic = "ok";
        write(STDOUT_FILENO, magic, 2);
    }

    return (tests_failed > 0 ? 1 : 0);
}
