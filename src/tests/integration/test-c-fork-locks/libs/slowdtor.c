/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

/*
 * Library whose destructor takes a while, which cases 19 and 20 of test-c-fork-locks load and unload
 * back to back, so that they fork most children while the destructor runs (see
 * build/make/dlfcn-test-libs.mk).
 */

/**
 * @brief Number of iterations of the loop of the destructor, so that the destructor runs for
 * longer than a time slice of the scheduler, which is 50 ms, even on a fast processor.
 */
#define DESTRUCTOR_SPINS 200000000L

/** @brief Returns a constant, so that the library defines a function that dladdr() finds. */
int slow_destructor_probe(void)
{
    return (19);
}

/** @brief Destructor of the library, which spins for a while. */
static void __attribute__((destructor)) slow_destructor(void)
{
    for (volatile long i = 0; i < DESTRUCTOR_SPINS; i++) {
        /* Spin. */
    }
}
