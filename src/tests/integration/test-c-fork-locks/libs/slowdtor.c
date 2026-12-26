/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

/*
 * Library whose destructor a test can hold, which cases 19 and 20 of test-c-fork-locks load and
 * unload back to back, so that they fork while a thread runs the destructor, inside dlclose() (see
 * build/make/dlfcn-test-libs.mk).
 */

/**
 * @brief Gate through which the destructor tells that it runs, and waits while the test holds it.
 * The test attaches it each time it loads the library, and declares the same structure. Plain
 * accesses to its fields are sequentially consistent atomic operations, as the library is built
 * without the header that declares the generic atomic functions.
 */
struct slow_destructor_gate {
    /** @brief Set by the destructor while it runs. */
    _Atomic int entered;
    /** @brief Set by the test to hold the destructor. */
    _Atomic int held;
    /** @brief Set by the destructor if it stopped waiting while the test held it. Never reset. */
    _Atomic int expired;
};

/**
 * @brief Maximum number of iterations of the loop in which the destructor waits, so that a test
 * that does not release it does not hang. The destructor then marks the gate as expired.
 */
#define DESTRUCTOR_MAX_SPINS 1000000000LL

/** @brief Gate that the test attached, if any. */
static struct slow_destructor_gate *attached_gate;

/**
 * @brief Attaches the gate of the test to the library. Returns a constant, so that the library
 * also defines a function that dladdr() finds.
 */
int slow_destructor_attach(struct slow_destructor_gate *gate)
{
    attached_gate = gate;
    return (19);
}

/**
 * @brief Destructor of the library, which tells that it runs, and waits while the test holds it.
 * It tells it in each iteration, as the test clears the flag after it holds the destructor.
 */
static void __attribute__((destructor)) slow_destructor(void)
{
    struct slow_destructor_gate *gate = attached_gate;
    if (gate == 0) {
        return;
    }
    for (volatile long long spins = 0; spins < DESTRUCTOR_MAX_SPINS; spins++) {
        gate->entered = 1;
        if (!gate->held) {
            return;
        }
    }
    gate->expired = 1;
}
