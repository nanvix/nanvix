/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

#include <assert.h>
#include <errno.h>
#include <pthread.h>
#include <sched.h>
#include <signal.h>
#include <stdatomic.h>
#include <stddef.h>
#include <stdint.h>
#include <string.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define NANOSECONDS_PER_MILLISECOND 1000000LL
#define NANOSECONDS_PER_SECOND 1000000000LL

// Number of timers that a process can have (TIMER_MAX).
#define EXPECTED_TIMER_MAX 32

// Upper bound on the wait for a timer signal, so that a lost signal fails the test.
#define SIGNAL_TIMEOUT_NS (5 * NANOSECONDS_PER_SECOND)

static volatile sig_atomic_t signal_count;
static volatile sig_atomic_t last_signo;
static volatile sig_atomic_t last_code;
static void *volatile last_value;
static timer_t volatile overrun_timer;
static volatile sig_atomic_t max_overrun;
static atomic_int worker_ready;
static atomic_int worker_done;

static void handle_timer(int signo, siginfo_t *info, void *context)
{
    (void)context;
    last_signo = signo;
    last_code = info->si_code;
    last_value = info->si_value.sival_ptr;
    if (overrun_timer != NULL) {
        int overrun = timer_getoverrun(overrun_timer);
        if (overrun > max_overrun) {
            max_overrun = overrun;
        }
    }
    signal_count++;
}

static long long now_ns(clockid_t clock_id)
{
    struct timespec now;
    assert(clock_gettime(clock_id, &now) == 0);
    return ((long long)now.tv_sec * NANOSECONDS_PER_SECOND + now.tv_nsec);
}

static struct timespec to_timespec(long long ns)
{
    struct timespec time = {
        .tv_sec = (time_t)(ns / NANOSECONDS_PER_SECOND),
        .tv_nsec = (long)(ns % NANOSECONDS_PER_SECOND),
    };
    return (time);
}

static void delay_ms(long long milliseconds)
{
    struct timespec delay = to_timespec(milliseconds * NANOSECONDS_PER_MILLISECOND);
    while (nanosleep(&delay, &delay) != 0) {
        assert(errno == EINTR);
    }
}

static void wait_for_signals(int expected)
{
    long long start = now_ns(CLOCK_MONOTONIC);
    while (signal_count < expected) {
        assert(now_ns(CLOCK_MONOTONIC) - start < SIGNAL_TIMEOUT_NS);
        delay_ms(10);
    }
}

static timer_t create_timer(clockid_t clock_id, int notify, int signo, void *value)
{
    // Set only the members that the notification method uses, as a caller may: the others hold
    // garbage.
    struct sigevent event;
    memset(&event, 0xa5, sizeof(event));
    event.sigev_notify = notify;
    if (notify == SIGEV_SIGNAL) {
        event.sigev_signo = signo;
        event.sigev_value.sival_ptr = value;
    }
    timer_t timer = NULL;
    assert(timer_create(clock_id, &event, &timer) == 0);
    assert(timer != NULL);
    return (timer);
}

static void arm_timer(timer_t timer, int flags, long long value_ns, long long interval_ns)
{
    struct itimerspec setting = {
        .it_interval = to_timespec(interval_ns),
        .it_value = to_timespec(value_ns),
    };
    assert(timer_settime(timer, flags, &setting, NULL) == 0);
}

static long long remaining_ns(timer_t timer)
{
    struct itimerspec setting;
    assert(timer_gettime(timer, &setting) == 0);
    return ((long long)setting.it_value.tv_sec * NANOSECONDS_PER_SECOND +
            setting.it_value.tv_nsec);
}

static void expect_error(int result, int error)
{
    assert(result == -1);
    assert(errno == error);
}

static void test_limits(void)
{
    assert(sysconf(_SC_TIMERS) > 0);
    assert(sysconf(_SC_TIMER_MAX) == EXPECTED_TIMER_MAX);
    assert(sysconf(_SC_DELAYTIMER_MAX) > 0);
}

