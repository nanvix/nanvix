/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

//==================================================================================================
// Imports
//==================================================================================================

#include <assert.h>
#include <limits.h>
#include <pthread.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>

//==================================================================================================
// Constants
//==================================================================================================

// Maximum number of events that a worker thread records.
#define EVENTS_MAX 16

// Event recorded by a cleanup handler.
#define EVENT_CLEANUP 1

// Event recorded by the destructor of `value_key`.
#define EVENT_VALUE 2

// Event recorded by the destructor of `null_key`.
#define EVENT_NULL 3

// Event recorded by the destructor of `again_key`.
#define EVENT_AGAIN 4

// Event recorded by the destructor of `always_key`.
#define EVENT_ALWAYS 5

// Event recorded by the destructor of `deleted_key`.
#define EVENT_DELETED 6

// Value of a key for the main thread.
#define MAIN_VALUE ((void *)0xfeedface)

// Value of a key for a worker thread.
#define WORKER_VALUE ((void *)0xcafebabe)

// Value that the destructor of `again_key` stores.
#define AGAIN_VALUE ((void *)0xdeadc0de)

// Exit status of a worker thread.
#define EXIT_STATUS ((void *)0xdeadbeef)

//==================================================================================================
// Structures
//==================================================================================================

// Event recorded by a cleanup handler or a destructor.
struct event {
    int kind;    // Kind of the event.
    void *value; // Value passed to the destructor, or NULL for a cleanup handler.
};

//==================================================================================================
// Global Variables
//==================================================================================================

// Events recorded by the last worker thread, which the main thread reads once it joined it.
static struct event events[EVENTS_MAX];

// Number of events recorded.
static size_t nevents = 0;

// Key whose destructor records the value that it gets.
static pthread_key_t value_key;

// Key whose value is never set or set back to NULL, so that its destructor is never called.
static pthread_key_t null_key;

// Key whose destructor stores a new value the first time that it is called.
static pthread_key_t again_key;

// Key whose destructor always stores a new value.
static pthread_key_t always_key;

// Key that a worker thread deletes, so that its destructor is never called.
static pthread_key_t deleted_key;

//==================================================================================================
// Standalone Functions
//==================================================================================================

// Records an event.
static void record(int kind, void *value)
{
    assert(nevents < EVENTS_MAX);
    events[nevents].kind = kind;
    events[nevents].value = value;
    nevents++;
}

// Records that a cleanup handler ran.
static void record_cleanup(void *arg)
{
    (void)arg;
    record(EVENT_CLEANUP, NULL);
}

// Destructor of `value_key`, which checks that the key no longer holds the value.
static void value_destructor(void *value)
{
    assert(pthread_getspecific(value_key) == NULL);
    record(EVENT_VALUE, value);
}

// Destructor of `null_key`.
static void null_destructor(void *value)
{
    record(EVENT_NULL, value);
}

// Destructor of `again_key`, which stores a new value the first time that it is called.
static void again_destructor(void *value)
{
    record(EVENT_AGAIN, value);
    if (value == WORKER_VALUE) {
        int ret = pthread_setspecific(again_key, AGAIN_VALUE);
        assert(ret == 0);
    }
}

// Destructor of `always_key`, which always stores a new value.
static void always_destructor(void *value)
{
    record(EVENT_ALWAYS, value);
    int ret = pthread_setspecific(always_key, (void *)((uintptr_t)value + 1));
    assert(ret == 0);
}

// Destructor of `deleted_key`.
static void deleted_destructor(void *value)
{
    record(EVENT_DELETED, value);
}

// Sets `value_key`, and sets `null_key` back to NULL, then exits with `pthread_exit()` if `arg` is
// not NULL, or returns otherwise.
static void *value_worker(void *arg)
{
    int ret = pthread_setspecific(value_key, WORKER_VALUE);
    assert(ret == 0);
    ret = pthread_setspecific(null_key, WORKER_VALUE);
    assert(ret == 0);
    ret = pthread_setspecific(null_key, NULL);
    assert(ret == 0);

    if (arg != NULL) {
        pthread_exit(EXIT_STATUS);
    }

    return (EXIT_STATUS);
}

// Sets the keys whose destructors store new values.
static void *again_worker(void *arg)
{
    (void)arg;

    int ret = pthread_setspecific(again_key, WORKER_VALUE);
    assert(ret == 0);
    ret = pthread_setspecific(always_key, WORKER_VALUE);
    assert(ret == 0);

    return (EXIT_STATUS);
}

