/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

/*
 * Integration test for sigqueue() and the queuing of realtime signals:
 *
 *   - SIGQUEUE_MAX and the realtime signals option, which sysconf() reports
 *   - the instances of realtime signals that a process queues to itself, which sigwaitinfo() takes
 *     lowest-numbered signal first, and each signal in the order of its instances, with their
 *     values, origin and sender, and which an SA_SIGINFO handler receives in turn
 *   - a standard signal, which keeps the value of its first instance
 *   - values that set only the integer member of the union
 *   - the limit of queued signals, and the sender that kill() reports
 *   - instances of a signal that go one to each of two sleeping threads
 *   - sigqueue() and kill() to another process, which report their sender, and invalid arguments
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

/* Timeout that bounds a wait for a signal that another process sends. */
#define WATCHDOG_SECONDS 5

/* Number of instances of a signal that the tests queue in turn. */
#define INSTANCES 3

/* Value of the signal that the parent queues to its child. */
#define CHILD_VALUE 42

/* Value of a signal that sets only the integer member of the union. */
#define INT_VALUE 7

/* Process that does not exist. */
#define NO_SUCH_PROCESS 30000

/* Signal whose instances go one to each of two sleeping threads. */
#define SHARED_SIGNAL (SIGRTMIN + 3)

/* Number of threads that sleep until they take an instance of the shared signal. */
#define SLEEPERS 2

/* Signals that the main thread blocks, and that a child or a thread inherits blocked. */
#define BLOCKED_SIGNALS {SIGUSR1, SIGUSR2, SIGRTMIN, SIGRTMIN + 1, SIGRTMIN + 2, SHARED_SIGNAL}

/* Information about the instances that the handler received, in turn. */
static volatile sig_atomic_t received;
static volatile intptr_t received_values[INSTANCES];
static volatile int received_codes[INSTANCES];
static volatile pid_t received_senders[INSTANCES];

/* Threads that sleep until they take an instance of the shared signal, which ones are about to
 * sleep, and how many ran its handler. The threads share the flags, which are hence atomic. */
static pthread_t sleepers[SLEEPERS];
static atomic_int sleeping[SLEEPERS];
static atomic_int entered;

static sigset_t set_of(int signum)
{
    sigset_t set;
    assert(sigemptyset(&set) == 0);
    assert(sigaddset(&set, signum) == 0);
    return (set);
}

static int queue_value(pid_t pid, int signo, intptr_t value)
{
    union sigval sv;
    sv.sival_ptr = (void *)value;
    return (sigqueue(pid, signo, sv));
}

/* Queues a signal whose value sets only the integer member of the union, as a caller may: where a
 * pointer is wider than an int, the other bytes of the union are left unset. */
static int queue_int(pid_t pid, int signo, int value)
{
    union sigval sv;
    sv.sival_int = value;
    return (sigqueue(pid, signo, sv));
}

/* Takes an instance of a signal of a set at once, and checks its information. */
static void take(const sigset_t *set, int signo, int code, intptr_t value, pid_t sender)
{
    struct timespec poll = {0, 0};
    siginfo_t info;

    assert(sigtimedwait(set, &info, &poll) == signo);
    assert(info.si_signo == signo);
    assert(info.si_code == code);
    assert((intptr_t)info.si_value.sival_ptr == value);
    assert(info.si_pid == sender);
    assert(info.si_uid == getuid());
}

/* Checks that no signal of a set is pending. */
static void assert_none(const sigset_t *set)
{
    struct timespec poll = {0, 0};
    errno = 0;
    assert(sigtimedwait(set, NULL, &poll) == -1);
    assert(errno == EAGAIN);
}

static void handle_queued(int signum, siginfo_t *info, void *context)
{
    (void)signum;
    (void)context;
    if (received < INSTANCES) {
        received_values[received] = (intptr_t)info->si_value.sival_ptr;
        received_codes[received] = info->si_code;
        received_senders[received] = info->si_pid;
    }
    received++;
}

/* Runs in a sleeper: waits until the other sleeper runs it too. The delivery blocks the signal in
 * this thread meanwhile, so the other instance must go to the other sleeper. */
static void handle_shared(int signum)
{
    (void)signum;
    atomic_fetch_add(&entered, 1);
    while (atomic_load(&entered) < SLEEPERS) {
        sched_yield();
    }
}

/* Sleeps until a caught signal is delivered, with the shared signal unblocked only meanwhile. */
static void *sleep_until_signaled(void *arg)
{
    sigset_t mask;

    assert(pthread_sigmask(SIG_SETMASK, NULL, &mask) == 0);
    assert(sigdelset(&mask, SHARED_SIGNAL) == 0);
    atomic_store(&sleeping[*(int *)arg], 1);
    errno = 0;
    assert(sigsuspend(&mask) == -1);
    assert(errno == EINTR);
    return (NULL);
}