static void test_invalid_arguments(void)
{
    timer_t timer = NULL;
    struct sigevent event = {0};
    struct itimerspec setting = {0};
    expect_error(timer_create(CLOCK_MONOTONIC, NULL, NULL), EFAULT);
    expect_error(timer_create(-12345, NULL, &timer), EINVAL);
    expect_error(timer_create(CLOCK_THREAD_CPUTIME_ID, NULL, &timer), ENOTSUP);
    event.sigev_notify = SIGEV_THREAD;
    expect_error(timer_create(CLOCK_MONOTONIC, &event, &timer), EINVAL);
    event.sigev_notify = SIGEV_SIGNAL;
    event.sigev_signo = 0;
    expect_error(timer_create(CLOCK_MONOTONIC, &event, &timer), EINVAL);
    event.sigev_signo = NSIG;
    expect_error(timer_create(CLOCK_MONOTONIC, &event, &timer), EINVAL);

    timer = create_timer(CLOCK_MONOTONIC, SIGEV_NONE, 0, NULL);
    expect_error(timer_settime(timer, 0, NULL, NULL), EINVAL);
    setting.it_value.tv_nsec = NANOSECONDS_PER_SECOND;
    expect_error(timer_settime(timer, 0, &setting, NULL), EINVAL);
    setting.it_value.tv_sec = -1;
    setting.it_value.tv_nsec = 0;
    expect_error(timer_settime(timer, 0, &setting, NULL), EINVAL);
    // Unknown flags are rejected, and leave the timer disarmed.
    setting.it_value.tv_sec = 1;
    expect_error(timer_settime(timer, 2, &setting, NULL), EINVAL);
    expect_error(timer_settime(timer, TIMER_ABSTIME | 2, &setting, NULL), EINVAL);
    assert(timer_gettime(timer, &setting) == 0);
    assert((setting.it_value.tv_sec == 0) && (setting.it_value.tv_nsec == 0));
    expect_error(timer_gettime(timer, NULL), EFAULT);
    assert(timer_delete(timer) == 0);
    expect_error(timer_delete(timer), EINVAL);
    expect_error(timer_gettime(timer, &setting), EINVAL);
    expect_error(timer_getoverrun(timer), EINVAL);
}

static void test_timer_limit(void)
{
    timer_t timers[EXPECTED_TIMER_MAX];
    for (int i = 0; i < EXPECTED_TIMER_MAX; i++) {
        timers[i] = create_timer(CLOCK_MONOTONIC, SIGEV_NONE, 0, NULL);
    }
    timer_t extra = NULL;
    expect_error(timer_create(CLOCK_MONOTONIC, NULL, &extra), EAGAIN);
    // The ID of a deleted timer is reused.
    assert(timer_delete(timers[3]) == 0);
    assert(timer_create(CLOCK_REALTIME, NULL, &extra) == 0);
    assert(extra == timers[3]);
    for (int i = 0; i < EXPECTED_TIMER_MAX; i++) {
        assert(timer_delete(timers[i]) == 0);
    }
}

static void test_default_notification(void)
{
    timer_t timer = NULL;
    assert(timer_create(CLOCK_REALTIME, NULL, &timer) == 0);
    int count = signal_count;
    arm_timer(timer, 0, 50 * NANOSECONDS_PER_MILLISECOND, 0);
    wait_for_signals(count + 1);
    assert(last_signo == SIGALRM);
    assert(last_code == SI_TIMER);
    assert(last_value == timer);
    assert(timer_delete(timer) == 0);
}

