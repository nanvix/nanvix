/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

//==================================================================================================
// Imports
//==================================================================================================

#include <assert.h>
#include <errno.h>
#include <pthread.h>
#include <sched.h>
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

// Size of the stack of the thread that forks, which no other thread of these tests uses.
#define FORKER_STACK_SIZE (3 * 1024 * 1024)

// Number of detached threads that run one after another. If their stacks were not released, they
// would not fit in physical memory.
#define NUM_DETACHED_THREADS 64

// Maximum number of distinct stacks that the detached threads may get. Each detached thread exits
// before the next one starts, and creating a thread releases the stacks of the detached threads
// that exited, so the threads reuse a few stacks.
#define MAX_DETACHED_STACKS 8

// Maximum number of times that `wait_exit()` checks whether a thread exited, yielding in between.
#define MAX_EXIT_CHECKS 100000

//==================================================================================================
// Structures
//==================================================================================================

// Range of a stack.
struct stack_range {
    uintptr_t base; // Base address.
    size_t size;    // Size in bytes.
};

//==================================================================================================
// Global Variables
//==================================================================================================

// Number of detached threads that completed.
static int detached_done = 0;

// Base addresses of the stacks of the detached threads.
static uintptr_t detached_stacks[NUM_DETACHED_THREADS];

// Lock that protects `detached_done` and `detached_stacks`.
static pthread_mutex_t detached_lock = PTHREAD_MUTEX_INITIALIZER;

// Condition signaled when a detached thread completes.
static pthread_cond_t detached_cond = PTHREAD_COND_INITIALIZER;

// Pipe on which a thread blocks while its process forks.
static int blocker_pipe[2];

//==================================================================================================
// Private Functions
//==================================================================================================

// Returns the range of the stack of a thread.
static struct stack_range get_stack(pthread_t thread)
{
    pthread_attr_t attr = {0};
    void *stackaddr = NULL;
    size_t stacksize = 0;

    int ret = pthread_getattr_np(thread, &attr);
    assert(ret == 0);
    ret = pthread_attr_getstack(&attr, &stackaddr, &stacksize);
    assert(ret == 0);
    ret = pthread_attr_destroy(&attr);
    assert(ret == 0);

    return ((struct stack_range){(uintptr_t)stackaddr, stacksize});
}

// Checks whether two stack ranges overlap.
static int overlaps(struct stack_range a, struct stack_range b)
{
    return ((a.base < b.base + b.size) && (b.base < a.base + a.size));
}

// Initializes thread attributes for stacks of `size` bytes.
static void init_stack_attr(pthread_attr_t *attr, size_t size)
{
    int ret = pthread_attr_init(attr);
    assert(ret == 0);
    ret = pthread_attr_setstacksize(attr, size);
    assert(ret == 0);
}

// Waits until a thread exited. `pthread_kill()` reports that with `ESRCH`, even before the thread
// is joined, and the identifier of a thread is never reused, so this also works for detached
// threads.
static void wait_exit(pthread_t thread)
{
    int checks = 0;
    while (pthread_kill(thread, 0) != ESRCH) {
        checks++;
        assert(checks < MAX_EXIT_CHECKS);
        int ret = sched_yield();
        assert(ret == 0);
    }
}