/* The queue limit and the realtime signals option. */
static void test_limits(void)
{
    assert(SIGQUEUE_MAX >= _POSIX_SIGQUEUE_MAX);
    assert(sysconf(_SC_SIGQUEUE_MAX) == SIGQUEUE_MAX);
    assert(sysconf(_SC_REALTIME_SIGNALS) == _POSIX_REALTIME_SIGNALS);
}

/* The lowest-numbered realtime signal is taken first, and the instances of a signal in turn, with
 * their values, while a standard signal keeps the value of its first instance. kill() reports the
 * calling process as the sender. A value that sets only the integer member of the union arrives as
 * such. */
static void test_queued_to_self(void)
{
    struct timespec poll = {0, 0};
    pid_t self = getpid();
    siginfo_t info;
    sigset_t set;

    assert(sigemptyset(&set) == 0);
    assert(sigaddset(&set, SIGRTMIN) == 0);
    assert(sigaddset(&set, SIGRTMIN + 1) == 0);
    for (intptr_t i = 0; i < INSTANCES; i++) {
        assert(queue_value(self, SIGRTMIN + 1, 10 + i) == 0);
    }
    assert(queue_value(self, SIGRTMIN, 5) == 0);
    take(&set, SIGRTMIN, SI_QUEUE, 5, self);
    for (intptr_t i = 0; i < INSTANCES; i++) {
        take(&set, SIGRTMIN + 1, SI_QUEUE, 10 + i, self);
    }
    assert_none(&set);

    set = set_of(SIGUSR1);
    assert(queue_value(self, SIGUSR1, 1) == 0);
    assert(queue_value(self, SIGUSR1, 2) == 0);
    take(&set, SIGUSR1, SI_QUEUE, 1, self);
    assert_none(&set);

    set = set_of(SIGUSR2);
    assert(kill(self, SIGUSR2) == 0);
    take(&set, SIGUSR2, SI_USER, 0, self);

    set = set_of(SIGRTMIN);
    assert(queue_int(self, SIGRTMIN, INT_VALUE) == 0);
    assert(sigtimedwait(&set, &info, &poll) == SIGRTMIN);
    assert(info.si_code == SI_QUEUE);
    assert(info.si_value.sival_int == INT_VALUE);
}

/* Once SIGQUEUE_MAX signals are queued to the process, sigqueue() fails with EAGAIN, while kill()
 * still posts the signal. */
static void test_queue_limit(void)
{
    pid_t self = getpid();
    sigset_t set = set_of(SIGRTMIN);

    for (intptr_t i = 0; i < SIGQUEUE_MAX; i++) {
        assert(queue_value(self, SIGRTMIN, i) == 0);
    }
    errno = 0;
    assert(queue_value(self, SIGRTMIN, SIGQUEUE_MAX) == -1);
    assert(errno == EAGAIN);
    assert(kill(self, SIGRTMIN) == 0);
    for (intptr_t i = 0; i < SIGQUEUE_MAX; i++) {
        take(&set, SIGRTMIN, SI_QUEUE, i, self);
    }
    assert_none(&set);
}

/* An SA_SIGINFO handler receives each queued instance in turn once the signal is unblocked. */
static void test_handler(void)
{
    struct sigaction action = {0};
    struct sigaction previous;
    sigset_t set = set_of(SIGRTMIN + 2);

    action.sa_sigaction = handle_queued;
    action.sa_flags = SA_SIGINFO;
    assert(sigemptyset(&action.sa_mask) == 0);
    assert(sigaction(SIGRTMIN + 2, &action, &previous) == 0);
    for (intptr_t i = 0; i < INSTANCES; i++) {
        assert(queue_value(getpid(), SIGRTMIN + 2, 20 + i) == 0);
    }
    received = 0;
    assert(pthread_sigmask(SIG_UNBLOCK, &set, NULL) == 0);
    for (int i = 0; i < 100 && received < INSTANCES; i++) {
        assert(sched_yield() == 0);
    }
    assert(pthread_sigmask(SIG_BLOCK, &set, NULL) == 0);
    assert(received == INSTANCES);
    for (int i = 0; i < INSTANCES; i++) {
        assert(received_values[i] == 20 + i);
        assert(received_codes[i] == SI_QUEUE);
        assert(received_senders[i] == getpid());
    }
    assert(sigaction(SIGRTMIN + 2, &previous, NULL) == 0);
}

