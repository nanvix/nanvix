/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

/*
 * Integration test for the signal wait functions and the realtime signals:
 *
 *   - SIGRTMIN, SIGRTMAX, and RTSIG_MAX, which sysconf() reports
 *   - sigwait(), sigwaitinfo(), and sigtimedwait() of pending signals, and of signals that other
 *     threads, a child, or a timer generate later
 *   - timeouts, invalid timeouts, caught signals that interrupt a wait, and the default action of
 *     a signal outside the set
 *   - the value of a timer notification, and the order of realtime signals
 *   - cancellation requests, pending on entry or coming during a wait
 */

#include <assert.h>
#include <errno.h>
#include <limits.h>
#include <pthread.h>
#include <sched.h>
#include <signal.h>
#include <stdatomic.h>
#include <stdint.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define TEST_TIMEOUT_SECONDS 20

/* Timeout that expires before any signal is generated, in milliseconds. */
#define TIMEOUT_MS 50

/* Timeout that bounds a wait for a signal that is generated, so that a lost wakeup fails. */
#define WATCHDOG_SECONDS 5

/* Number of times the poster yields once the main thread is about to wait, so that it sleeps. */
#define SETTLE_YIELDS 8

/* Value of the timer. */
#define TIMER_VALUE 0x5157

/* Signals that the main thread blocks, and that the threads that it creates inherit blocked. */
static const int blocked_signals[] = {
    SIGUSR1, SIGUSR2, SIGTERM, SIGCHLD, SIGRTMIN, SIGRTMIN + 2, SIGRTMIN + 7, SIGRTMAX,
};

/* Signals that the poster posts, in turn. */
static const int posted_signals[] = {SIGUSR1, SIGUSR2};

static atomic_int waiting;
static atomic_int acknowledged;
static atomic_int canceled;
static volatile sig_atomic_t handled;
static pthread_t main_thread;

static void handle_signal(int signum)
{
    (void)signum;
    handled++;
}

static sigset_t set_of(int signum)
{
    sigset_t set;
    assert(sigemptyset(&set) == 0);
    assert(sigaddset(&set, signum) == 0);
    return (set);
}

static long elapsed_ms(const struct timespec *before, const struct timespec *after)
{
    return ((after->tv_sec - before->tv_sec) * 1000L +
            (after->tv_nsec - before->tv_nsec) / 1000000L);
}

/* Posts the posted signals once the main thread waits: to the process, or to the main thread if
 * `arg` is not null. */
static void *poster(void *arg)
{
    while (atomic_load(&waiting) == 0) {
        assert(sched_yield() == 0);
    }
    for (int i = 0; i < SETTLE_YIELDS; i++) {
        assert(sched_yield() == 0);
    }
    for (size_t i = 0; i < sizeof(posted_signals) / sizeof(posted_signals[0]); i++) {
        if (arg != NULL) {
            assert(pthread_kill(main_thread, posted_signals[i]) == 0);
        } else {
            assert(kill(getpid(), posted_signals[i]) == 0);
        }
    }
    return (NULL);
}

/* Posts SIGUSR1 to the main thread until it acknowledges that its wait ended, then SIGUSR2, so that
 * an instance of SIGUSR1 arrives while the main thread waits, whenever it starts waiting. */
static void *repeated_poster(void *arg)
{
    (void)arg;
    while (atomic_load(&acknowledged) == 0) {
        assert(pthread_kill(main_thread, SIGUSR1) == 0);
        for (int i = 0; i < SETTLE_YIELDS; i++) {
            assert(sched_yield() == 0);
        }
    }
    assert(pthread_kill(main_thread, SIGUSR2) == 0);
    return (NULL);
}

/* Starts a poster, which posts once the main thread is about to wait. */
static void start_poster(pthread_t *thread, int directed)
{
    atomic_store(&waiting, 0);
    assert(pthread_create(thread, NULL, poster, directed ? (void *)1 : NULL) == 0);
    atomic_store(&waiting, 1);
}

/* Records that the waiting thread acted upon its cancellation request. */
static void acknowledge(void *arg)
{
    (void)arg;
    atomic_store(&canceled, 1);
}

/* Waits for a signal that never comes, after a cancellation request for itself if `arg` is not
 * null. */
static void *wait_canceled(void *arg)
{
    sigset_t set = set_of(SIGRTMAX);
    int sig = 0;

    pthread_cleanup_push(acknowledge, NULL);
    if (arg != NULL) {
        assert(pthread_cancel(pthread_self()) == 0);
    }
    atomic_store(&waiting, 1);
    (void)sigwait(&set, &sig);
    pthread_cleanup_pop(0);
    return (NULL);
}

/* The realtime signals and their limits. */
static void test_limits(void)
{
    assert(SIGRTMIN == 33);
    assert(SIGRTMAX == 64);
    assert(SIGRTMAX - SIGRTMIN + 1 == RTSIG_MAX);
    assert(RTSIG_MAX >= _POSIX_RTSIG_MAX);
    assert(sysconf(_SC_RTSIG_MAX) == RTSIG_MAX);
}

/* A pending signal is taken at once, even though its default action terminates the process, and
 * a signal outside the set stays pending. */