// Records its stack, detaches itself if `arg` is not null, and signals that it completed.
static void *detached_thread(void *arg)
{
    struct stack_range stack = get_stack(pthread_self());
    int ret = 0;

    if (arg != NULL) {
        ret = pthread_detach(pthread_self());
        assert(ret == 0);
    }

    ret = pthread_mutex_lock(&detached_lock);
    assert(ret == 0);
    detached_stacks[detached_done++] = stack.base;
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

// Creates a thread with a stack of the size of `*stack`, and returns whether the stack of the
// thread overlaps `*stack`.
static int reuses_stack(const struct stack_range *stack)
{
    pthread_attr_t attr = {0};
    pthread_t thread = PTHREAD_NULL;

    init_stack_attr(&attr, stack->size);
    int created = (pthread_create(&thread, &attr, idle_thread, NULL) == 0);
    int reused = created && overlaps(get_stack(thread), *stack);
    if (created && (pthread_join(thread, NULL) != 0)) {
        reused = 0;
    }
    (void)pthread_attr_destroy(&attr);

    return (reused);
}

// Forks, and checks that the child releases the stack of the thread that forked the process that
// calls this function: only the calling thread survives in the child. Returns the exit status of
// the child.
static void *forking_grandchild(void *arg)
{
    // Copy the range, which lies on the stack that the child releases and then reuses.
    struct stack_range forker_stack = *(const struct stack_range *)arg;

    pid_t pid = fork();
    if (pid == 0) {
        _exit(reuses_stack(&forker_stack) ? 0 : 1);
    }

    int status = 0;
    if ((pid < 0) || (waitpid(pid, &status, 0) != pid) || !WIFEXITED(status)) {
        return ((void *)(intptr_t)-1);
    }
    return ((void *)(intptr_t)WEXITSTATUS(status));
}

// Body of the child of `forking_thread()`, which runs on the stack of the thread that forked.
static int check_child(struct stack_range forker_stack, struct stack_range blocked_stack)
{
    // The surviving thread keeps its stack.
    struct stack_range own_stack = get_stack(pthread_self());
    if ((own_stack.base != forker_stack.base) || (own_stack.size != forker_stack.size)) {
        return (3);
    }

    // The stack of the blocked thread, which does not exist in the child, is free.
    if (!reuses_stack(&blocked_stack)) {
        return (4);
    }

    // A grandchild that another thread forks releases the stack that this thread runs on.
    pthread_t thread = PTHREAD_NULL;
    void *status = NULL;
    if ((pthread_create(&thread, NULL, forking_grandchild, &forker_stack) != 0) ||
        (pthread_join(thread, &status) != 0) || (status != NULL)) {
        return (5);
    }

    return (0);
}

// Forks while another thread with a large stack is blocked, and checks the stacks in the child.
static void *forking_thread(void *arg)
{
    pthread_attr_t attr = {0};
    pthread_t blocked = PTHREAD_NULL;

    (void)arg;
    init_stack_attr(&attr, LARGE_STACK_SIZE);
    int ret = pthread_create(&blocked, &attr, blocked_thread, NULL);
    assert(ret == 0);
    struct stack_range blocked_stack = get_stack(blocked);
    struct stack_range forker_stack = get_stack(pthread_self());

    pid_t pid = fork();
    assert(pid >= 0);
    if (pid == 0) {
        _exit(check_child(forker_stack, blocked_stack));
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

    init_stack_attr(&attr, LARGE_STACK_SIZE);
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

        // Wait for the thread to record its stack and to exit, so that creating the next thread
        // releases its stack, and at most a few stacks are in use at once.
        ret = pthread_mutex_lock(&detached_lock);
        assert(ret == 0);
        while (detached_done <= i) {
            ret = pthread_cond_wait(&detached_cond, &detached_lock);
            assert(ret == 0);
        }
        ret = pthread_mutex_unlock(&detached_lock);
        assert(ret == 0);
        wait_exit(thread);
    }
    int ret = pthread_attr_destroy(&attr);
    assert(ret == 0);

    // The threads reused the stacks of the ones that exited.
    int distinct = 0;
    for (int i = 0; i < NUM_DETACHED_THREADS; i++) {
        int seen = 0;
        for (int j = 0; j < i; j++) {
            seen |= (detached_stacks[j] == detached_stacks[i]);
        }
        distinct += !seen;
    }
    assert(distinct <= MAX_DETACHED_STACKS);

    fprintf(stderr, "passed\n");
}

// Tests if a child that fork() created releases the stacks of the other threads of its parent, and
// keeps the stack of its own thread.
void test_pthread_fork_stack(void)
{
    pthread_attr_t attr = {0};
    pthread_t forker = PTHREAD_NULL;

    fprintf(stderr, "testing fork() with large thread stacks ... ");

    int ret = pipe(blocker_pipe);
    assert(ret == 0);
    init_stack_attr(&attr, FORKER_STACK_SIZE);
    ret = pthread_create(&forker, &attr, forking_thread, NULL);
    assert(ret == 0);
    ret = pthread_join(forker, NULL);
    assert(ret == 0);
    ret = pthread_attr_destroy(&attr);
    assert(ret == 0);
    ret = close(blocker_pipe[0]);
    assert(ret == 0);
    ret = close(blocker_pipe[1]);
    assert(ret == 0);

    fprintf(stderr, "passed\n");
}
