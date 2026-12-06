/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

//==================================================================================================
// Imports
//==================================================================================================

#include <assert.h>
#include <pthread.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <unistd.h>

//==================================================================================================
// Constants
//==================================================================================================

// Size of the thread stacks of these tests, as large as the stack of the main thread.
#define LARGE_STACK_SIZE (4 * 1024 * 1024)

// Number of detached threads that run one after another. If their stacks were not released, they
// would not fit in physical memory.
#define NUM_DETACHED_THREADS 64

//==================================================================================================
// Global Variables
//==================================================================================================

// Number of detached threads that completed.
static int detached_done = 0;

// Lock that protects `detached_done`.
static pthread_mutex_t detached_lock = PTHREAD_MUTEX_INITIALIZER;

// Condition signaled when a detached thread completes.
static pthread_cond_t detached_cond = PTHREAD_COND_INITIALIZER;

// Pipe on which a thread blocks while its process forks.
static int blocker_pipe[2];

//==================================================================================================
// Private Functions
//==================================================================================================

// Returns the base address and the size of the stack of a thread.
static void get_stack(pthread_t thread, uintptr_t *base, size_t *size)
{
    pthread_attr_t attr = {0};
    void *stackaddr = NULL;

    int ret = pthread_getattr_np(thread, &attr);
    assert(ret == 0);
    ret = pthread_attr_getstack(&attr, &stackaddr, size);
    assert(ret == 0);
    ret = pthread_attr_destroy(&attr);
    assert(ret == 0);

    *base = (uintptr_t)stackaddr;
}

// Initializes thread attributes for large stacks.
static void init_large_stack_attr(pthread_attr_t *attr)
{
    int ret = pthread_attr_init(attr);
    assert(ret == 0);
    ret = pthread_attr_setstacksize(attr, LARGE_STACK_SIZE);
    assert(ret == 0);
}

// Detaches itself if `arg` is not null, and signals that it completed.
static void *detached_thread(void *arg)
{
    int ret = 0;

    if (arg != NULL) {
        ret = pthread_detach(pthread_self());
        assert(ret == 0);
    }

    ret = pthread_mutex_lock(&detached_lock);
    assert(ret == 0);
    detached_done++;
    ret = pthread_cond_signal(&detached_cond);
    assert(ret == 0);
    ret = pthread_mutex_unlock(&detached_lock);
    assert(ret == 0);

    return (NULL);
}

// Blocks until a byte is written to the blocker pipe.
static void *blocked_thread(void *arg)
{
    char byte = 0;

    (void)arg;
    ssize_t n = read(blocker_pipe[0], &byte, 1);
    assert(n == 1);

    return (NULL);
}

// Returns its argument.
static void *idle_thread(void *arg)
{
    return (arg);
}

// Forks while another thread with a large stack is blocked, and checks that the child reuses the
// range of that stack for a new thread.
static void *forking_thread(void *arg)
{
    pthread_attr_t attr = {0};
    pthread_t blocked = PTHREAD_NULL;
    uintptr_t blocked_base = 0;
    size_t blocked_size = 0;

    (void)arg;
    init_large_stack_attr(&attr);
    int ret = pthread_create(&blocked, &attr, blocked_thread, NULL);
    assert(ret == 0);
    get_stack(blocked, &blocked_base, &blocked_size);

    pid_t pid = fork();
    assert(pid >= 0);
    if (pid == 0) {
        // Only the calling thread survives in the child, so the stack of the blocked thread is free,
        // and the stack of a new thread reuses its range. The calling thread keeps its own stack.
        pthread_t thread = PTHREAD_NULL;
        uintptr_t base = 0;
        size_t size = 0;
        if (pthread_create(&thread, &attr, idle_thread, NULL) != 0) {
            _exit(1);
        }
        get_stack(thread, &base, &size);
        int overlaps = (base < blocked_base + blocked_size) && (blocked_base < base + size);
        if (pthread_join(thread, NULL) != 0) {
            _exit(2);
        }
        _exit(overlaps ? 0 : 3);
    }

    int status = 0;
    pid_t waited = waitpid(pid, &status, 0);
    assert(waited == pid);
    assert(WIFEXITED(status));
    assert(WEXITSTATUS(status) == 0);

    ssize_t n = write(blocker_pipe[1], "x", 1);
    assert(n == 1);
    ret = pthread_join(blocked, NULL);
    assert(ret == 0);
    ret = pthread_attr_destroy(&attr);
    assert(ret == 0);

    return (NULL);
}

//==================================================================================================
// Public Functions
//==================================================================================================

// Tests if the stacks of detached threads are released once the threads exit.
void test_pthread_detach_stack(void)
{
    pthread_attr_t attr = {0};

    fprintf(stderr, "testing pthread_detach() with large stacks ... ");

    init_large_stack_attr(&attr);
    for (int i = 0; i < NUM_DETACHED_THREADS; i++) {
        // Half of the threads detach themselves.
        void *self_detach = (i % 2 == 0) ? NULL : &detached_done;
        pthread_t thread = PTHREAD_NULL;
        int ret = pthread_create(&thread, &attr, detached_thread, self_detach);
        assert(ret == 0);
        if (self_detach == NULL) {
            ret = pthread_detach(thread);
            assert(ret == 0);
        }

        // Wait for the thread, so that at most a few stacks are in use at once.
        ret = pthread_mutex_lock(&detached_lock);
        assert(ret == 0);
        while (detached_done <= i) {
            ret = pthread_cond_wait(&detached_cond, &detached_lock);
            assert(ret == 0);
        }
        ret = pthread_mutex_unlock(&detached_lock);
        assert(ret == 0);
    }
    int ret = pthread_attr_destroy(&attr);
    assert(ret == 0);

    fprintf(stderr, "passed\n");
}

// Tests if a child that fork() created releases the stacks of the other threads of its parent.
void test_pthread_fork_stack(void)
{
    pthread_t forker = PTHREAD_NULL;

    fprintf(stderr, "testing fork() with large thread stacks ... ");

    int ret = pipe(blocker_pipe);
    assert(ret == 0);
    ret = pthread_create(&forker, NULL, forking_thread, NULL);
    assert(ret == 0);
    ret = pthread_join(forker, NULL);
    assert(ret == 0);
    ret = close(blocker_pipe[0]);
    assert(ret == 0);
    ret = close(blocker_pipe[1]);
    assert(ret == 0);

    fprintf(stderr, "passed\n");
}