static void test_settime_and_gettime(void)
{
    timer_t timer = create_timer(CLOCK_MONOTONIC, SIGEV_SIGNAL, SIGUSR1, NULL);
    struct itimerspec setting = {0};
    struct itimerspec old_setting;
    assert(timer_gettime(timer, &setting) == 0);
    assert(setting.it_value.tv_sec == 0 && setting.it_value.tv_nsec == 0);
    assert(setting.it_interval.tv_sec == 0 && setting.it_interval.tv_nsec == 0);

    setting.it_value.tv_sec = 20;
    setting.it_interval.tv_sec = 3;
    assert(timer_settime(timer, 0, &setting, &old_setting) == 0);
    assert(old_setting.it_value.tv_sec == 0 && old_setting.it_value.tv_nsec == 0);
    assert(timer_gettime(timer, &setting) == 0);
    assert(setting.it_interval.tv_sec == 3 && setting.it_interval.tv_nsec == 0);
    long long remaining = remaining_ns(timer);
    assert(remaining > 10 * NANOSECONDS_PER_SECOND && remaining <= 20 * NANOSECONDS_PER_SECOND);

    // A zero value disarms the timer and reports the previous setting.
    struct itimerspec disarm = {0};
    int count = signal_count;
    assert(timer_settime(timer, 0, &disarm, &old_setting) == 0);
    assert(old_setting.it_interval.tv_sec == 3);
    assert(old_setting.it_value.tv_sec >= 10 && old_setting.it_value.tv_sec <= 20);
    assert(remaining_ns(timer) == 0);
    assert(signal_count == count);
    assert(timer_delete(timer) == 0);
}

static void test_one_shot_timer(void)
{
    timer_t timer = create_timer(CLOCK_MONOTONIC, SIGEV_SIGNAL, SIGUSR1, (void *)(intptr_t)42);
    int count = signal_count;
    arm_timer(timer, 0, 100 * NANOSECONDS_PER_MILLISECOND, 0);
    wait_for_signals(count + 1);
    assert(last_signo == SIGUSR1);
    assert(last_code == SI_TIMER);
    assert(last_value == (void *)(intptr_t)42);
    delay_ms(300);
    assert(signal_count == count + 1);
    assert(remaining_ns(timer) == 0);
    assert(timer_delete(timer) == 0);
}

static void test_absolute_timers(void)
{
    timer_t monotonic = create_timer(CLOCK_MONOTONIC, SIGEV_SIGNAL, SIGUSR1, NULL);
    timer_t realtime = create_timer(CLOCK_REALTIME, SIGEV_SIGNAL, SIGUSR1, NULL);

    // A time that has passed fires at once, before timer_settime() returns.
    int count = signal_count;
    arm_timer(monotonic, TIMER_ABSTIME, 1, 0);
    assert(signal_count == count + 1);

    long long deadline = now_ns(CLOCK_MONOTONIC) + 100 * NANOSECONDS_PER_MILLISECOND;
    arm_timer(monotonic, TIMER_ABSTIME, deadline, 0);
    wait_for_signals(count + 2);
    assert(now_ns(CLOCK_MONOTONIC) >= deadline);

    deadline = now_ns(CLOCK_REALTIME) + 100 * NANOSECONDS_PER_MILLISECOND;
    arm_timer(realtime, TIMER_ABSTIME, deadline, 0);
    wait_for_signals(count + 3);
    assert(timer_delete(monotonic) == 0);
    assert(timer_delete(realtime) == 0);
}

static void test_timer_without_notification(void)
{
    timer_t timer = create_timer(CLOCK_MONOTONIC, SIGEV_NONE, 0, NULL);
    int count = signal_count;
    arm_timer(timer, 0, 200 * NANOSECONDS_PER_MILLISECOND, 0);
    long long remaining = remaining_ns(timer);
    assert(remaining > 0 && remaining <= 200 * NANOSECONDS_PER_MILLISECOND);
    delay_ms(400);
    assert(remaining_ns(timer) == 0);
    assert(signal_count == count);
    assert(timer_delete(timer) == 0);
}

