/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

/*
 * dlfcn-searchpath-c: Validate that the loader's DEFAULT library search path
 * resolves a BARE shared-library name (no '/'), locating the REAL Nanvix shared
 * libraries libc.so and libm.so shipped under lib/.
 *
 * This is the acceptance test for the runtime layout + default search path work
 * (issue #2775). Unlike dlfcn-c (which dlopen()s an EXPLICIT relative path,
 * "lib/libmul.so", that bypasses the search path) and dlfcn-startup-c (which
 * links the executable against libc.so/libm.so via DT_NEEDED and lets the
 * crt0 startup loader auto-load them), this suite calls dlopen() at run time
 * with the BARE names "libc.so" and "libm.so". With no path separator,
 * syscall::dlfcn::resolve_library_path() must search the default
 * LIBRARY_SEARCH_PATHS ("lib/") and find lib/libc.so and lib/libm.so.
 * dlopen("libm.so") additionally exercises the default search path
 * transitively: libm.so carries a DT_NEEDED on libc.so (its allocator / mem*
 * surface), which the loader resolves through the same "lib/" search path and
 * consolidates onto the libc.so instance opened below.
 *
 * The UserVM has no shared rootfs, so each suite ships the libraries it needs in
 * its own per-suite RAMFS (handed to nanvixd via -ramfs), staged under lib/. The
 * loader finds them through the default lib/ search path exercised here.
 *
 * The suite is linked PIE + --export-dynamic (see the build wiring): libc.so
 * carries an UNDEFINED `__nanvix_main` (the app entry symbol, normally supplied
 * by the main executable), which the RTLD_NOW relocation of dlopen("libc.so")
 * resolves from this executable's exported global symbol scope.
 *
 * The suite also checks that libm.so EXPORTS the math functions that Rust's
 * compiler_builtins duplicates as weak, hidden symbols (ceil, floor, sqrt, fmod,
 * round, trunc, fabs and their float variants): it resolves each one through the
 * libm.so handle with dlsym() and calls it with an argument whose result is
 * exact. A library that records DT_NEEDED on libm.so binds to these exports.
 *
 * Only leaf / pure symbols are called from the freshly dlopen()ed copies
 * (strlen from libc.so, the math functions from libm.so): the executable is also
 * statically linked against libc.a, so calling a stateful symbol (e.g. malloc)
 * from the second in-memory libc would split the heap. Pass/fail is signalled by
 * the exit code (0 = pass), which nanvixd propagates; the "ok" write mirrors the
 * other suites' magic marker.
 */

#include <assert.h>
#include <dlfcn.h>
#include <stddef.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>

/* A unary double function of libm.so and an argument with an exact result. */
struct unary_probe {
    const char *name;
    double arg;
    double expected;
};

/* A unary float function of libm.so and an argument with an exact result. */
struct unaryf_probe {
    const char *name;
    float arg;
    float expected;
};

static const struct unary_probe unary_probes[] = {
    {"ceil", 2.5, 3.0},   {"floor", 2.5, 2.0},   {"sqrt", 16.0, 4.0},
    {"round", 2.5, 3.0},  {"trunc", -2.5, -2.0}, {"fabs", -2.5, 2.5},
};

static const struct unaryf_probe unaryf_probes[] = {
    {"ceilf", 2.5f, 3.0f},  {"floorf", 2.5f, 2.0f},  {"sqrtf", 16.0f, 4.0f},
    {"roundf", 2.5f, 3.0f}, {"truncf", -2.5f, -2.0f}, {"fabsf", -2.5f, 2.5f},
};

/* Resolves `name` through `handle`, naming the symbol before failing on a miss. */
static void *resolve(void *handle, const char *name)
{
    void *symbol = dlsym(handle, name);
    if (symbol == NULL) {
        printf("missing export: %s\n", name);
        fflush(stdout);
    }
    assert(symbol != NULL);
    return (symbol);
}

/* Resolves each math export through the libm.so handle and checks its result. */
static void check_math_exports(void *libm)
{
    for (size_t i = 0; i < sizeof(unary_probes) / sizeof(unary_probes[0]); i++) {
        double (*fn)(double) = NULL;
        *(void **)(&fn) = resolve(libm, unary_probes[i].name);
        assert(fn(unary_probes[i].arg) == unary_probes[i].expected);
    }

    for (size_t i = 0; i < sizeof(unaryf_probes) / sizeof(unaryf_probes[0]); i++) {
        float (*fn)(float) = NULL;
        *(void **)(&fn) = resolve(libm, unaryf_probes[i].name);
        assert(fn(unaryf_probes[i].arg) == unaryf_probes[i].expected);
    }

    double (*p_fmod)(double, double) = NULL;
    *(void **)(&p_fmod) = resolve(libm, "fmod");
    assert(p_fmod(7.0, 3.0) == 1.0);

    float (*p_fmodf)(float, float) = NULL;
    *(void **)(&p_fmodf) = resolve(libm, "fmodf");
    assert(p_fmodf(7.0f, 3.0f) == 1.0f);
}

int main(int argc, const char *argv[])
{
    (void)argc;
    (void)argv;

    /*
     * Bare name (no '/') -> resolve_library_path() searches the default
     * LIBRARY_SEARCH_PATHS ("lib/") and must find lib/libc.so. RTLD_GLOBAL keeps
     * libc's symbols in the global scope so libm.so's imports (loaded below)
     * bind to this instance.
     */
    void *libc = dlopen("libc.so", RTLD_NOW | RTLD_GLOBAL);
    assert(libc != NULL);

    /* strlen is a leaf libc symbol: safe to call from the second libc copy. */
    size_t (*p_strlen)(const char *) = NULL;
    *(void **)(&p_strlen) = dlsym(libc, "strlen");
    assert(p_strlen != NULL);
    assert(p_strlen("nanvix") == 6);

    /*
     * Bare name again -> the default search path finds lib/libm.so; libm.so's
     * DT_NEEDED libc.so is resolved through the same "lib/" search path and
     * consolidated onto the instance opened above.
     */
    void *libm = dlopen("libm.so", RTLD_NOW);
    assert(libm != NULL);

    /* cos is pure: cos(0.0) == 1.0 exactly, so no floating-point tolerance. */
    double (*p_cos)(double) = NULL;
    *(void **)(&p_cos) = dlsym(libm, "cos");
    assert(p_cos != NULL);
    assert(p_cos(0.0) == 1.0);

    check_math_exports(libm);

    assert(dlclose(libm) == 0);
    assert(dlclose(libc) == 0);

    /* Write magic string to signal that the test passed. */
    {
        const char *magic_string = "ok";
        write(STDOUT_FILENO, magic_string, 2);
    }

    return (0);
}
