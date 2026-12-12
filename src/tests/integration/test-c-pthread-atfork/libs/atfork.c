/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

/*
 * libatfork.so - fixture of the pthread-atfork suite.
 *
 * Its constructor registers fork handlers that live in this library, and the suite then closes the
 * library with dlclose() and forks: fork() still calls the handlers, so the library must stay
 * loaded. pthread_atfork() and atfork_library_record() are left UNDEFINED and resolved from the main
 * executable's exported global scope at load time (the suite ELF is PIE + --export-dynamic).
 */

#include <pthread.h>

/* Defined in the main executable: records a call of a handler. */
extern void atfork_library_record(char call);

static void prepare(void)
{
    atfork_library_record('l');
}

static void parent(void)
{
    atfork_library_record('L');
}

static void child(void)
{
    atfork_library_record('9');
}

/* Registers the handlers while dlopen() loads the library, and records a failure to do so. */
static void __attribute__((constructor)) register_handlers(void)
{
    if (pthread_atfork(prepare, parent, child) != 0) {
        atfork_library_record('!');
    }
}