static void test_periodic_timer_overruns(void)
{
    sigset_t blocked;
    sigset_t pending;
    assert(sigemptyset(&blocked) == 0);
    assert(sigaddset(&blocked, SIGUSR1) == 0);
    assert(sigprocmask(SIG_BLOCK, &blocked, NULL) == 0);

    timer_t timer = create_timer(CLOCK_MONOTONIC, SIGEV_SIGNAL, SIGUSR1, NULL);
    overrun_timer = timer;
    max_overrun = -1;
    int count = signal_count;
    arm_timer(timer, 0, 10 * NANOSECONDS_PER_MILLISECOND, 10 * NANOSECONDS_PER_MILLISECOND);
    delay_ms(300);
    assert(sigpending(&pending) == 0);
    assert(sigismember(&pending, SIGUSR1) == 1);
    assert(signal_count == count);

    // While its signal was pending, the timer counted its other expirations as overruns.
    assert(sigprocmask(SIG_UNBLOCK, &blocked, NULL) == 0);
    assert(signal_count >= count + 1);
    assert(max_overrun >= 5);
    struct itimerspec disarm = {0};
    assert(timer_settime(timer, 0, &disarm, NULL) == 0);
    overrun_timer = NULL;
    assert(timer_delete(timer) == 0);
}

static void test_timers_share_signal(void)
{
    sigset_t blocked;
    sigset_t pending;
    assert(sigemptyset(&blocked) == 0);
    assert(sigaddset(&blocked, SIGUSR1) == 0);
    assert(sigprocmask(SIG_BLOCK, &blocked, NULL) == 0);

    timer_t first = create_timer(CLOCK_MONOTONIC, SIGEV_SIGNAL, SIGUSR1, (void *)(intptr_t)1);
    timer_t second = create_timer(CLOCK_MONOTONIC, SIGEV_SIGNAL, SIGUSR1, (void *)(intptr_t)2);
    int count = signal_count;
    arm_timer(first, 0, 10 * NANOSECONDS_PER_MILLISECOND, 0);
    arm_timer(second, 0, 100 * NANOSECONDS_PER_MILLISECOND, 0);
    delay_ms(300);
    assert(sigpending(&pending) == 0);
    assert(sigismember(&pending, SIGUSR1) == 1);
    assert(signal_count == count);

    // Each timer queued a notification of its own, and they are delivered oldest first.
    assert(sigprocmask(SIG_UNBLOCK, &blocked, NULL) == 0);
    wait_for_signals(count + 2);
    delay_ms(100);
    assert(signal_count == count + 2);
    assert(last_signo == SIGUSR1);
    assert(last_code == SI_TIMER);
    assert(last_value == (void *)(intptr_t)2);
    assert(timer_delete(first) == 0);
    assert(timer_delete(second) == 0);
}

static void test_interrupt_sleep(void)
{
    timer_t timer = create_timer(CLOCK_MONOTONIC, SIGEV_SIGNAL, SIGUSR1, NULL);
    struct timespec delay = {.tv_sec = 5};
    long long start = now_ns(CLOCK_MONOTONIC);
    arm_timer(timer, 0, 100 * NANOSECONDS_PER_MILLISECOND, 0);
    errno = 0;
    assert(nanosleep(&delay, NULL) == -1);
    assert(errno == EINTR);
    assert(now_ns(CLOCK_MONOTONIC) - start < 3 * NANOSECONDS_PER_SECOND);
    assert(timer_delete(timer) == 0);
}

static void test_default_job_control_keeps_sleep(void)
{
    // A default SIGTSTP stops the process and a default SIGCONT continues it, as kill() does:
    // neither interrupts the sleep. SIGCONT is periodic, so that it continues the process even if
    // it expires along with SIGTSTP, which then takes effect after it. SIGCONT is armed first, so
    // that SIGTSTP cannot stop the process before the timer that continues it is armed.
    timer_t stop = create_timer(CLOCK_MONOTONIC, SIGEV_SIGNAL, SIGTSTP, NULL);
    timer_t cont = create_timer(CLOCK_MONOTONIC, SIGEV_SIGNAL, SIGCONT, NULL);
    struct timespec delay = to_timespec(500 * NANOSECONDS_PER_MILLISECOND);
    arm_timer(cont, 0, 100 * NANOSECONDS_PER_MILLISECOND, 50 * NANOSECONDS_PER_MILLISECOND);
    arm_timer(stop, 0, 50 * NANOSECONDS_PER_MILLISECOND, 0);
    assert(nanosleep(&delay, NULL) == 0);
    assert(timer_delete(stop) == 0);
    assert(timer_delete(cont) == 0);
}

