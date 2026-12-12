/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

//==================================================================================================
// Imports
//==================================================================================================

#include <assert.h>
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <stddef.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <unistd.h>

//==================================================================================================
// Constants
//==================================================================================================

// Size of the thread stacks of these tests, a whole number of pages.
#define GUARD_TEST_STACK_SIZE (64 * 1024)

// Size of the local array of each frame of `overflow()`, much smaller than a page, so that an
// overflow cannot skip a guard page.
#define OVERFLOW_FRAME_SIZE 256

// Number of frames that `overflow()` stacks at most, which take twice the size of a thread stack.
#define OVERFLOW_MAX_DEPTH (2 * GUARD_TEST_STACK_SIZE / OVERFLOW_FRAME_SIZE)

//==================================================================================================
// Structures
//==================================================================================================

// Stack of a thread and the guard area right below it, as pthread_getattr_np() reports them.
struct guarded_stack {
    unsigned char *base; // Lowest address of the stack.
    size_t size;         // Size of the stack in bytes.
    size_t guardsize;    // Size of the guard area in bytes.
};

// Accesses that a thread makes to the guard area of its stack.
enum guard_access {
    GUARD_ACCESS_TOP,      // Reads the byte right below the stack.
    GUARD_ACCESS_BOTTOM,   // Writes the lowest byte of the guard area.
    GUARD_ACCESS_OVERFLOW, // Overflows the stack.
};

// Access that a thread makes to its guard area, once it wrote a byte to a pipe.
struct guard_probe {
    enum guard_access access; // Access to make.
    int fd;                   // Write end of the pipe.
};

//==================================================================================================
// Private Functions
//==================================================================================================

// Returns the size of a page.
static size_t page_size(void)
{
    long size = sysconf(_SC_PAGESIZE);
    assert(size > 0);
    return ((size_t)size);
}

// Rounds a size up to a whole number of pages.
static size_t round_up_to_pages(size_t size)
{
    return (((size + page_size() - 1) / page_size()) * page_size());
}

// Returns the stack and guard area of the calling thread.
static struct guarded_stack get_guarded_stack(void)
{
    pthread_attr_t attr = {0};
    void *stackaddr = NULL;
    struct guarded_stack stack = {NULL, 0, 0};

    int ret = pthread_getattr_np(pthread_self(), &attr);
    assert(ret == 0);
    ret = pthread_attr_getstack(&attr, &stackaddr, &stack.size);
    assert(ret == 0);
    ret = pthread_attr_getguardsize(&attr, &stack.guardsize);
    assert(ret == 0);
    ret = pthread_attr_destroy(&attr);
    assert(ret == 0);
    stack.base = stackaddr;

    return (stack);
}

// Stores the stack and guard area of the calling thread in `arg`, once it checked that both ends of
// its stack can be accessed.
static void *report_stack(void *arg)
{
    struct guarded_stack *stack = arg;

    *stack = get_guarded_stack();
    volatile unsigned char *base = stack->base;
    base[0] = 0xa5;
    assert(base[0] == 0xa5);
    (void)base[stack->size - 1];

    return (NULL);
}

// Creates a thread with the attributes `attr`, and returns the stack and guard area that it reports.
static struct guarded_stack create_and_report(const pthread_attr_t *attr)
{
    struct guarded_stack stack = {NULL, 0, 0};
    pthread_t thread = PTHREAD_NULL;

    int ret = pthread_create(&thread, attr, report_stack, &stack);
    assert(ret == 0);
    ret = pthread_join(thread, NULL);
    assert(ret == 0);

    return (stack);
}

// Recurses until `depth` reaches zero, unless the stack overflows before. Each frame passes its local
// array to the next one, which reads the last byte of it: the array escapes, so an optimizing
// compiler must keep all of it in the frame (it would otherwise keep only the bytes accessed), and
// cannot turn the recursion into a loop.
static __attribute__((noinline)) unsigned overflow(unsigned depth, volatile unsigned char *caller)
{
    volatile unsigned char frame[OVERFLOW_FRAME_SIZE];

    frame[0] = (unsigned char)depth;
    frame[OVERFLOW_FRAME_SIZE - 1] = caller[OVERFLOW_FRAME_SIZE - 1];
    if (depth == 0) {
        return (frame[0]);
    }

    return (overflow(depth - 1, frame) + frame[OVERFLOW_FRAME_SIZE - 1]);
}

// Writes a byte to the pipe of the probe in `arg`, and then accesses the guard area of the stack of
// the calling thread.
static void *probe_guard(void *arg)
{
    const struct guard_probe *probe = arg;
    volatile unsigned char bottom[OVERFLOW_FRAME_SIZE] = {0};
    struct guarded_stack stack = get_guarded_stack();
    assert(stack.guardsize > 0);

    ssize_t n = write(probe->fd, "p", 1);
    assert(n == 1);

    switch (probe->access) {
        case GUARD_ACCESS_TOP:
            (void)*(volatile unsigned char *)(stack.base - 1);
            break;
        case GUARD_ACCESS_BOTTOM:
            *(volatile unsigned char *)(stack.base - stack.guardsize) = 0;
            break;
        case GUARD_ACCESS_OVERFLOW:
            (void)overflow(OVERFLOW_MAX_DEPTH, bottom);
            break;
    }

    return (NULL);
}