static void test_pending(void)
{
    sigset_t set = set_of(SIGTERM);
    sigset_t pending;
    siginfo_t info;
    int sig = 0;

    assert(kill(getpid(), SIGTERM) == 0);
    assert(raise(SIGUSR2) == 0);
    errno = EDOM;
    assert(sigwait(&set, &sig) == 0);
    assert(sig == SIGTERM);
    assert(errno == EDOM);
    assert(sigpending(&pending) == 0);
    assert(sigismember(&pending, SIGTERM) == 0);
    assert(sigismember(&pending, SIGUSR2) == 1);

    set = set_of(SIGUSR2);
    assert(sigwaitinfo(&set, &info) == SIGUSR2);
    assert(info.si_signo == SIGUSR2);
    assert(info.si_code == SI_USER);
}

/* Without a pending signal of the set, a zero timeout fails at once, and a timeout once it expires.
 * An invalid timeout fails. */
static void test_timeout(void)
{
    sigset_t set = set_of(SIGUSR1);
    struct timespec timeout = {0, 0};
    struct timespec before;
    struct timespec after;

    errno = 0;
    assert(sigtimedwait(&set, NULL, &timeout) == -1);
    assert(errno == EAGAIN);

    timeout.tv_nsec = TIMEOUT_MS * 1000000L;
    assert(clock_gettime(CLOCK_MONOTONIC, &before) == 0);
    errno = 0;
    assert(sigtimedwait(&set, NULL, &timeout) == -1);
    assert(errno == EAGAIN);
    assert(clock_gettime(CLOCK_MONOTONIC, &after) == 0);
    assert(elapsed_ms(&before, &after) >= TIMEOUT_MS);

    timeout.tv_nsec = 1000000000L;
    errno = 0;
    assert(sigtimedwait(&set, NULL, &timeout) == -1);
    assert(errno == EINVAL);
    timeout.tv_nsec = -1;
    errno = 0;
    assert(sigtimedwait(&set, NULL, &timeout) == -1);
    assert(errno == EINVAL);
}

/* A signal that another thread posts, to the process or to the waiting thread, wakes the waiting
 * thread up to take it. */
static void test_later(void)
{
    for (int directed = 0; directed <= 1; directed++) {
        sigset_t set = set_of(SIGUSR1);
        struct timespec watchdog = {WATCHDOG_SECONDS, 0};
        siginfo_t info;
        pthread_t thread;
        int sig = 0;

        start_poster(&thread, directed);
        assert(sigwait(&set, &sig) == 0);
        assert(sig == SIGUSR1);
        set = set_of(SIGUSR2);
        assert(sigtimedwait(&set, &info, &watchdog) == SIGUSR2);
        assert(info.si_signo == SIGUSR2);
        assert(pthread_join(thread, NULL) == 0);
    }
}

/* A caught signal that the waiting thread does not block makes sigwaitinfo() fail with EINTR, and
 * its handler runs, while sigwait() goes on waiting. */
static void test_interrupted(void)
{
    struct sigaction action = {0};
    struct sigaction previous;
    sigset_t unblocked = set_of(SIGUSR1);
    sigset_t set = set_of(SIGRTMAX);
    pthread_t thread;
    int sig = 0;

    action.sa_handler = handle_signal;
    assert(sigemptyset(&action.sa_mask) == 0);
    assert(sigaction(SIGUSR1, &action, &previous) == 0);
    assert(pthread_sigmask(SIG_UNBLOCK, &unblocked, NULL) == 0);

    /* The handler of the instances of SIGUSR1 that arrive before the wait runs at once: the poster
     * repeats SIGUSR1 until one interrupts the wait. */
    handled = 0;
    atomic_store(&acknowledged, 0);
    assert(pthread_create(&thread, NULL, repeated_poster, NULL) == 0);
    errno = 0;
    assert(sigwaitinfo(&set, NULL) == -1);
    assert(errno == EINTR);
    atomic_store(&acknowledged, 1);
    assert(handled >= 1);
    assert(pthread_join(thread, NULL) == 0);
    set = set_of(SIGUSR2);
    assert(sigwait(&set, &sig) == 0);
    assert(sig == SIGUSR2);

    /* The poster posts SIGUSR2 after the caught SIGUSR1. */
    handled = 0;
    start_poster(&thread, 1);
    assert(sigwait(&set, &sig) == 0);
    assert(sig == SIGUSR2);
    assert(handled == 1);
    assert(pthread_join(thread, NULL) == 0);

    assert(pthread_sigmask(SIG_BLOCK, &unblocked, NULL) == 0);
    assert(sigaction(SIGUSR1, &previous, NULL) == 0);
}