static void *unmasked_sleeper(void *arg)
{
    (void)arg;
    sigset_t unblocked;
    assert(sigemptyset(&unblocked) == 0);
    assert(sigaddset(&unblocked, SIGUSR1) == 0);
    assert(pthread_sigmask(SIG_UNBLOCK, &unblocked, NULL) == 0);
    atomic_store(&worker_ready, 1);
    struct timespec delay = {.tv_sec = 5};
    assert(nanosleep(&delay, NULL) == -1);
    assert(errno == EINTR);
    atomic_store(&worker_done, 1);
    return (NULL);
}

static void test_masked_runnable_sibling(void)
{
    sigset_t blocked;
    sigset_t old_mask;
    assert(sigemptyset(&blocked) == 0);
    assert(sigaddset(&blocked, SIGUSR1) == 0);
    assert(pthread_sigmask(SIG_BLOCK, &blocked, &old_mask) == 0);
    pthread_t thread;
    assert(pthread_create(&thread, NULL, unmasked_sleeper, NULL) == 0);
    while (!atomic_load(&worker_ready)) {
        assert(sched_yield() == 0);
    }
    timer_t timer = create_timer(CLOCK_MONOTONIC, SIGEV_SIGNAL, SIGUSR1, NULL);
    long long start = now_ns(CLOCK_MONOTONIC);
    // The timer is periodic, so that a later expiration interrupts the sleep even if the first one
    // arrives before the thread starts sleeping.
    arm_timer(timer, 0, 100 * NANOSECONDS_PER_MILLISECOND, 100 * NANOSECONDS_PER_MILLISECOND);
    // Keep the process runnable while only its sleeping thread can take the timer signal.
    while (!atomic_load(&worker_done)) {
        assert(now_ns(CLOCK_MONOTONIC) - start < SIGNAL_TIMEOUT_NS);
    }
    assert(timer_delete(timer) == 0);
    assert(pthread_join(thread, NULL) == 0);
    assert(pthread_sigmask(SIG_SETMASK, &old_mask, NULL) == 0);
}

static void test_fork_does_not_inherit_timers(void)
{
    timer_t timer = create_timer(CLOCK_MONOTONIC, SIGEV_NONE, 0, NULL);
    arm_timer(timer, 0, 10 * NANOSECONDS_PER_SECOND, 0);
    pid_t child = fork();
    assert(child >= 0);
    if (child == 0) {
        struct itimerspec setting;
        _exit((timer_gettime(timer, &setting) == -1 && errno == EINVAL) ? 0 : 1);
    }
    int status = 0;
    assert(waitpid(child, &status, 0) == child);
    assert(WIFEXITED(status) && WEXITSTATUS(status) == 0);
    assert(remaining_ns(timer) > 0);
    assert(timer_delete(timer) == 0);
}

// Spins until the calling process has consumed `ns` more nanoseconds of CPU time.
static void spin_cpu_time(long long ns)
{
    long long start = now_ns(CLOCK_PROCESS_CPUTIME_ID);
    while (now_ns(CLOCK_PROCESS_CPUTIME_ID) - start < ns) {
    }
}

static void test_cpu_time_clocks(void)
{
    // Timers measure the CPU-time clock of the calling process, whichever identifier names it, but
    // neither the CPU-time clocks of threads nor those of other processes.
    clockid_t own = 0;
    clockid_t thread = 0;
    timer_t timer = NULL;
    assert(clock_getcpuclockid(getpid(), &own) == 0);
    assert(pthread_getcpuclockid(pthread_self(), &thread) == 0);
    expect_error(timer_create(thread, NULL, &timer), ENOTSUP);
    timer = create_timer(own, SIGEV_NONE, 0, NULL);
    assert(timer_delete(timer) == 0);
    pid_t child = fork();
    assert(child >= 0);
    if (child == 0) {
        _exit((timer_create(own, NULL, &timer) == -1 && errno == ENOTSUP) ? 0 : 1);
    }
    int status = 0;
    assert(waitpid(child, &status, 0) == child);
    assert(WIFEXITED(status) && WEXITSTATUS(status) == 0);

    // A time of the CPU-time clock that has passed fires at once, before timer_settime() returns.
    timer = create_timer(CLOCK_PROCESS_CPUTIME_ID, SIGEV_SIGNAL, SIGUSR1, (void *)(intptr_t)7);
    int count = signal_count;
    arm_timer(timer, TIMER_ABSTIME, 1, 0);
    assert(signal_count == count + 1);
    assert(timer_delete(timer) == 0);
}