/* Two instances of a signal that are queued while two threads that may take it sleep go one to each
 * thread, even though the handler that the first thread runs waits for the other one. */
static void test_sleepers(void)
{
    struct sigaction action = {0};
    struct sigaction previous;
    int indexes[SLEEPERS];

    action.sa_handler = handle_shared;
    assert(sigemptyset(&action.sa_mask) == 0);
    assert(sigaction(SHARED_SIGNAL, &action, &previous) == 0);
    for (int i = 0; i < SLEEPERS; i++) {
        indexes[i] = i;
        assert(pthread_create(&sleepers[i], NULL, sleep_until_signaled, &indexes[i]) == 0);
    }
    for (int i = 0; i < SLEEPERS; i++) {
        while (!atomic_load(&sleeping[i])) {
            assert(sched_yield() == 0);
        }
    }
    assert(queue_value(getpid(), SHARED_SIGNAL, 1) == 0);
    assert(queue_value(getpid(), SHARED_SIGNAL, 2) == 0);
    for (int i = 0; i < SLEEPERS; i++) {
        assert(pthread_join(sleepers[i], NULL) == 0);
    }
    assert(atomic_load(&entered) == SLEEPERS);
    assert(sigaction(SHARED_SIGNAL, &previous, NULL) == 0);
}

/* A child takes the signals that its parent sends it with sigqueue(), with a value that sets either
 * member of the union, and kill(), which report the parent as their sender. */
static void test_other_process(void)
{
    int status = 0;

    pid_t child = fork();
    assert(child >= 0);
    if (child == 0) {
        /* The child exits with a distinct status, rather than asserting, so that its parent can
         * tell which check failed. */
        struct timespec watchdog = {WATCHDOG_SECONDS, 0};
        sigset_t set = set_of(SIGRTMIN);
        siginfo_t info;

        if (sigtimedwait(&set, &info, &watchdog) != SIGRTMIN) {
            _exit(1);
        }
        if (info.si_code != SI_QUEUE || (intptr_t)info.si_value.sival_ptr != CHILD_VALUE ||
            info.si_pid != getppid()) {
            _exit(2);
        }
        set = set_of(SIGRTMIN + 1);
        if (sigtimedwait(&set, &info, &watchdog) != SIGRTMIN + 1 || info.si_code != SI_QUEUE ||
            info.si_value.sival_int != INT_VALUE || info.si_pid != getppid()) {
            _exit(3);
        }
        set = set_of(SIGUSR1);
        if (sigtimedwait(&set, &info, &watchdog) != SIGUSR1) {
            _exit(4);
        }
        if (info.si_code != SI_USER || info.si_pid != getppid()) {
            _exit(5);
        }
        _exit(0);
    }
    assert(queue_value(child, SIGRTMIN, CHILD_VALUE) == 0);
    assert(queue_int(child, SIGRTMIN + 1, INT_VALUE) == 0);
    assert(kill(child, SIGUSR1) == 0);
    assert(waitpid(child, &status, 0) == child);
    assert(WIFEXITED(status) && WEXITSTATUS(status) == 0);
}

/* sigqueue() rejects an invalid signal, the one that the C library reserves for cancellation
 * requests (right below SIGRTMIN), and anything but an existing process, and a null signal checks
 * only that the signal may be sent. */
static void test_errors(void)
{
    errno = 0;
    assert(queue_value(getpid(), SIGRTMAX + 1, 0) == -1);
    assert(errno == EINVAL);
    errno = 0;
    assert(queue_value(getpid(), SIGRTMIN - 1, 0) == -1);
    assert(errno == EINVAL);
    for (pid_t pid = -1; pid <= 0; pid++) {
        errno = 0;
        assert(queue_value(pid, SIGRTMIN, 0) == -1);
        assert(errno == ESRCH);
    }
    errno = 0;
    assert(queue_value(NO_SUCH_PROCESS, SIGRTMIN, 0) == -1);
    assert(errno == ESRCH);
    assert(queue_value(getpid(), 0, 0) == 0);
}

int main(void)
{
    const int blocked_signals[] = BLOCKED_SIGNALS;
    sigset_t blocked;

    alarm(TEST_TIMEOUT_SECONDS);
    assert(sigemptyset(&blocked) == 0);
    for (size_t i = 0; i < sizeof(blocked_signals) / sizeof(blocked_signals[0]); i++) {
        assert(sigaddset(&blocked, blocked_signals[i]) == 0);
    }
    assert(pthread_sigmask(SIG_BLOCK, &blocked, NULL) == 0);

    test_limits();
    test_queued_to_self();
    test_queue_limit();
    test_handler();
    test_sleepers();
    test_other_process();
    test_errors();

    alarm(0);
    return (0);
}
