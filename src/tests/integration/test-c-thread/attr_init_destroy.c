/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

//==================================================================================================
// Imports
//==================================================================================================

#include <assert.h>
#include <pthread.h>
#include <stdio.h>
#include <string.h>

//==================================================================================================
// Standalone Functions
//==================================================================================================

// Tests if pthread attributes can be initialized and destroyed.
void test_pthread_attr_init_destroy(void)
{
    fprintf(stderr, "testing pthread_attr_init() and pthread_attr_destroy() ... ");

    // Initialize the thread attributes object and assert operation.
    pthread_attr_t attr = {
        0,
    };
    int ret = pthread_attr_init(&attr);
    assert(ret == 0);

    // Destroy the thread attributes object and assert operation.
    ret = pthread_attr_destroy(&attr);
    assert(ret == 0);

    fprintf(stderr, "passed\n");
}

// Tests if pthread_attr_init() initializes an object regardless of its previous contents.
void test_pthread_attr_init_garbage(void)
{
    fprintf(stderr, "testing pthread_attr_init() on an object that holds garbage ... ");

    // Fill the thread attributes object with garbage, as uninitialized memory may hold.
    pthread_attr_t attr;
    memset(&attr, 0xff, sizeof(attr));

    // Initialize the thread attributes object and assert operation.
    int ret = pthread_attr_init(&attr);
    assert(ret == 0);

    // Assert that the thread attributes object holds the default attributes.
    int detachstate = -1;
    ret = pthread_attr_getdetachstate(&attr, &detachstate);
    assert(ret == 0);
    assert(detachstate == PTHREAD_CREATE_JOINABLE);

    // Destroy the thread attributes object and assert operation.
    ret = pthread_attr_destroy(&attr);
    assert(ret == 0);

    fprintf(stderr, "passed\n");
}