static void test_cpu_time_timer(void)
{
    timer_t timer =
        create_timer(CLOCK_PROCESS_CPUTIME_ID, SIGEV_SIGNAL, SIGUSR1, (void *)(intptr_t)7);
    int count = signal_count;
    arm_timer(timer, 0, 100 * NANOSECONDS_PER_MILLISECOND, 0);

    // The process consumes no CPU time while it sleeps, so the timer neither fires nor elapses.
    delay_ms(300);
    assert(signal_count == count);
    long long start = now_ns(CLOCK_PROCESS_CPUTIME_ID);
    long long remaining = remaining_ns(timer);
    assert(remaining > 0 && remaining <= 100 * NANOSECONDS_PER_MILLISECOND);

    // The timer fires once the process has consumed the rest of its CPU time.
    while (signal_count == count) {
        assert(now_ns(CLOCK_PROCESS_CPUTIME_ID) - start < SIGNAL_TIMEOUT_NS);
    }
    assert(now_ns(CLOCK_PROCESS_CPUTIME_ID) - start >= remaining);
    assert(last_signo == SIGUSR1);
    assert(last_code == SI_TIMER);
    assert(last_value == (void *)(intptr_t)7);
    assert(remaining_ns(timer) == 0);
    assert(timer_delete(timer) == 0);
}

static void test_periodic_cpu_time_timer_overruns(void)
{
    sigset_t blocked;
    sigset_t pending;
    assert(sigemptyset(&blocked) == 0);
    assert(sigaddset(&blocked, SIGUSR1) == 0);
    assert(sigprocmask(SIG_BLOCK, &blocked, NULL) == 0);

    timer_t timer = create_timer(CLOCK_PROCESS_CPUTIME_ID, SIGEV_SIGNAL, SIGUSR1, NULL);
    overrun_timer = timer;
    max_overrun = -1;
    int count = signal_count;
    arm_timer(timer, 0, 10 * NANOSECONDS_PER_MILLISECOND, 10 * NANOSECONDS_PER_MILLISECOND);
    spin_cpu_time(300 * NANOSECONDS_PER_MILLISECOND);
    assert(sigpending(&pending) == 0);
    assert(sigismember(&pending, SIGUSR1) == 1);
    assert(signal_count == count);

    // While its signal was pending, the timer counted its other expirations as overruns.
    assert(sigprocmask(SIG_UNBLOCK, &blocked, NULL) == 0);
    assert(signal_count >= count + 1);
    assert(max_overrun >= 5);
    struct itimerspec disarm = {0};
    assert(timer_settime(timer, 0, &disarm, NULL) == 0);
    overrun_timer = NULL;
    assert(timer_delete(timer) == 0);
}

int main(void)
{
    struct sigaction action = {0};
    action.sa_sigaction = handle_timer;
    action.sa_flags = SA_SIGINFO;
    assert(sigemptyset(&action.sa_mask) == 0);
    assert(sigaction(SIGALRM, &action, NULL) == 0);
    assert(sigaction(SIGUSR1, &action, NULL) == 0);

    test_limits();
    test_invalid_arguments();
    test_timer_limit();
    test_default_notification();
    test_settime_and_gettime();
    test_one_shot_timer();
    test_absolute_timers();
    test_timer_without_notification();
    test_periodic_timer_overruns();
    test_timers_share_signal();
    test_interrupt_sleep();
    test_default_job_control_keeps_sleep();
    test_masked_runnable_sibling();
    test_fork_does_not_inherit_timers();
    test_cpu_time_clocks();
    test_cpu_time_timer();
    test_periodic_cpu_time_timer_overruns();
    return (0);
}
