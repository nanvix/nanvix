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
#include <unistd.h>

//==================================================================================================
// Constants
//==================================================================================================

// Number of threads that issue a request in turn. It exceeds the number of threads that may exist
// at once, for which the C library keeps the states of the requests, so each thread must release
// its state as it exits.
#define NUM_THREADS 96

//==================================================================================================
// Standalone Functions
//==================================================================================================

// Issues a request to the VFS daemon, and returns `arg` if it succeeded.
static void *ipc_thread(void *arg)
{
    char cwd[256];
    return ((getcwd(cwd, sizeof(cwd)) != NULL) ? arg : NULL);
}

// Tests if a thread that issues a request and returns releases the state of its requests, so that
// the threads that come after it can issue requests too.
void test_pthread_exit_ipc(void)
{
    fprintf(stderr, "testing requests of threads that return in turn ... ");

    static int done;
    for (int i = 0; i < NUM_THREADS; i++) {
        pthread_t thread = PTHREAD_NULL;
        void *retval = NULL;
        assert(pthread_create(&thread, NULL, ipc_thread, &done) == 0);
        assert(pthread_join(thread, &retval) == 0);
        assert(retval == &done);
    }

    fprintf(stderr, "passed\n");
}