/* The notification of a timer reports SI_TIMER and the value of the timer. */
static void test_timer(void)
{
    struct sigevent event = {0};
    struct itimerspec setting = {{0, 0}, {0, 10000000L}};
    sigset_t set = set_of(SIGRTMIN);
    siginfo_t info;
    timer_t timer;

    event.sigev_notify = SIGEV_SIGNAL;
    event.sigev_signo = SIGRTMIN;
    event.sigev_value.sival_int = TIMER_VALUE;
    assert(timer_create(CLOCK_MONOTONIC, &event, &timer) == 0);
    assert(timer_settime(timer, 0, &setting, NULL) == 0);
    assert(sigwaitinfo(&set, &info) == SIGRTMIN);
    assert(info.si_signo == SIGRTMIN);
    assert(info.si_code == SI_TIMER);
    assert(info.si_value.sival_int == TIMER_VALUE);
    assert(timer_delete(timer) == 0);
}

/* SIGCHLD, which is ignored by default, stays pending while it is blocked, so that a parent takes
 * the one that the termination of its child generates. */
static void test_child(void)
{
    sigset_t set = set_of(SIGCHLD);
    struct timespec watchdog = {WATCHDOG_SECONDS, 0};
    int status = 0;

    pid_t child = fork();
    assert(child >= 0);
    if (child == 0) {
        _exit(0);
    }
    assert(sigtimedwait(&set, NULL, &watchdog) == SIGCHLD);
    assert(waitpid(child, &status, 0) == child);
    assert(WIFEXITED(status) && WEXITSTATUS(status) == 0);
}

/* A signal outside the set that a timer generates during the wait takes its default action: the
 * SIGALRM of a timer terminates a child that waits for SIGUSR1. */
static void test_default_action(void)
{
    sigset_t set = set_of(SIGCHLD);
    struct timespec watchdog = {WATCHDOG_SECONDS, 0};
    int status = 0;

    pid_t child = fork();
    assert(child >= 0);
    if (child == 0) {
        /* The child exits with a distinct status, rather than asserting, so that a failure is not
         * mistaken for the termination that a fatal signal causes. */
        sigset_t awaited = set_of(SIGUSR1);
        struct sigevent event = {0};
        struct itimerspec setting = {{0, 0}, {0, 10000000L}};
        timer_t timer;
        int sig = 0;

        event.sigev_notify = SIGEV_SIGNAL;
        event.sigev_signo = SIGALRM;
        if (timer_create(CLOCK_MONOTONIC, &event, &timer) != 0 ||
            timer_settime(timer, 0, &setting, NULL) != 0) {
            _exit(1);
        }
        (void)sigwait(&awaited, &sig);
        _exit(2);
    }
    assert(sigtimedwait(&set, NULL, &watchdog) == SIGCHLD);
    assert(waitpid(child, &status, 0) == child);
    /* Nanvix reports the termination by a fatal signal as an EINTR exit status. */
    assert(WIFEXITED(status) && WEXITSTATUS(status) == EINTR);
}

/* The lowest-numbered realtime signal of the set is taken first. */
static void test_lowest_first(void)
{
    sigset_t set;
    struct timespec poll = {0, 0};
    int sig = 0;

    assert(sigemptyset(&set) == 0);
    assert(sigaddset(&set, SIGRTMIN + 2) == 0);
    assert(sigaddset(&set, SIGRTMIN + 7) == 0);
    assert(kill(getpid(), SIGRTMIN + 7) == 0);
    assert(kill(getpid(), SIGRTMIN + 2) == 0);
    assert(sigwait(&set, &sig) == 0);
    assert(sig == SIGRTMIN + 2);
    assert(sigwait(&set, &sig) == 0);
    assert(sig == SIGRTMIN + 7);
    errno = 0;
    assert(sigtimedwait(&set, NULL, &poll) == -1);
    assert(errno == EAGAIN);
}

/* sigwait() is a cancellation point: a thread acts upon a cancellation request that is pending
 * when it calls it, or that comes while it waits. */
static void test_cancellation(void)
{
    for (intptr_t pending = 0; pending <= 1; pending++) {
        void *status = NULL;
        pthread_t thread;

        atomic_store(&waiting, 0);
        atomic_store(&canceled, 0);
        assert(pthread_create(&thread, NULL, wait_canceled, (void *)pending) == 0);
        /* A request may come just before the wait: it is repeated until the thread acts on it. */
        while (!pending && !atomic_load(&canceled)) {
            for (int i = 0; i < SETTLE_YIELDS; i++) {
                assert(sched_yield() == 0);
            }
            if (atomic_load(&waiting)) {
                assert(pthread_cancel(thread) == 0 || atomic_load(&canceled));
            }
        }
        assert(pthread_join(thread, &status) == 0);
        assert(status == PTHREAD_CANCELED && atomic_load(&canceled));
    }
}

int main(void)
{
    sigset_t blocked;

    alarm(TEST_TIMEOUT_SECONDS);
    main_thread = pthread_self();
    assert(sigemptyset(&blocked) == 0);
    for (size_t i = 0; i < sizeof(blocked_signals) / sizeof(blocked_signals[0]); i++) {
        assert(sigaddset(&blocked, blocked_signals[i]) == 0);
    }
    assert(pthread_sigmask(SIG_BLOCK, &blocked, NULL) == 0);

    test_limits();
    test_pending();
    test_timeout();
    test_later();
    test_interrupted();
    test_timer();
    test_child();
    test_default_action();
    test_lowest_first();
    test_cancellation();

    alarm(0);
    return (0);
}