// Checks that a child whose thread, with a guard area of `guardsize` bytes, makes the access `access`
// to this guard area is killed by the fault.
static void check_guard_fault(size_t guardsize, enum guard_access access)
{
    int fds[2] = {-1, -1};
    int ret = pipe(fds);
    assert(ret == 0);

    pid_t pid = fork();
    assert(pid >= 0);
    if (pid == 0) {
        struct guard_probe probe = {access, fds[1]};
        pthread_attr_t attr = {0};
        pthread_t thread = PTHREAD_NULL;

        if ((pthread_attr_init(&attr) != 0) ||
            (pthread_attr_setstacksize(&attr, GUARD_TEST_STACK_SIZE) != 0) ||
            (pthread_attr_setguardsize(&attr, guardsize) != 0) ||
            (pthread_create(&thread, &attr, probe_guard, &probe) != 0)) {
            _exit(1);
        }
        (void)pthread_join(thread, NULL);
        _exit(0);
    }

    // Nanvix reaps a process that a fault kills as if it exited with status EINTR.
    int status = 0;
    pid_t waited = waitpid(pid, &status, 0);
    assert(waited == pid);
    assert(WIFSIGNALED(status) || (WIFEXITED(status) && (WEXITSTATUS(status) == EINTR)));

    // The thread was about to access its guard area when the child was killed.
    char byte = 0;
    ret = fcntl(fds[0], F_SETFL, O_NONBLOCK);
    assert(ret == 0);
    ssize_t n = read(fds[0], &byte, 1);
    assert((n == 1) && (byte == 'p'));

    ret = close(fds[0]);
    assert(ret == 0);
    ret = close(fds[1]);
    assert(ret == 0);
}

//==================================================================================================
// Public Functions
//==================================================================================================

// Tests if threads get guard areas of the sizes that their attributes request.
void test_pthread_create_guardsize(void)
{
    fprintf(stderr, "testing pthread_create() with guard sizes ... ");

    const size_t psize = page_size();
    const size_t guardsizes[] = {0, 1, psize, 2 * psize + 1};

    // Threads created with the default attributes get no guard area.
    struct guarded_stack stack = create_and_report(NULL);
    assert(stack.guardsize == 0);

    // Guard sizes are rounded up to whole pages, and guard areas take no space from the stacks.
    for (size_t i = 0; i < (sizeof(guardsizes) / sizeof(guardsizes[0])); i++) {
        pthread_attr_t attr = {0};
        int ret = pthread_attr_init(&attr);
        assert(ret == 0);
        ret = pthread_attr_setstacksize(&attr, GUARD_TEST_STACK_SIZE);
        assert(ret == 0);
        ret = pthread_attr_setguardsize(&attr, guardsizes[i]);
        assert(ret == 0);

        stack = create_and_report(&attr);
        assert(stack.guardsize == round_up_to_pages(guardsizes[i]));
        assert(stack.size == GUARD_TEST_STACK_SIZE);

        // The attributes keep the guard size that was requested.
        size_t guardsize = 0;
        ret = pthread_attr_getguardsize(&attr, &guardsize);
        assert(ret == 0);
        assert(guardsize == guardsizes[i]);

        ret = pthread_attr_destroy(&attr);
        assert(ret == 0);
    }

    // The guard size is ignored if the caller provides the stack.
    pthread_attr_t attr = {0};
    void *stackaddr = malloc(GUARD_TEST_STACK_SIZE);
    assert(stackaddr != NULL);
    int ret = pthread_attr_init(&attr);
    assert(ret == 0);
    ret = pthread_attr_setstack(&attr, stackaddr, GUARD_TEST_STACK_SIZE);
    assert(ret == 0);
    ret = pthread_attr_setguardsize(&attr, psize);
    assert(ret == 0);
    stack = create_and_report(&attr);
    assert(stack.guardsize == 0);
    ret = pthread_attr_destroy(&attr);
    assert(ret == 0);
    free(stackaddr);

    fprintf(stderr, "passed\n");
}

// Tests if a thread that accesses the guard area of its stack faults.
void test_pthread_guard_fault(void)
{
    fprintf(stderr, "testing faults in thread stack guard areas ... ");

    const size_t psize = page_size();

    // The fault occurs right below the stack, at the lowest byte of the guard area, and when the
    // stack overflows.
    check_guard_fault(1, GUARD_ACCESS_TOP);
    check_guard_fault(2 * psize + 1, GUARD_ACCESS_TOP);
    check_guard_fault(2 * psize + 1, GUARD_ACCESS_BOTTOM);
    check_guard_fault(psize, GUARD_ACCESS_OVERFLOW);

    fprintf(stderr, "passed\n");
}