// Pushes a cleanup handler and sets `value_key`, then exits with `pthread_exit()`.
static void *cleanup_worker(void *arg)
{
    (void)arg;

    _pthread_cleanup_push(record_cleanup, NULL);
    int ret = pthread_setspecific(value_key, WORKER_VALUE);
    assert(ret == 0);
    pthread_exit(EXIT_STATUS);

    return (NULL);
}

// Sets `deleted_key`, deletes it, and returns.
static void *deleting_worker(void *arg)
{
    (void)arg;

    int ret = pthread_setspecific(deleted_key, WORKER_VALUE);
    assert(ret == 0);
    ret = pthread_key_delete(deleted_key);
    assert(ret == 0);

    return (EXIT_STATUS);
}

// Runs a worker thread to completion, with no event recorded before.
static void run_worker(void *(*worker)(void *), void *arg)
{
    nevents = 0;

    pthread_t thread = PTHREAD_NULL;
    int ret = pthread_create(&thread, NULL, worker, arg);
    assert(ret == 0);

    void *retval = NULL;
    ret = pthread_join(thread, &retval);
    assert(ret == 0);
    assert(retval == EXIT_STATUS);
}

// Tests that a destructor is called once with the value of the exiting thread, and never for a NULL
// value, when the thread exits with `pthread_exit()` if `exits` is true, or returns otherwise.
static void test_value(bool exits)
{
    run_worker(value_worker, exits ? (void *)1 : NULL);

    assert(nevents == 1);
    assert(events[0].kind == EVENT_VALUE);
    assert(events[0].value == WORKER_VALUE);

    // The value of the main thread is left alone.
    assert(pthread_getspecific(value_key) == MAIN_VALUE);
}

// Tests that a destructor that stores a new value is called again, until passes stop after
// `PTHREAD_DESTRUCTOR_ITERATIONS`.
static void test_iterations(void)
{
    run_worker(again_worker, NULL);

    // Destructors of different keys run in an unspecified order, so only the calls of each key are
    // checked in order.
    size_t again = 0;
    size_t always = 0;
    for (size_t i = 0; i < nevents; i++) {
        if (events[i].kind == EVENT_AGAIN) {
            assert(events[i].value == ((again == 0) ? WORKER_VALUE : AGAIN_VALUE));
            again++;
        } else {
            assert(events[i].kind == EVENT_ALWAYS);
            assert(events[i].value == (void *)((uintptr_t)WORKER_VALUE + always));
            always++;
        }
    }
    assert(again == 2);
    assert(always == PTHREAD_DESTRUCTOR_ITERATIONS);
}

// Tests that destructors run after the cleanup handlers.
static void test_cleanup_order(void)
{
    run_worker(cleanup_worker, NULL);

    assert(nevents == 2);
    assert(events[0].kind == EVENT_CLEANUP);
    assert(events[1].kind == EVENT_VALUE);
    assert(events[1].value == WORKER_VALUE);
}

// Tests that `pthread_key_delete()` runs no destructor, nor does a thread that exits after it.
static void test_key_delete(void)
{
    int ret = pthread_setspecific(deleted_key, MAIN_VALUE);
    assert(ret == 0);

    run_worker(deleting_worker, NULL);

    assert(nevents == 0);
}

// Tests if the destructors of thread-specific data keys run when threads exit.
void test_pthread_key_destructor(void)
{
    fprintf(stderr, "testing pthread_key_create() with destructors ... ");

    int ret = pthread_key_create(&value_key, value_destructor);
    assert(ret == 0);
    ret = pthread_key_create(&null_key, null_destructor);
    assert(ret == 0);
    ret = pthread_key_create(&again_key, again_destructor);
    assert(ret == 0);
    ret = pthread_key_create(&always_key, always_destructor);
    assert(ret == 0);
    ret = pthread_key_create(&deleted_key, deleted_destructor);
    assert(ret == 0);

    ret = pthread_setspecific(value_key, MAIN_VALUE);
    assert(ret == 0);

    test_value(true);
    test_value(false);
    test_iterations();
    test_cleanup_order();
    test_key_delete();

    // Deleting keys runs no destructor, not even for the value of the main thread.
    nevents = 0;
    ret = pthread_key_delete(value_key);
    assert(ret == 0);
    ret = pthread_key_delete(null_key);
    assert(ret == 0);
    ret = pthread_key_delete(again_key);
    assert(ret == 0);
    ret = pthread_key_delete(always_key);
    assert(ret == 0);
    assert(nevents == 0);

    fprintf(stderr, "passed\n");
}
